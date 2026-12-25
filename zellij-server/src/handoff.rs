//! Live handoff (`zellij handoff`): a new server takes the session over from this one, and the
//! terminals with the programs in them live on.
//!
//! The running server (`give`):
//! 1. starts the new one, which reports that it waits;
//! 2. suspends the console hosts of the panes, so that nothing is written meanwhile, and has what
//!    they wrote before handled;
//! 3. saves the layout, as for resurrection, but with each running terminal as a command standing
//!    for it (`ADOPT_COMMAND`), and each pane's contents and modes as terminal output that brings
//!    them back (`Grid::replay`);
//! 4. gives the new server handles to the terminals, tells the clients to come back, and ends
//!    itself without closing anything.
//!
//! The new server (`take`) then listens in its place, and starts the session with that layout. The
//! pty thread takes a terminal over where the layout has its command. If anything fails before the
//! last step, the running server goes on as if nothing happened.
//!
//! On Windows only: the console host of a pane is a process of its own, which lives as long as
//! someone has its handles.

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::HashMap;
#[cfg(windows)]
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zellij_utils::data::DockSide;
use zellij_utils::errors::prelude::*;
use zellij_utils::handoff::{wait_for, write_file, DONE, FOLDER_ENV_VAR, READY};
use zellij_utils::input::cli_assets::CliAssets;
use zellij_utils::input::command::RunCommand;
use zellij_utils::input::layout::{FloatingPaneLayout, Run, TiledPaneLayout};
use zellij_utils::pane_size::Size;

use crate::session_layout_metadata::SessionLayoutMetadata;

/// Stands for a running terminal in the layout of a handoff: its argument is the terminal's id.
const ADOPT_COMMAND: &str = "zellij:adopt-terminal";
const MANIFEST: &str = "manifest.json";
const LAYOUT: &str = "layout.kdl";
/// Of the manifest: a server only takes over from one that writes it the same way.
const VERSION: u32 = 1;
/// How long the new server waits for the session, and for the old one to end.
const TAKE_TIMEOUT: Duration = Duration::from_secs(60);
/// After this, terminals that no pane of the layout took over are let go.
const ADOPT_TIMEOUT: Duration = Duration::from_secs(20);

/// The handles of a terminal, as valid in the new server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalHandles {
    pub terminal_id: u32,
    pub child_pid: u32,
    /// The program's process
    pub child: u64,
    /// The pseudo console
    pub signal: u64,
    pub reference: u64,
    pub host: u64,
    /// Our ends of its pipes
    pub input: u64,
    pub output: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    version: u32,
    old_server_pid: u32,
    session_name: String,
    /// What the session was started with, now with the layout of the handoff
    cli_assets: CliAssets,
    terminals: Vec<Terminal>,
    #[serde(default)]
    view: View,
    /// Those the session owns, eg. the Zellij Remote bridge
    #[serde(default)]
    processes: Vec<crate::owned_processes::ProcessHandles>,
}

/// What a layout does not say about how the session is shown. Panes are terminals, by id: plugins
/// get other ids in the new server.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct View {
    pub docks: Vec<Dock>,
    /// The fullscreen panes, and whether they cover the bars too
    pub fullscreen: Vec<(u32, bool)>,
    /// The positions of the tabs whose panes all get what is typed
    pub synced_tabs: Vec<usize>,
    /// The focused pane of each tab, that of the tab shown last
    pub focused: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Dock {
    pub side: DockSide,
    pub size: usize,
    /// Where each of its panes but the first starts
    pub splits: Vec<usize>,
    pub hidden: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct Terminal {
    handles: TerminalHandles,
    /// What the pane was opened with
    run: Option<Run>,
    /// The file with its `Grid::replay`
    replay: String,
}

/// What the screen knows about the session (see `ScreenInstruction::HandOff`).
#[derive(Debug, Clone)]
pub struct SessionState {
    pub layout: SessionLayoutMetadata,
    pub size: Size,
    /// Of the running terminals in the layout, which has their command (`adopt_command`)
    pub terminals: HashMap<u32, TerminalState>,
    pub view: View,
}

#[derive(Debug, Clone)]
pub struct TerminalState {
    pub run: Option<Run>,
    pub replay: String,
}

/// The run instruction that stands for the running terminal `terminal_id`.
pub fn adopt_command(terminal_id: u32) -> Run {
    Run::Command(RunCommand {
        command: PathBuf::from(ADOPT_COMMAND),
        args: vec![terminal_id.to_string()],
        ..Default::default()
    })
}

fn adopted_terminal_id(run: Option<&Run>) -> Option<u32> {
    match run {
        Some(Run::Command(command)) if command.command == Path::new(ADOPT_COMMAND) => {
            command.args.first()?.parse().ok()
        },
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// The running server
// ---------------------------------------------------------------------------

/// What `give` needs of the running server.
#[cfg(windows)]
pub struct Giver {
    pub program: PathBuf,
    pub folder: PathBuf,
    pub socket_path: PathBuf,
    pub session_name: String,
    pub cli_assets: CliAssets,
    pub os_input: Box<dyn crate::os_input_output::ServerOsApi>,
    pub senders: crate::thread_bus::ThreadSenders,
}

#[cfg(windows)]
impl Giver {
    /// Hands the session over: when this returns Ok, the new server has it, and this one is to
    /// tell its clients and end (`end_this_server`) without closing any pane.
    pub fn give(&self) -> Result<()> {
        use std::os::windows::io::AsRawHandle;
        let mut new_server = self.start_new_server()?;
        let given = (|| {
            self.wait_until_ready(&mut new_server)?;
            let ready = std::time::Instant::now();
            self.os_input.suspend_terminals()?;
            let suspended = ready.elapsed();
            let given = self.write_manifest(new_server.as_raw_handle() as u64)?;
            // the others, eg. of panes whose program ended, end with this server: a console host
            // that is still suspended then would stay forever
            self.os_input.resume_terminals(&given);
            log::info!(
                "Handoff: the terminals were quiet after {:?}, all is saved after {:?}",
                suspended,
                ready.elapsed()
            );
            Ok(())
        })();
        if given.is_err() {
            self.os_input.resume_terminals(&HashSet::new());
            let _ = new_server.kill();
        }
        given
    }

    fn start_new_server(&self) -> Result<std::process::Child> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        let mut command = std::process::Command::new(&self.program);
        command.arg("--server").arg(&self.socket_path);
        if self.cli_assets.is_debug {
            command.arg("--debug");
        }
        command
            .env(FOLDER_ENV_VAR, &self.folder)
            .env(zellij_utils::envs::SESSION_NAME_ENV_KEY, &self.session_name)
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .with_context(|| format!("could not start {}", self.program.display()))
    }

    fn wait_until_ready(&self, new_server: &mut std::process::Child) -> Result<()> {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            if wait_for(&self.folder, READY, Duration::ZERO).is_ok() {
                return Ok(());
            }
            if let Ok(Some(status)) = new_server.try_wait() {
                bail!("{} ended ({})", self.program.display(), status);
            }
            if std::time::Instant::now() >= deadline {
                bail!(
                    "{} did not get ready: it may be a version that cannot take sessions over",
                    self.program.display()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Returns the terminals the new server has now.
    fn write_manifest(&self, new_server: u64) -> Result<HashSet<u32>> {
        let (reply, answer) = crossbeam::channel::bounded(1);
        // (through the pty thread: the screen gets it after all that the terminals wrote)
        self.senders
            .send_to_pty(crate::pty::PtyInstruction::HandOff {
                running: self.os_input.running_terminals(),
                reply,
            })?;
        let mut state: SessionState = answer
            .recv_timeout(Duration::from_secs(20))
            .context("the session did not answer")?;
        let (layout, _) =
            zellij_utils::session_serialization::serialize_session_layout(state.layout.into())
                .map_err(|e| anyhow!("could not save the layout: {}", e))?;
        let layout_path = self.folder.join(LAYOUT);
        std::fs::write(&layout_path, layout)?;
        let mut terminals = vec![];
        let in_layout: HashSet<u32> = state.terminals.keys().copied().collect();
        for handles in self.os_input.give_terminals(new_server, &in_layout)? {
            let Some(terminal) = state.terminals.remove(&handles.terminal_id) else {
                continue;
            };
            let replay = format!("terminal_{}.vt", handles.terminal_id);
            std::fs::write(self.folder.join(&replay), terminal.replay)?;
            terminals.push(Terminal {
                handles,
                run: terminal.run,
                replay,
            });
        }
        if !state.terminals.is_empty() {
            bail!(
                "the terminals {:?} could not be handed over",
                state.terminals.keys().collect::<Vec<_>>()
            );
        }
        let mut cli_assets = self.cli_assets.clone();
        cli_assets.layout = Some(zellij_utils::data::LayoutInfo::File(
            layout_path.display().to_string(),
            Default::default(),
        ));
        cli_assets.terminal_window_size = state.size;
        cli_assets.force_run_layout_commands = false;
        cli_assets.initial_panes = None;
        cli_assets.switch_context = None;
        cli_assets.host_terminal_env = Default::default();
        let manifest = Manifest {
            version: VERSION,
            old_server_pid: std::process::id(),
            session_name: self.session_name.clone(),
            cli_assets,
            terminals,
            view: state.view,
            processes: crate::owned_processes::give(new_server),
        };
        write_file(&self.folder, MANIFEST, &serde_json::to_vec(&manifest)?)?;
        Ok(in_layout)
    }
}

/// Ends this server at once: nothing is closed or saved, as the session goes on in another one.
#[cfg(windows)]
pub fn end_this_server() -> ! {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
    std::process::exit(0)
}

// ---------------------------------------------------------------------------
// The new server
// ---------------------------------------------------------------------------

struct Taking {
    folder: PathBuf,
    terminals: HashMap<u32, Terminal>,
    /// Those taken over whose contents are not shown yet
    replays: HashMap<u32, String>,
    view: ViewState,
}

enum ViewState {
    /// To be restored once every terminal is in its pane
    Saved(View),
    Restoring,
    Restored,
}

impl Taking {
    fn has_all_terminals(&self) -> bool {
        self.terminals.is_empty() && self.replays.is_empty()
    }
}

static TAKING: Mutex<Option<Taking>> = Mutex::new(None);

/// A session to take over, for the server to start.
pub struct Taken {
    pub cli_assets: CliAssets,
    /// New terminals get ids from here on
    pub next_terminal_id: u32,
}

/// When this server was started to take a session over: waits for the session, and for the server
/// that had it to end.
pub fn take() -> Result<Option<Taken>> {
    let Some(folder) = std::env::var_os(FOLDER_ENV_VAR).map(PathBuf::from) else {
        return Ok(None);
    };
    // (not for the programs in the panes)
    std::env::remove_var(FOLDER_ENV_VAR);
    write_file(&folder, READY, b"")?;
    wait_for(&folder, MANIFEST, TAKE_TIMEOUT).map_err(|e| anyhow!(e))?;
    let manifest: Manifest = serde_json::from_slice(&std::fs::read(folder.join(MANIFEST))?)?;
    if manifest.version != VERSION {
        bail!("the session is of a version that hands over in another way");
    }
    #[cfg(windows)]
    wait_for_end(manifest.old_server_pid)?;
    log::info!(
        "Taking over the session {} with {} terminals",
        manifest.session_name,
        manifest.terminals.len()
    );
    let terminals: HashMap<u32, Terminal> = manifest
        .terminals
        .into_iter()
        .map(|terminal| (terminal.handles.terminal_id, terminal))
        .collect();
    let next_terminal_id = terminals.keys().max().map_or(0, |id| id + 1);
    *TAKING.lock().unwrap() = Some(Taking {
        folder,
        terminals,
        replays: HashMap::new(),
        view: ViewState::Saved(manifest.view),
    });
    #[cfg(windows)]
    crate::owned_processes::receive(manifest.processes);
    Ok(Some(Taken {
        cli_assets: manifest.cli_assets,
        next_terminal_id,
    }))
}

#[cfg(windows)]
fn wait_for_end(pid: u32) -> Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            // (it ended already)
            return Ok(());
        }
        let ended = WaitForSingleObject(process, TAKE_TIMEOUT.as_millis() as u32);
        CloseHandle(process);
        if ended != WAIT_OBJECT_0 {
            bail!("the server that had the session did not end");
        }
    }
    Ok(())
}

/// Starts the session taken over, as its first client would, and lets go of the terminals that
/// did not end up in it.
#[cfg(windows)]
pub fn start_session(
    taken: Taken,
    socket_path: PathBuf,
    os_input: Box<dyn crate::os_input_output::ServerOsApi>,
) {
    use zellij_utils::ipc::{ClientToServerMsg, IpcSenderWithContext};
    let started = std::thread::Builder::new()
        .name("handoff".to_owned())
        .spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let connection = loop {
                match zellij_utils::pipe_pairs::connect_pair(&socket_path) {
                    Ok(connection) => break Some(connection),
                    Err(e) if std::time::Instant::now() >= deadline => {
                        log::error!("Could not start the session taken over: {}", e);
                        break None;
                    },
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            };
            let Some((stream, replies)) = connection else {
                return;
            };
            // (read, so that the server does not wait for this client)
            let _ = std::thread::Builder::new()
                .name("handoff_replies".to_owned())
                .spawn(move || {
                    let mut replies = std::io::BufReader::new(replies);
                    let _ = std::io::copy(&mut replies, &mut std::io::sink());
                });
            let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
            if let Err(e) = sender.send_client_msg(ClientToServerMsg::FirstClientConnected {
                cli_assets: taken.cli_assets,
                is_web_client: false,
            }) {
                log::error!("Could not start the session taken over: {}", e);
            }
            // (this client stays until the terminals are there, so that they keep their size)
            let deadline = std::time::Instant::now() + ADOPT_TIMEOUT;
            while !finish_if_done() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let left = TAKING.lock().unwrap().take();
            if let Some(left) = left {
                for (terminal_id, terminal) in left.terminals {
                    log::error!("No pane took over the terminal {}", terminal_id);
                    os_input.close_given_terminal(terminal.handles);
                }
                let _ = write_file(&left.folder, DONE, b"");
            }
            // (the clients that come back get the tab this one is in)
            std::thread::sleep(Duration::from_secs(2));
            let _ = sender.send_client_msg(ClientToServerMsg::ClientExited);
        });
    if let Err(e) = started {
        log::error!("Could not start the session taken over: {}", e);
    }
}

/// Once every terminal is in its pane with its contents: clients can come back.
fn finish_if_done() -> bool {
    let mut taking = TAKING.lock().unwrap();
    let done = taking.as_ref().map_or(true, |t| {
        t.has_all_terminals() && matches!(t.view, ViewState::Restored)
    });
    if done {
        if let Some(taking) = taking.take() {
            // (all the contents of the panes are in there)
            if let Ok(entries) = std::fs::read_dir(&taking.folder) {
                for entry in entries.flatten() {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
            if let Err(e) = write_file(&taking.folder, DONE, b"") {
                log::error!("Could not tell the clients of the handoff: {}", e);
            }
        }
    }
    done
}

/// The terminal that `run` stands for, to take over, and what its pane was opened with.
pub fn take_terminal(run: Option<&Run>) -> Option<(TerminalHandles, Option<Run>)> {
    let terminal_id = adopted_terminal_id(run)?;
    let mut taking = TAKING.lock().unwrap();
    let taking = taking.as_mut()?;
    let terminal = taking.terminals.remove(&terminal_id)?;
    let replay = std::fs::read(taking.folder.join(&terminal.replay))
        .map(|replay| String::from_utf8_lossy(&replay).into_owned())
        .unwrap_or_default();
    taking.replays.insert(terminal_id, replay);
    Some((terminal.handles, terminal.run))
}

/// What to show in the pane of the terminal just taken over.
pub fn replay_of(terminal_id: u32) -> Option<String> {
    TAKING
        .lock()
        .unwrap()
        .as_mut()
        .and_then(|taking| taking.replays.get(&terminal_id).cloned())
}

/// It is shown (or its pane could not be made).
pub fn replayed(terminal_id: u32) {
    if let Some(taking) = TAKING.lock().unwrap().as_mut() {
        taking.replays.remove(&terminal_id);
    }
}

/// How the session was shown, once, when every terminal is in its pane. `view_restored` is to
/// follow.
pub fn view_to_restore() -> Option<View> {
    let mut taking = TAKING.lock().unwrap();
    let taking = taking
        .as_mut()
        .filter(|taking| taking.has_all_terminals())?;
    if !matches!(taking.view, ViewState::Saved(_)) {
        return None;
    }
    match std::mem::replace(&mut taking.view, ViewState::Restoring) {
        ViewState::Saved(view) => Some(view),
        _ => None,
    }
}

pub fn view_restored() {
    if let Some(taking) = TAKING.lock().unwrap().as_mut() {
        taking.view = ViewState::Restored;
    }
}

/// What the panes of the running terminals were opened with, in place of the commands standing
/// for them.
pub fn restore_runs(
    layout: &mut TiledPaneLayout,
    floating_panes: &mut [FloatingPaneLayout],
    runs: &HashMap<u32, Option<Run>>,
) {
    fn restore(run: &mut Option<Run>, runs: &HashMap<u32, Option<Run>>) {
        if let Some(original) = adopted_terminal_id(run.as_ref()).and_then(|id| runs.get(&id)) {
            *run = original.clone();
        }
    }
    fn restore_in(layout: &mut TiledPaneLayout, runs: &HashMap<u32, Option<Run>>) {
        restore(&mut layout.run, runs);
        for child in layout.children.iter_mut() {
            restore_in(child, runs);
        }
    }
    if runs.is_empty() {
        return;
    }
    restore_in(layout, runs);
    for pane in floating_panes.iter_mut() {
        restore(&mut pane.run, runs);
    }
}

/// The OSC 7501 that tells what the program in a pane last reported about itself, eg. that an
/// agent is there and works. One that is done is idle by now, so that no one is notified again.
pub fn program_status_osc(record: &zellij_utils::attention::ProgramStatusRecord) -> String {
    use base64::Engine as _;
    use zellij_utils::attention::ProgramState;
    let encode = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);
    let state = match record.state() {
        ProgramState::Done | ProgramState::Error => ProgramState::Idle,
        state => state,
    };
    let mut body = format!("state={}", state.as_str());
    if let Some(app) = &record.app {
        body.push_str(&format!(":app={}", app));
    }
    if let (ProgramState::Blocked, Some(kind)) = (state, &record.kind) {
        body.push_str(&format!(":kind={}", kind.as_str()));
    }
    if let Some(title) = &record.title {
        body.push_str(&format!(":title={}", encode(title)));
    }
    if let (true, Some(msg)) = (state != ProgramState::Idle, &record.msg) {
        body.push_str(&format!(":msg={}", encode(msg)));
    }
    format!("\u{1b}]7501;{}\u{1b}\\", body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_get_back_what_they_were_opened_with() {
        let shell = Some(Run::Cwd(PathBuf::from("/tmp")));
        let runs = HashMap::from([(3, shell.clone()), (4, None)]);
        let pane = |run| TiledPaneLayout {
            run,
            ..Default::default()
        };
        let mut layout = TiledPaneLayout {
            children: vec![
                pane(Some(adopt_command(3))),
                pane(Some(adopt_command(4))),
                pane(Some(adopt_command(5))),
            ],
            ..Default::default()
        };
        let mut floating = vec![FloatingPaneLayout {
            run: Some(adopt_command(3)),
            ..FloatingPaneLayout::new()
        }];
        restore_runs(&mut layout, &mut floating, &runs);
        assert_eq!(layout.children[0].run, shell);
        assert_eq!(layout.children[1].run, None);
        // (not one that was taken over)
        assert_eq!(layout.children[2].run, Some(adopt_command(5)));
        assert_eq!(floating[0].run, shell);
    }

    #[test]
    fn the_command_of_a_terminal_survives_the_layout_file() {
        let layout = "layout {\n pane command=\"zellij:adopt-terminal\" {\n args \"7\"\n }\n}";
        let layout =
            zellij_utils::input::layout::Layout::from_kdl(layout, None, None, None).unwrap();
        let (tiled, _) = layout.template.unwrap();
        assert_eq!(
            tiled
                .extract_run_instructions()
                .iter()
                .filter_map(|run| adopted_terminal_id(run.as_ref()))
                .collect::<Vec<_>>(),
            vec![7]
        );
    }
}
