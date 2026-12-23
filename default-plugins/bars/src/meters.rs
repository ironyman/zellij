//! The system resource meters (the `system_meters` option), drawn in place of the right side of
//! the tab bar or the status/compact bar.

use std::collections::BTreeMap;
use zellij_tile::prelude::*;

// disk throughput (where the server cannot tell how busy the disk is) is shown relative to a
// recent peak, which decays so that a single burst does not flatten the meter for the rest of
// the session
const DISK_PEAK_DECAY: f64 = 0.95;

const WARN_PERCENT: f64 = 70.0;
const CRITICAL_PERCENT: f64 = 90.0;

/// What clicking the meters sends to the command palette (right clicking them opens a menu, see
/// `tab_menu`).
pub const AGENTS_MESSAGE: &str = "show_agents";
pub const AGENT_STATUS_MESSAGE: &str = "show_agent_status";
pub const AI_TASKS_MESSAGE: &str = "show_ai_tasks";
pub const GIT_CHANGES_MESSAGE: &str = "show_git_changes";
pub const GIT_REPOS_MESSAGE: &str = "show_git_repos";
pub const LAZYGIT_MESSAGE: &str = "open_lazygit";
pub const FILES_MESSAGE: &str = "open_files";
pub const CPU_MESSAGE: &str = "show_cpu";
pub const MEMORY_MESSAGE: &str = "show_memory";
pub const YAZI_MESSAGE: &str = "open_yazi";
pub const NVIM_MESSAGE: &str = "open_nvim";
pub const TASK_MANAGER_MESSAGE: &str = "launch_task_manager";
pub const BRIDGE_STATUS_MESSAGE: &str = "bridge_status";
pub const START_BRIDGE_MESSAGE: &str = "start_bridge";
pub const STOP_BRIDGE_MESSAGE: &str = "stop_bridge";
/// The arguments a click on a meter sends with its message: show or hide the pane the message
/// opens if there is one, or (a Ctrl click) open another one, floating.
pub const TOGGLE_ARG: &str = "toggle";
pub const NEW_PANE_ARG: &str = "new_pane";

/// The meters as clicking them goes: each has a menu, which right clicking it opens (the two
/// AI usage meters share one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeterMenu {
    AiUsage,
    Git,
    Cpu,
    Ram,
    Disk,
    Net,
}

impl MeterMenu {
    pub const ALL: [MeterMenu; 6] = [
        MeterMenu::AiUsage,
        MeterMenu::Git,
        MeterMenu::Cpu,
        MeterMenu::Ram,
        MeterMenu::Disk,
        MeterMenu::Net,
    ];
    fn of_meter(meter: SystemMeter) -> MeterMenu {
        match meter {
            SystemMeter::ClaudeSession | SystemMeter::ClaudeWeekly => MeterMenu::AiUsage,
            SystemMeter::Git => MeterMenu::Git,
            SystemMeter::Cpu => MeterMenu::Cpu,
            SystemMeter::Ram => MeterMenu::Ram,
            SystemMeter::Disk => MeterMenu::Disk,
            SystemMeter::Net => MeterMenu::Net,
        }
    }
    /// The message to the command palette that clicking the meter sends (the first item of its
    /// menu): the AI usage meters show the Agent status page (the AI agents in panes and how each
    /// is going), the git
    /// meter the Git changes page and the disk meter the file manager (for the focused pane's
    /// folder), the CPU and memory meters the CPU and Memory pages (a task manager), and the
    /// network meter the status of the Zellij Remote bridge.
    pub fn click_message(self) -> &'static str {
        match self {
            MeterMenu::AiUsage => AGENT_STATUS_MESSAGE,
            MeterMenu::Git => GIT_CHANGES_MESSAGE,
            MeterMenu::Disk => FILES_MESSAGE,
            MeterMenu::Net => BRIDGE_STATUS_MESSAGE,
            MeterMenu::Cpu => CPU_MESSAGE,
            MeterMenu::Ram => MEMORY_MESSAGE,
        }
    }
}

/// Where the meters are in a bar, in its columns: all of them, and each meter (with its label).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct MetersRanges {
    pub all: Option<(usize, usize)>,
    pub targets: Vec<((usize, usize), MeterMenu)>,
}

impl MetersRanges {
    /// For meters drawn at `all`, the click targets at `targets` columns from their start (see
    /// `SystemMeters::click_targets`).
    pub fn new(all: Option<(usize, usize)>, targets: Vec<((usize, usize), MeterMenu)>) -> Self {
        let targets = match all {
            Some((start, _)) => targets
                .into_iter()
                .map(|((from, to), meter)| ((start + from, start + to), meter))
                .collect(),
            None => vec![],
        };
        MetersRanges { all, targets }
    }
    /// Whether `col` is on the meters (on one or between them).
    pub fn contains(&self, col: usize) -> bool {
        self.all
            .map_or(false, |(start, end)| col >= start && col < end)
    }
    /// The meter at `col`, if there is one.
    pub fn meter_at(&self, col: usize) -> Option<MeterMenu> {
        self.targets
            .iter()
            .find(|((start, end), _)| col >= *start && col < *end)
            .map(|(_, meter)| *meter)
    }
    /// Clicking a meter asks the command palette (which runs in the background) to do what the
    /// meter does (eg. show the agents) - and between the meters, to show the CPU page.
    /// Returns whether `col` was on the meters.
    pub fn click(&self, col: usize) -> bool {
        self.click_with(col, false)
    }
    /// Like `click`: a click shows or hides the meter's pane if there is one (and opens it, docked
    /// where the dock layout puts it, if there is not); with `new_pane` (a Ctrl click) it opens
    /// another one, floating.
    pub fn click_with(&self, col: usize, new_pane: bool) -> bool {
        let within = |(start, end): (usize, usize)| col >= start && col < end;
        let message = if let Some((_, meter)) =
            self.targets.iter().find(|(range, _)| within(*range))
        {
            meter.click_message()
        } else if self.all.map_or(false, within) {
            CPU_MESSAGE
        } else {
            return false;
        };
        let how = if new_pane { NEW_PANE_ARG } else { TOGGLE_ARG };
        message_palette_with_args(message, BTreeMap::from([(how.to_owned(), "true".to_owned())]));
        true
    }
    /// If `col` is on a meter: its menu, the column the meter starts at (the first of the Claude
    /// usage meters, for theirs), and the one all the meters end at.
    pub fn menu_at(&self, col: usize) -> Option<(MeterMenu, usize, usize)> {
        let (_, all_end) = self.all?;
        let (_, meter) = self
            .targets
            .iter()
            .find(|((start, end), _)| col >= *start && col < *end)?;
        let ((start, _), _) = self.targets.iter().find(|(_, m)| m == meter)?;
        Some((*meter, *start, all_end))
    }
}

/// A left button press on the meters of a bar, until it is released. Dragging moves the meter
/// pressed on along the bar as it goes (see `hold`), and releasing it - anywhere - keeps the
/// order it was moved to (see `release`). Released where it was pressed, without moving a
/// meter, it is a click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeterPress {
    pub slot_id: SlotId,
    pub client_id: ClientId,
    col: usize,
    meter: Option<MeterMenu>,
    // the order of the meters when it was pressed
    original: Vec<SystemMeter>,
    // whether the pointer moved while it was held: then releasing it is never a click, even back
    // where it was pressed
    dragged: bool,
    // pressed with Ctrl: the click opens another pane (see `MetersRanges::click_with`)
    pub new_pane: bool,
}

/// What releasing a `MeterPress` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeterRelease {
    /// what clicking at this column does (see `MetersRanges::click`)
    Click(usize),
    /// shows the meters in this order (the `system_meters` option)
    Reorder(Vec<SystemMeter>),
    Nothing,
}

impl MeterPress {
    /// For a press at `col` of a slot's meters, if it is on them.
    pub fn at(
        ranges: &MetersRanges,
        col: usize,
        slot_id: SlotId,
        client_id: ClientId,
        meters: &SystemMeters,
    ) -> Option<MeterPress> {
        ranges.contains(col).then(|| MeterPress {
            slot_id,
            client_id,
            col,
            meter: ranges.meter_at(col),
            original: meters.configured().to_vec(),
            dragged: false,
            new_pane: false,
        })
    }
    /// The order of the meters when it was pressed.
    pub fn original_order(&self) -> Vec<SystemMeter> {
        self.original.clone()
    }
    /// The order the meters take with the button held at `col`, if it moves the meter pressed
    /// on: onto another meter (or past the first or the last one), once the meter would be
    /// under the pointer in its new place - so that it does not move back and forth between
    /// meters of different widths.
    pub fn hold(
        &mut self,
        ranges: &MetersRanges,
        col: usize,
        meters: &SystemMeters,
    ) -> Option<Vec<SystemMeter>> {
        self.dragged |= col != self.col;
        let from = self.meter?;
        let range_of = |meter: MeterMenu| {
            ranges
                .targets
                .iter()
                .find(|(_, m)| *m == meter)
                .map(|(range, _)| *range)
        };
        let (from_start, from_end) = range_of(from)?;
        let width = from_end - from_start;
        let (first, last) = (ranges.targets.first()?, ranges.targets.last()?);
        let to = match ranges.meter_at(col) {
            Some(to) => to,
            None if col < first.0 .0 => first.1,
            None if col >= last.0 .1 => last.1,
            None => return None,
        };
        if to == from {
            return None;
        }
        let (to_start, to_end) = range_of(to)?;
        let lands_on_it = if to_start > from_start {
            col >= to_end.saturating_sub(width)
        } else {
            col < to_start + width
        };
        if !lands_on_it {
            return None;
        }
        meters.moved(from, to)
    }
    /// What releasing it at `col` does: keeps the order the meters were moved to, if they were
    /// - otherwise, if it was not dragged and is back on the meter it was pressed on (or between
    /// the meters, where it was pressed between them), what clicking there does.
    pub fn release(
        &self,
        ranges: &MetersRanges,
        col: usize,
        meters: &SystemMeters,
    ) -> MeterRelease {
        if meters.configured() != self.original.as_slice() {
            return MeterRelease::Reorder(meters.configured().to_vec());
        }
        if !self.dragged && ranges.contains(col) && ranges.meter_at(col) == self.meter {
            MeterRelease::Click(self.col)
        } else {
            MeterRelease::Nothing
        }
    }
}

/// The `system_meters` setting that shows `meters`, in order.
pub fn system_meters_setting(meters: &[SystemMeter]) -> String {
    let names: Vec<&str> = meters.iter().map(|meter| meter.name()).collect();
    format!("system_meters \"{}\"", names.join(" "))
}

/// Sends a message to the command palette. This is what a `MessagePlugin "zellij:command-palette"`
/// keybinding does - a message sent with `pipe_message_to_plugin` carries the caller's cwd in its
/// plugin configuration, which does not match the running palette, so the server would start (and
/// show) another palette.
pub fn message_palette(name: &str) {
    message_palette_with_payload(name, None);
}

pub fn message_palette_with_payload(name: &str, payload: Option<String>) {
    send_to_palette(name, payload, None);
}

pub fn message_palette_with_args(name: &str, args: BTreeMap<String, String>) {
    send_to_palette(name, None, Some(args));
}

fn send_to_palette(name: &str, payload: Option<String>, args: Option<BTreeMap<String, String>>) {
    let action = actions::Action::KeybindPipe {
        name: Some(name.to_owned()),
        payload,
        args,
        plugin: Some("zellij:command-palette".to_owned()),
        plugin_id: None,
        configuration: None,
        launch_new: false,
        skip_cache: false,
        floating: Some(false),
        in_place: None,
        cwd: None,
        pane_title: None,
    };
    run_action(action, BTreeMap::new());
}

/// Where the meters ended up in a rendered line: they are drawn at its end (after any padding),
/// so they take the last `meters_len` columns if the last part ends with them.
pub fn meters_range<'a>(
    parts: impl Iterator<Item = (&'a str, usize)>,
    meters: Option<&(String, usize)>,
) -> Option<(usize, usize)> {
    let (meters, meters_len) = meters?;
    let mut line_len = 0;
    let mut last_part = "";
    for (part, len) in parts {
        line_len += len;
        last_part = part;
    }
    if last_part.ends_with(meters.as_str()) {
        Some((line_len.saturating_sub(*meters_len), line_len))
    } else {
        None
    }
}

#[derive(Debug, Default)]
pub struct SystemMeters {
    stats: Option<SystemStats>,
    // how loaded each meter was in the sample before (the braille style shows both)
    previous: Vec<(SystemMeter, f64)>,
    disk_peak: f64,
    // the order the meters are being dragged into (see `MeterPress`), and how many more samples
    // to keep it for once it was released and saved - until the samples come in that order
    // (None while the meter is still held)
    preview: Option<(Vec<SystemMeter>, Option<u8>)>,
}

// how many samples (about a second apart) a saved order is kept for while it is not in them
const PREVIEW_SAMPLES: u8 = 5;

impl SystemMeters {
    /// Shows the meters in `order` until it is released (see `end_preview`), whatever order the
    /// samples have.
    pub fn preview(&mut self, order: Vec<SystemMeter>) {
        if let Some(stats) = self.stats.as_mut() {
            stats.meters = order.clone();
        }
        self.preview = Some((order, None));
    }
    /// Ends the preview: kept until the samples come in its order if it was `saved`, otherwise
    /// dropped (and the order it had before is shown again).
    pub fn end_preview(&mut self, saved: bool, original: &[SystemMeter]) {
        match self.preview.as_mut() {
            Some((_, samples)) if saved => *samples = Some(PREVIEW_SAMPLES),
            _ => {
                if self.preview.take().is_some() {
                    if let Some(stats) = self.stats.as_mut() {
                        stats.meters = original.to_vec();
                    }
                }
            },
        }
    }
    /// Returns whether anything visible changed.
    pub fn update(&mut self, mut stats: SystemStats) -> bool {
        if let Some((order, samples)) = self.preview.as_mut() {
            if stats.meters == *order || *samples == Some(0) {
                self.preview = None;
            } else {
                stats.meters = order.clone();
                if let Some(samples) = samples {
                    *samples -= 1;
                }
            }
        }
        if let Some(old) = &self.stats {
            self.previous = old
                .meters
                .iter()
                .map(|meter| (*meter, old.meter_percent(*meter, self.disk_peak)))
                .collect();
        }
        self.disk_peak =
            (self.disk_peak * DISK_PEAK_DECAY).max(stats.disk_bytes_per_second() as f64);
        let was_shown = self.stats.as_ref().map(|s| !s.meters.is_empty());
        let is_shown = !stats.meters.is_empty();
        let changed = is_shown || was_shown != Some(is_shown);
        self.stats = Some(stats);
        changed
    }
    /// The meters that fit in `max_len` columns: when they do not all fit, the ones at the end
    /// the `system_meters_hide_from` option names go, one at a time. None if not even one fits.
    fn fitting(&self, max_len: usize) -> Option<SystemStats> {
        let stats = self.stats.as_ref()?;
        let mut fitting = stats.clone();
        fitting.meters.retain(|meter| stats.is_shown(*meter));
        while !fitting.meters.is_empty() && self.len_of(&fitting) > max_len {
            match stats.hide_from {
                SystemMetersHideFrom::Right => {
                    fitting.meters.pop();
                },
                SystemMetersHideFrom::Left => {
                    fitting.meters.remove(0);
                },
            }
        }
        (!fitting.meters.is_empty()).then_some(fitting)
    }
    /// How many columns `stats` take when rendered, with the space on either side.
    fn len_of(&self, stats: &SystemStats) -> usize {
        let parts = stats.system_meters_parts(&self.previous, self.disk_peak);
        2 + parts
            .iter()
            .map(|part| part.text.chars().count())
            .sum::<usize>()
    }
    /// Where each meter (with its label) is in the meters rendered in `max_len` columns, in
    /// columns from their start.
    pub fn click_targets(&self, max_len: usize) -> Vec<((usize, usize), MeterMenu)> {
        let Some(stats) = self.fitting(max_len) else {
            return vec![];
        };
        // after the space the meters start with (see `render`)
        let mut col = 1;
        let mut targets: Vec<((usize, usize), MeterMenu)> = vec![];
        for part in stats.system_meters_parts(&self.previous, self.disk_peak) {
            let len = part.text.chars().count();
            if let Some(meter) = part.meter.map(MeterMenu::of_meter) {
                match targets.last_mut() {
                    Some(((_, end), last)) if *end == col && *last == meter => *end += len,
                    _ => targets.push(((col, col + len), meter)),
                }
            }
            col += len;
        }
        targets
    }
    /// The meters the `system_meters` option lists, in its order (shown or not: the git meter is
    /// not outside of a repository, and some may not fit).
    pub fn configured(&self) -> &[SystemMeter] {
        self.stats.as_ref().map_or(&[], |stats| &stats.meters)
    }
    /// The `system_meters` list with `meter` shown or hidden: one shown again goes back where
    /// the default order (`SystemMeter::ALL`) puts it among the others.
    pub fn toggled(&self, meter: SystemMeter) -> Vec<SystemMeter> {
        let mut meters = self.configured().to_vec();
        if let Some(index) = meters.iter().position(|m| *m == meter) {
            meters.remove(index);
            return meters;
        }
        let rank = |m: &SystemMeter| SystemMeter::ALL.iter().position(|a| a == m);
        // after the last one the default order puts before it
        let at = meters
            .iter()
            .rposition(|m| rank(m) < rank(&meter))
            .map_or(0, |index| index + 1);
        meters.insert(at, meter);
        meters
    }
    /// The `system_meters` list with the meters of `from` (both AI usage meters, for theirs)
    /// moved to where those of `to` are: after them when moved right, before them when moved left.
    /// None if that changes nothing.
    pub fn moved(&self, from: MeterMenu, to: MeterMenu) -> Option<Vec<SystemMeter>> {
        let order = self.configured();
        let of = |menu: MeterMenu| move |m: &&SystemMeter| MeterMenu::of_meter(**m) == menu;
        let from_index = order.iter().position(|m| of(from)(&m))?;
        let to_index = order.iter().position(|m| of(to)(&m))?;
        let dragged: Vec<SystemMeter> = order.iter().filter(of(from)).copied().collect();
        let mut rest: Vec<SystemMeter> = order.iter().filter(|m| !of(from)(m)).copied().collect();
        let at = if to_index > from_index {
            rest.iter().rposition(|m| of(to)(&m))? + 1
        } else {
            rest.iter().position(|m| of(to)(&m))?
        };
        rest.splice(at..at, dragged);
        (rest != order).then_some(rest)
    }
    /// How much of the weekly limit of the `ai_usage_agent`'s subscription is used, once known.
    pub fn claude_weekly_percent(&self) -> Option<f32> {
        self.stats.as_ref()?.claude_weekly_percent
    }
    /// How much of its session (about 5 hours) limit is used, if it has one and it is known.
    pub fn claude_session_percent(&self) -> Option<f32> {
        self.stats.as_ref()?.claude_session_percent
    }
    /// The AI agent whose usage the `ai` meters show (the `ai_usage_agent` option).
    pub fn ai_usage_agent(&self) -> AiAgent {
        self.stats
            .as_ref()
            .and_then(|stats| AiAgent::from_name(&stats.ai_usage_agent))
            .unwrap_or(AiAgent::Claude)
    }
    /// Whether the AI menu groups the AI agent panes by folder (`agent_panes_group_by_path`).
    pub fn agent_panes_group_by_path(&self) -> bool {
        self.stats
            .as_ref()
            .map_or(false, |stats| stats.agent_panes_group_by_path)
    }
    /// How the AI menu shows the AI agent panes' folders (`agent_panes_path`).
    pub fn agent_panes_path(&self) -> AgentPanesPath {
        self.stats
            .as_ref()
            .map_or(AgentPanesPath::Last, |stats| stats.agent_panes_path)
    }
    pub fn are_shown_at(&self, position: SystemMetersPosition) -> bool {
        self.stats.as_ref().map_or(false, |stats| {
            !stats.meters.is_empty() && stats.position == position
        })
    }
    /// The meters for the bar at `position`, if they are shown there, and how many columns they
    /// take - at most `max_len` (see `fitting`).
    pub fn render(
        &self,
        position: SystemMetersPosition,
        palette: &Styling,
        max_len: usize,
    ) -> Option<(String, usize)> {
        if !self.are_shown_at(position) {
            return None;
        }
        let stats = self.fitting(max_len)?;
        let painter = Painter { palette };
        let mut output = painter.label(" ");
        let mut len = 1;
        for part in stats.system_meters_parts(&self.previous, self.disk_peak) {
            output.push_str(&match part.percent {
                Some(percent) => painter.level(&part.text, percent),
                None => painter.label(&part.text),
            });
            len += part.text.chars().count();
        }
        output.push_str(&painter.label(" "));
        len += 1;
        Some((output, len))
    }
}

struct Painter<'a> {
    palette: &'a Styling,
}

/// The SGR parameters that set `color` as the foreground (or the background).
fn sgr_color(color: PaletteColor, foreground: bool) -> String {
    let layer = if foreground { 38 } else { 48 };
    match color {
        PaletteColor::Rgb((r, g, b)) => format!("{};2;{};{};{}", layer, r, g, b),
        PaletteColor::EightBit(index) => format!("{};5;{}", layer, index),
    }
}

/// `text` in `foreground` on the terminal's own background (so the meters are transparent, like
/// the rest of the tab bar), `attribute` being an SGR attribute (eg. 1 for bold).
fn paint(text: &str, foreground: PaletteColor, attribute: u8) -> String {
    format!(
        "\u{1b}[0;{};{}m{}\u{1b}[m",
        attribute,
        sgr_color(foreground, true),
        text
    )
}

impl<'a> Painter<'a> {
    fn label(&self, text: &str) -> String {
        let colors = self.palette.text_unselected;
        paint(text, colors.base, 2)
    }
    fn level(&self, text: &str, percent: f64) -> String {
        let colors = self.palette.text_unselected;
        let foreground = if percent >= CRITICAL_PERCENT {
            self.palette.exit_code_error.base
        } else if percent >= WARN_PERCENT {
            colors.emphasis_0
        } else {
            self.palette.exit_code_success.base
        };
        paint(text, foreground, 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn stats(meters: Vec<SystemMeter>, style: SystemMetersStyle) -> SystemStats {
        SystemStats {
            meters,
            position: SystemMetersPosition::Bottom,
            style,
            labels: SystemMetersLabels::Letters,
            hide_from: SystemMetersHideFrom::Right,
            cpu_percent: 95.0,
            memory_used_bytes: 1,
            memory_total_bytes: 4,
            disk_read_bytes_per_second: 2 * MIB,
            disk_write_bytes_per_second: 0,
            disk_busy_percent: Some(40.0),
            network_received_bytes_per_second: 3 * MIB,
            network_transmitted_bytes_per_second: MIB,
            network_peak_bytes_per_second: 8 * MIB,
            claude_session_percent: Some(65.0),
            // not read yet
            claude_weekly_percent: None,
            ai_usage_agent: "claude".to_owned(),
            agent_panes_group_by_path: false,
            agent_panes_path: AgentPanesPath::Last,
            // not in a repository
            git_changes: None,
        }
    }

    #[test]
    fn a_meter_is_hidden_from_the_list_and_shown_again_in_its_default_place() {
        use SystemMeter::*;
        let mut meters = SystemMeters::default();
        meters.update(stats(
            vec![Git, Cpu, ClaudeSession],
            SystemMetersStyle::Text,
        ));
        assert_eq!(meters.toggled(Cpu), vec![Git, ClaudeSession]);
        // after the last one the default order puts before it (the configured order is kept)
        assert_eq!(meters.toggled(Ram), vec![Git, Cpu, Ram, ClaudeSession]);
        assert_eq!(meters.toggled(Disk), vec![Git, Cpu, Disk, ClaudeSession]);
        assert_eq!(
            meters.toggled(ClaudeWeekly),
            vec![Git, Cpu, ClaudeSession, ClaudeWeekly]
        );
        // first, when none comes before it
        meters.update(stats(vec![Ram, Git], SystemMetersStyle::Text));
        assert_eq!(meters.toggled(Cpu), vec![Cpu, Ram, Git]);
    }

    #[test]
    fn a_meter_dragged_onto_another_moves_there_and_one_released_where_it_was_pressed_clicks() {
        use SystemMeter::*;
        let mut meters = SystemMeters::default();
        meters.update(stats(
            vec![Cpu, Ram, ClaudeSession, ClaudeWeekly, Net],
            SystemMetersStyle::Text,
        ));
        // right: after it; left: before it; the AI usage meters move together
        assert_eq!(
            meters.moved(MeterMenu::Cpu, MeterMenu::Net),
            Some(vec![Ram, ClaudeSession, ClaudeWeekly, Net, Cpu])
        );
        assert_eq!(
            meters.moved(MeterMenu::Net, MeterMenu::Ram),
            Some(vec![Cpu, Net, Ram, ClaudeSession, ClaudeWeekly])
        );
        assert_eq!(
            meters.moved(MeterMenu::AiUsage, MeterMenu::Cpu),
            Some(vec![ClaudeSession, ClaudeWeekly, Cpu, Ram, Net])
        );
        assert_eq!(
            meters.moved(MeterMenu::Cpu, MeterMenu::AiUsage),
            Some(vec![Ram, ClaudeSession, ClaudeWeekly, Cpu, Net])
        );
        assert_eq!(meters.moved(MeterMenu::Cpu, MeterMenu::Disk), None);

        // CPU at 11..15 and RAM at 16..20, of the meters at 10..30
        meters.update(stats(vec![Cpu, Ram, Net], SystemMetersStyle::Text));
        let ranges = MetersRanges::new(
            Some((10, 30)),
            vec![((1, 5), MeterMenu::Cpu), ((6, 10), MeterMenu::Ram)],
        );
        let mut press = MeterPress::at(&ranges, 12, 1, 1, &meters).unwrap();
        assert_eq!(MeterPress::at(&ranges, 5, 1, 1, &meters), None);
        // released on it without moving: a click; elsewhere, nothing
        assert_eq!(press.release(&ranges, 14, &meters), MeterRelease::Click(12));
        assert_eq!(press.release(&ranges, 15, &meters), MeterRelease::Nothing);
        assert_eq!(press.release(&ranges, 40, &meters), MeterRelease::Nothing);
        // held over itself or between the meters, nothing moves; over RAM, CPU moves after it
        // (as soon as CPU would be under the pointer there: both are 4 columns wide)
        assert_eq!(press.hold(&ranges, 14, &meters), None);
        assert_eq!(press.hold(&ranges, 15, &meters), None);
        assert_eq!(press.hold(&ranges, 16, &meters), Some(vec![Ram, Cpu, Net]));
        // and past the last meter too
        assert_eq!(press.hold(&ranges, 29, &meters), Some(vec![Ram, Cpu, Net]));
        // once moved, released anywhere keeps the order
        meters.preview(vec![Ram, Cpu, Net]);
        assert_eq!(meters.configured(), &[Ram, Cpu, Net]);
        assert_eq!(
            press.release(&ranges, 40, &meters),
            MeterRelease::Reorder(vec![Ram, Cpu, Net])
        );
        // the samples keep coming in the old order until the setting is read: the saved order
        // stays until they come in it (or for a few samples)
        meters.end_preview(true, &press.original_order());
        meters.update(stats(vec![Cpu, Ram, Net], SystemMetersStyle::Text));
        assert_eq!(meters.configured(), &[Ram, Cpu, Net]);
        meters.update(stats(vec![Ram, Cpu, Net], SystemMetersStyle::Text));
        meters.update(stats(vec![Cpu, Ram, Net], SystemMetersStyle::Text));
        assert_eq!(meters.configured(), &[Cpu, Ram, Net]);
        // dropped without saving, the order goes back
        meters.preview(vec![Ram, Cpu, Net]);
        meters.end_preview(false, &[Cpu, Ram, Net]);
        assert_eq!(meters.configured(), &[Cpu, Ram, Net]);
        // dragged and brought back where it was pressed: not a click
        assert_eq!(press.release(&ranges, 12, &meters), MeterRelease::Nothing);
        let mut press = MeterPress::at(&ranges, 12, 1, 1, &meters).unwrap();
        assert_eq!(press.hold(&ranges, 12, &meters), None);
        assert_eq!(press.release(&ranges, 12, &meters), MeterRelease::Click(12));
        // a narrow meter moves onto a wide one only once it would be under the pointer: Disk (4
        // wide, at 20..24) onto AI (8 wide, at 11..19) when the pointer is before 15; AI onto Disk
        // as soon as it is over it
        meters.update(stats(vec![ClaudeSession, Disk], SystemMetersStyle::Text));
        let ranges = MetersRanges::new(
            Some((10, 30)),
            vec![((1, 9), MeterMenu::AiUsage), ((10, 14), MeterMenu::Disk)],
        );
        let mut press = MeterPress::at(&ranges, 12, 1, 1, &meters).unwrap();
        assert_eq!(
            press.hold(&ranges, 20, &meters),
            Some(vec![Disk, ClaudeSession])
        );
        let mut press = MeterPress::at(&ranges, 22, 1, 1, &meters).unwrap();
        assert_eq!(press.hold(&ranges, 18, &meters), None);
        assert_eq!(
            press.hold(&ranges, 14, &meters),
            Some(vec![Disk, ClaudeSession])
        );
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut in_escape = false;
        for c in s.chars() {
            match (in_escape, c) {
                (false, '\u{1b}') => in_escape = true,
                (true, 'm') => in_escape = false,
                (true, _) => {},
                (false, c) => out.push(c),
            }
        }
        out
    }

    fn rendered(meters: &SystemMeters) -> String {
        let (output, len) = meters
            .render(
                SystemMetersPosition::Bottom,
                &Styling::default(),
                usize::MAX,
            )
            .unwrap();
        let output = strip_ansi(&output);
        assert_eq!(len, output.chars().count());
        output
    }

    #[test]
    fn an_agent_without_a_5_hour_limit_shows_its_weekly_usage_once() {
        let mut meters = SystemMeters::default();
        let mut weekly_only = stats(vec![SystemMeter::ClaudeSession], SystemMetersStyle::Text);
        weekly_only.labels = SystemMetersLabels::Ascii;
        weekly_only.ai_usage_agent = "antigravity".to_owned();
        weekly_only.claude_session_percent = None;
        weekly_only.claude_weekly_percent = Some(7.0);
        meters.update(weekly_only.clone());
        assert_eq!(rendered(&meters), " AI7   7% ");
        // (with both AI meters configured, it is drawn once)
        weekly_only.meters = vec![SystemMeter::ClaudeSession, SystemMeter::ClaudeWeekly];
        meters.update(weekly_only.clone());
        assert_eq!(rendered(&meters), " AI7   7% ");
        // before the usage was read, the 5-hour meter is not known yet
        weekly_only.claude_weekly_percent = None;
        meters.update(weekly_only);
        assert_eq!(rendered(&meters), " AI   -% AI7   -% ");
    }

    #[test]
    fn renders_each_style_and_labels_only_at_its_position() {
        let mut meters = SystemMeters::default();
        let all = SystemMeter::ALL.to_vec();
        meters.update(stats(all.clone(), SystemMetersStyle::Bars));
        assert!(meters
            .render(SystemMetersPosition::Top, &Styling::default(), usize::MAX)
            .is_none());
        // network: (3M + 1M) of an 8M peak
        assert_eq!(rendered(&meters), " c █ m ▂ d ▄ n ▄ AI ▆ AI7 - ");

        let mut ascii = stats(all.clone(), SystemMetersStyle::Text);
        ascii.labels = SystemMetersLabels::Ascii;
        meters.update(ascii);
        assert_eq!(
            rendered(&meters),
            " CPU  95% RAM  25% DSK  40% NET 4.0M AI  65% AI7   -% "
        );

        let mut emoji = stats(all.clone(), SystemMetersStyle::Braille);
        emoji.labels = SystemMetersLabels::Emoji;
        emoji.cpu_percent = 10.0;
        meters.update(emoji);
        // the sample before on the left, this one on the right
        assert_eq!(rendered(&meters), " ▣ ⣇ ▤ ⣀ ▮ ⣤ ⇅ ⣤ AI ⣶ AI7 - ");

        let mut bare = stats(all, SystemMetersStyle::Bars);
        bare.labels = SystemMetersLabels::None;
        meters.update(bare);
        assert_eq!(rendered(&meters), " █▂▄▄▆- ");

        meters.update(stats(vec![], SystemMetersStyle::Bars));
        assert!(meters
            .render(
                SystemMetersPosition::Bottom,
                &Styling::default(),
                usize::MAX
            )
            .is_none());
    }

    #[test]
    fn text_keeps_its_width_as_values_change() {
        let mut meters = SystemMeters::default();
        let mut widths = vec![];
        for (cpu, network) in [(0.0, 0), (5.0, 900), (100.0, 1_500_000), (42.0, 30_000)] {
            let mut sample = stats(SystemMeter::ALL.to_vec(), SystemMetersStyle::Text);
            sample.cpu_percent = cpu;
            sample.network_received_bytes_per_second = network;
            sample.network_transmitted_bytes_per_second = 0;
            meters.update(sample);
            widths.push(rendered(&meters).chars().count());
        }
        assert!(widths.iter().all(|w| *w == widths[0]), "{:?}", widths);
    }

    #[test]
    fn disk_throughput_is_relative_to_a_recent_peak_without_the_busy_time() {
        let mut meters = SystemMeters::default();
        let mut sample = stats(vec![SystemMeter::Disk], SystemMetersStyle::Text);
        sample.disk_busy_percent = None;
        meters.update(sample.clone());
        assert_eq!(rendered(&meters), " d 2.0M ");
        sample.style = SystemMetersStyle::Bars;
        meters.update(sample);
        assert_eq!(rendered(&meters), " d █ ");
    }

    #[test]
    fn git_changes_take_the_width_they_need_and_hide_outside_of_a_repository() {
        let mut meters = SystemMeters::default();
        let mut sample = stats(
            vec![SystemMeter::Cpu, SystemMeter::Git],
            SystemMetersStyle::Text,
        );
        meters.update(sample.clone());
        assert_eq!(rendered(&meters), " c  95% ");
        for (changes, text) in [
            ((0, 0), " c  95% g "),
            ((12, 3), " c  95% g +12 -3 "),
            ((1_234, 5_678_901), " c  95% g +1K -5M "),
            ((999_999, 0), " c  95% g +999K "),
            ((0, 7), " c  95% g -7 "),
        ] {
            sample.git_changes = Some(changes);
            meters.update(sample.clone());
            assert_eq!(rendered(&meters), text);
        }
        let targets = meters.click_targets(usize::MAX);
        let ((git_start, _), _) = *targets
            .iter()
            .find(|(_, meter)| *meter == MeterMenu::Git)
            .unwrap();
        let ranges = MetersRanges::new(Some((0, 100)), targets);
        assert_eq!(
            ranges.menu_at(git_start),
            Some((MeterMenu::Git, git_start, 100))
        );
    }

    #[test]
    fn meters_are_hidden_one_at_a_time_from_the_configured_side_when_they_do_not_fit() {
        let mut meters = SystemMeters::default();
        let shown = vec![
            SystemMeter::Cpu,
            SystemMeter::Disk,
            SystemMeter::ClaudeSession,
        ];
        meters.update(stats(shown.clone(), SystemMetersStyle::Text));
        // " c  95% d  40% AI  65% " takes 23 columns
        let fitted = |meters: &SystemMeters, max_len| {
            meters
                .render(SystemMetersPosition::Bottom, &Styling::default(), max_len)
                .map(|(output, len)| {
                    assert!(len <= max_len);
                    strip_ansi(&output)
                })
        };
        assert_eq!(fitted(&meters, 23).unwrap(), " c  95% d  40% AI  65% ");
        assert_eq!(fitted(&meters, 22).unwrap(), " c  95% d  40% ");
        assert_eq!(fitted(&meters, 8).unwrap(), " c  95% ");
        assert_eq!(fitted(&meters, 7), None);
        // the click targets are those of the meters that are left
        assert_eq!(
            meters.click_targets(22),
            vec![((1, 7), MeterMenu::Cpu), ((8, 14), MeterMenu::Disk)]
        );
        assert_eq!(meters.click_targets(7), vec![]);

        let mut from_left = stats(shown, SystemMetersStyle::Text);
        from_left.hide_from = SystemMetersHideFrom::Left;
        meters.update(from_left);
        assert_eq!(fitted(&meters, 22).unwrap(), " d  40% AI  65% ");
        assert_eq!(fitted(&meters, 15).unwrap(), " AI  65% ");
        assert_eq!(meters.click_targets(15), vec![((1, 8), MeterMenu::AiUsage)]);
    }

    #[test]
    fn rates_show_as_many_digits_as_fit_in_four_columns() {
        for (bytes, text) in [
            (0, "  0B"),
            (7, "  7B"),
            (999, "999B"),
            (1000, "1.0K"),
            (1536, "1.5K"),
            (10 * 1024 - 1, "10K"),
            (30_000, " 29K"),
            (523 * 1024, "523K"),
            (1000 * 1024, "1.0M"),
            (MIB * 98 / 10, "9.8M"),
            (MIB * 250, "250M"),
            (MIB * 1024 * 3, "3.0G"),
        ] {
            assert_eq!(
                system_meter_rate(bytes),
                format!("{:>4}", text),
                "{}",
                bytes
            );
        }
    }

    #[test]
    fn each_meter_can_be_told_apart() {
        let mut meters = SystemMeters::default();
        let shown = vec![
            SystemMeter::Cpu,
            SystemMeter::Disk,
            SystemMeter::ClaudeSession,
            SystemMeter::ClaudeWeekly,
            SystemMeter::Net,
        ];
        meters.update(stats(shown, SystemMetersStyle::Text));
        let output: Vec<char> = rendered(&meters).chars().collect();
        let targets = meters.click_targets(usize::MAX);
        let texts: Vec<(String, MeterMenu)> = targets
            .iter()
            .map(|((start, end), meter)| (output[*start..*end].iter().collect(), *meter))
            .collect();
        assert_eq!(
            texts,
            [
                ("c  95%".to_owned(), MeterMenu::Cpu),
                ("d  40%".to_owned(), MeterMenu::Disk),
                ("AI  65%".to_owned(), MeterMenu::AiUsage),
                ("AI7   -%".to_owned(), MeterMenu::AiUsage),
                (texts[4].0.clone(), MeterMenu::Net),
            ]
        );
        let ranges = MetersRanges::new(Some((100, 100 + output.len())), targets);
        assert_eq!(ranges.targets[1].0, (108, 114));
        // the AI usage meters share a menu, opened where the first starts
        let meters_end = 100 + output.len();
        let (ai_start, _) = ranges.targets[2].0;
        let (_, ai_end) = ranges.targets[3].0;
        assert_eq!(
            ranges.menu_at(ai_end - 1),
            Some((MeterMenu::AiUsage, ai_start, meters_end))
        );
        assert_eq!(
            ranges.menu_at(108),
            Some((MeterMenu::Disk, 108, meters_end))
        );
        // (between the meters)
        assert_eq!(ranges.menu_at(107), None);
        assert_eq!(
            MetersRanges::new(None, vec![((1, 2), MeterMenu::Disk)]),
            MetersRanges::default()
        );
    }
}

#[cfg(test)]
mod meters_range_tests {
    use super::meters_range;

    #[test]
    fn meters_take_the_last_columns_of_the_line() {
        let meters = ("CPU 5%".to_owned(), 6);
        let parts = vec![("tab 1", 5), ("    CPU 5%", 10)];
        assert_eq!(
            meters_range(parts.into_iter(), Some(&meters)),
            Some((9, 15))
        );
        // the meters did not fit, so they are not on the line
        let parts = vec![("tab 1", 5), ("swap", 4)];
        assert_eq!(meters_range(parts.into_iter(), Some(&meters)), None);
        assert_eq!(meters_range(vec![("tab 1", 5)].into_iter(), None), None);
    }
}
