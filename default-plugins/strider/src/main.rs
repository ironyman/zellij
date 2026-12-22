mod ops;
mod platform;
mod render;
mod state;

use platform::Platform;
use state::{Outcome, State, Status};
use std::collections::BTreeMap;
use std::path::PathBuf;
use zellij_tile::prelude::*;

register_plugin!(State);

impl ZellijPlugin for State {
    fn load(&mut self, configuration: BTreeMap<String, String>) {
        let plugin_ids = get_plugin_ids();
        let initial_cwd_str = plugin_ids.initial_cwd.to_string_lossy().to_string();
        self.platform = Platform::detect(&initial_cwd_str);
        self.initial_cwd = Platform::normalize(&plugin_ids.initial_cwd);
        self.show_hidden = configuration
            .get("show_hidden_files")
            .map(|v| v == "true")
            .unwrap_or(false);
        // the age and size of each entry, unless turned off (`d` switches it)
        self.detail = configuration
            .get("detail")
            .map(|v| v != "false")
            .unwrap_or(true);
        self.close_on_selection = configuration
            .get("close_on_selection")
            .map(|v| v == "true")
            .unwrap_or(false);
        // eg. `dock "left"`: a file tree along the left edge of the screen (see docs/DOCKS.md)
        self.dock_on_start = configuration
            .get("dock")
            .and_then(|side| side.parse::<DockSide>().ok());
        // the row of contexts and the folder on top (else the folder is in the pane's title),
        // and following the focused terminal's folder; `b` and `f` switch them, and that is kept
        self.contexts_row = configuration
            .get("contexts_row")
            .map(|v| v == "true")
            .unwrap_or(false);
        self.follow_cwd = configuration
            .get("follow_cwd")
            .map(|v| v != "false")
            .unwrap_or(true);
        self.load_settings();
        subscribe(&[
            EventType::Key,
            EventType::Mouse,
            EventType::FileSystemUpdate,
            EventType::HostFolderChanged,
            EventType::FailedToChangeHostFolder,
            EventType::RunCommandResult,
            EventType::PaneUpdate,
            EventType::TabUpdate,
            EventType::CwdChanged,
        ]);
        let start = configuration
            .get("caller_cwd")
            .map(|c| Platform::normalize(&PathBuf::from(c)))
            .unwrap_or_else(|| self.initial_cwd.clone());
        let start = state::trimmed(start);
        self.contexts[0].path = start.clone();
        self.contexts[0].opened = true;
        if start != self.initial_cwd {
            self.reload();
        } else {
            self.loading = true;
            scan_host_folder(&"/host");
        }
    }

    fn update(&mut self, event: Event) -> bool {
        match event {
            Event::PaneUpdate(pane_manifest) => {
                let own_id = get_plugin_ids().plugin_id;
                let own_pane = pane_manifest
                    .panes
                    .values()
                    .flatten()
                    .find(|pane| pane.is_plugin && pane.id == own_id);
                self.docked = own_pane.map_or(false, |pane| pane.dock.is_some());
                if let (Some(side), Some(pane)) = (self.dock_on_start, own_pane) {
                    self.dock_on_start = None;
                    if pane.dock.is_none() {
                        run_action(
                            actions::Action::DockPane {
                                side,
                                pane_id: Some(PaneId::Plugin(own_id)),
                            },
                            BTreeMap::new(),
                        );
                    }
                }
                self.focus_changed(&pane_manifest)
            },
            Event::TabUpdate(tabs) => {
                let active = tabs.iter().find(|tab| tab.active);
                self.active_tab = active.map(|tab| tab.position);
                self.floating_visible = active.map_or(false, |tab| tab.are_floating_panes_visible);
                false
            },
            Event::CwdChanged(PaneId::Terminal(terminal), cwd, _) => {
                self.terminal_cwd_changed(terminal, &cwd)
            },
            Event::FileSystemUpdate(paths) => {
                self.scanned(paths);
                true
            },
            Event::HostFolderChanged(_) => {
                scan_host_folder(&"/host");
                false
            },
            Event::FailedToChangeHostFolder(error) => {
                self.loading = false;
                self.status = Some(Status::Error(
                    error.unwrap_or_else(|| "cannot open this folder".to_owned()),
                ));
                // back to where it was
                if let Some(previous) = self.contexts[self.active].previous.take() {
                    self.contexts[self.active].path = previous;
                    self.reload();
                }
                true
            },
            Event::RunCommandResult(exit_code, _stdout, stderr, context) => {
                if let Some(done) = context.get(ops::CONTEXT_KEY) {
                    self.ran(exit_code, &stderr, done.clone());
                    return true;
                }
                if let Some(path) = context.get(ops::OPEN_CONTEXT_KEY) {
                    // (xdg-open is missing or failed: macOS has `open`)
                    if exit_code != Some(0) && !path.is_empty() {
                        ops::open_with_default_app_again(path);
                    }
                }
                false
            },
            Event::Key(key) => match self.handle_key(key) {
                Outcome::Render => true,
                Outcome::Nothing => false,
                Outcome::Quit => {
                    self.quit();
                    false
                },
            },
            Event::Mouse(mouse) => match self.handle_mouse(mouse) {
                Outcome::Render => true,
                Outcome::Nothing => false,
                Outcome::Quit => {
                    self.quit();
                    false
                },
            },
            _ => false,
        }
    }

    fn pipe(&mut self, pipe_message: PipeMessage) -> bool {
        if pipe_message.is_private && pipe_message.name == "filepicker" {
            let open_directly = pipe_message
                .args
                .get("open_directly")
                .map(|v| v == "true")
                .unwrap_or(false);
            if open_directly {
                // Standalone mode: opening a file opens it in place of this pane, which closes.
                self.close_on_selection = true;
            } else {
                // Filepicker callback mode: send result back to caller.
                #[allow(unused_variables)]
                // pipe_id is used inside #[cfg(target_family = "wasm")] block
                if let PipeSource::Cli(pipe_id) = &pipe_message.source {
                    #[cfg(target_family = "wasm")]
                    block_cli_pipe_input(pipe_id);
                }
                self.handling_filepick_request_from =
                    Some((pipe_message.source, pipe_message.args));
                // (the cursor starts on "this folder")
                self.contexts[self.active].cursor = 0;
            }
            true
        } else {
            false
        }
    }

    fn render(&mut self, rows: usize, cols: usize) {
        if rows == 0 || cols == 0 {
            return;
        }
        render::render(self, rows, cols);
    }
}

impl State {
    /// Closes this pane - a docked file tree stays, as does a pane picking for a CLI pipe until
    /// it is answered (it is told nothing was picked).
    fn quit(&mut self) {
        if self.docked {
            return;
        }
        #[allow(unused_variables)]
        if let Some((PipeSource::Cli(pipe_id), _)) = &self.handling_filepick_request_from {
            #[cfg(target_family = "wasm")]
            unblock_cli_pipe_input(pipe_id);
        }
        #[cfg(target_family = "wasm")]
        close_self();
    }
}
