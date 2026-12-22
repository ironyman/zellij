//! The CPU and Memory pages: a task manager modeled on htop. The load of each CPU (or the memory
//! and swap in use), its history as a graph, and the processes - sorted, filtered or as a tree -
//! which can be ended. The server samples all of it about once a second while a page is open
//! (see `watch_system_detail`), and keeps the history from before (as long as the meters were
//! shown).

use std::collections::{BTreeMap, BTreeSet};

use zellij_tile::prelude::*;

const WARN_PERCENT: f32 = 70.0;
const CRITICAL_PERCENT: f32 = 90.0;
// the process list keeps at least this many rows, the rest of the page shrinks before it does
const MIN_LIST_ROWS: usize = 5;
const MAX_GRAPH_ROWS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Cpu,
    Memory,
}

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Tab::Cpu => "CPU",
            Tab::Memory => "Memory",
        }
    }
    fn default_sort(self) -> Sort {
        match self {
            Tab::Cpu => Sort::Cpu,
            Tab::Memory => Sort::Memory,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Cpu,
    Memory,
    Pid,
    Name,
    Elapsed,
    Disk,
}

impl Sort {
    const ALL: [Sort; 6] = [
        Sort::Cpu,
        Sort::Memory,
        Sort::Pid,
        Sort::Name,
        Sort::Elapsed,
        Sort::Disk,
    ];
    fn label(self) -> &'static str {
        match self {
            Sort::Cpu => "CPU%",
            Sort::Memory => "MEM%",
            Sort::Pid => "PID",
            Sort::Name => "name",
            Sort::Elapsed => "elapsed",
            Sort::Disk => "disk",
        }
    }
    fn next(self) -> Sort {
        let index = Sort::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Sort::ALL[(index + 1) % Sort::ALL.len()]
    }
    /// Whether the biggest comes first unless reversed (names and PIDs go up).
    fn descending(self) -> bool {
        !matches!(self, Sort::Pid | Sort::Name)
    }
}

/// What a page asks for, from a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    Render,
    Close,
    // the page switched to the other tab (its title changes)
    Retitled,
    Kill { pid: u32, force: bool },
}

/// The state of a CPU or Memory page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    pub tab: Tab,
    sort: Sort,
    reverse: bool,
    tree: bool,
    filter: String,
    typing_filter: bool,
    // the process selected: it stays selected as the list changes order
    selected_pid: Option<u32>,
    // the row it was on when last drawn (a click or key that moves the selection changes the
    // list's selected row; then the process is the one on the new row)
    last_selected: usize,
    // how many processes were listed when last drawn
    last_len: usize,
    // the process whose whole command line is shown under it
    expanded: Option<u32>,
    // asking whether to end this process (its pid, name, and whether to kill it outright)
    confirm_kill: Option<(u32, String, bool)>,
    // the rows the list had when last drawn, to move by pages
    list_rows: usize,
}

impl Monitor {
    pub fn new(tab: Tab) -> Self {
        Monitor {
            tab,
            sort: tab.default_sort(),
            reverse: false,
            tree: false,
            filter: String::new(),
            typing_filter: false,
            selected_pid: None,
            last_selected: 0,
            last_len: 0,
            expanded: None,
            confirm_kill: None,
            list_rows: 10,
        }
    }
    fn switch_tab(&mut self, tab: Tab) -> Outcome {
        if self.tab == tab {
            return Outcome::Nothing;
        }
        self.tab = tab;
        self.sort = tab.default_sort();
        self.reverse = false;
        Outcome::Retitled
    }

    /// Handles a key; `selected` is the row of the list selected.
    pub fn handle_key(
        &mut self,
        key: &KeyWithModifier,
        selected: &mut usize,
        detail: Option<&SystemDetail>,
    ) -> Outcome {
        let plain = key.has_no_modifiers();
        let shift = key.has_modifiers(&[KeyModifier::Shift]);
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        if let Some((pid, _, force)) = self.confirm_kill.clone() {
            self.confirm_kill = None;
            return match key.bare_key {
                BareKey::Char('y') | BareKey::Enter if plain => Outcome::Kill { pid, force },
                _ => Outcome::Render,
            };
        }
        if self.typing_filter {
            match key.bare_key {
                BareKey::Enter if plain => self.typing_filter = false,
                BareKey::Esc => {
                    self.typing_filter = false;
                    self.filter.clear();
                },
                BareKey::Backspace if plain => {
                    zellij_tile::graphemes::pop_cluster(&mut self.filter);
                },
                BareKey::Char('u') if ctrl => self.filter.clear(),
                BareKey::Char(c) if plain || shift => self.filter.push(c),
                BareKey::Up | BareKey::Down | BareKey::PageUp | BareKey::PageDown => {
                    self.typing_filter = false;
                    return self.handle_key(key, selected, detail);
                },
                _ => return Outcome::Nothing,
            }
            *selected = 0;
            self.selected_pid = None;
            return Outcome::Render;
        }
        let last = self.last_len.saturating_sub(1);
        let page = self.list_rows.max(1);
        match key.bare_key {
            BareKey::Esc if !self.filter.is_empty() => self.filter.clear(),
            BareKey::Esc => return Outcome::Close,
            BareKey::Char('q') | BareKey::F(10) if plain => return Outcome::Close,
            BareKey::Char('c') if ctrl => return Outcome::Close,
            BareKey::Tab if plain => {
                let other = match self.tab {
                    Tab::Cpu => Tab::Memory,
                    Tab::Memory => Tab::Cpu,
                };
                return self.switch_tab(other);
            },
            BareKey::Char('c') if plain => return self.switch_tab(Tab::Cpu),
            BareKey::Char('m') if plain => return self.switch_tab(Tab::Memory),
            BareKey::Up if plain => *selected = selected.saturating_sub(1),
            BareKey::Char('p') if ctrl => *selected = selected.saturating_sub(1),
            BareKey::Down if plain => *selected = (*selected + 1).min(last),
            BareKey::Char('n') if ctrl => *selected = (*selected + 1).min(last),
            BareKey::Char('j') if plain => *selected = (*selected + 1).min(last),
            BareKey::PageUp if plain => *selected = selected.saturating_sub(page),
            BareKey::PageDown if plain => *selected = (*selected + page).min(last),
            BareKey::Home if plain => *selected = 0,
            BareKey::Char('g') if plain => *selected = 0,
            BareKey::End if plain => *selected = last,
            BareKey::Char('G') if plain || shift => *selected = last,
            BareKey::Char('/') | BareKey::F(3) | BareKey::F(4) if plain => {
                self.typing_filter = true;
            },
            BareKey::Char('s') | BareKey::F(6) if plain => {
                self.sort = self.sort.next();
                self.reverse = false;
            },
            BareKey::Char('P') if plain || shift => self.sort = Sort::Cpu,
            BareKey::Char('M') if plain || shift => self.sort = Sort::Memory,
            BareKey::Char('T') if plain || shift => self.sort = Sort::Elapsed,
            BareKey::Char('N') if plain || shift => self.sort = Sort::Pid,
            BareKey::Char('r') | BareKey::Char('I') if plain || shift => {
                self.reverse = !self.reverse
            },
            BareKey::Char('t') | BareKey::F(5) if plain => self.tree = !self.tree,
            BareKey::Enter if plain => {
                self.expanded = match self.expanded {
                    Some(pid) if Some(pid) == self.selected_pid => None,
                    _ => self.selected_pid,
                };
            },
            BareKey::Char('k') | BareKey::F(9) if plain => self.ask_to_kill(detail, false),
            BareKey::Char('K') if plain || shift => self.ask_to_kill(detail, true),
            BareKey::F(9) if shift => self.ask_to_kill(detail, true),
            _ => return Outcome::Nothing,
        }
        Outcome::Render
    }
    fn ask_to_kill(&mut self, detail: Option<&SystemDetail>, force: bool) {
        let Some(pid) = self.selected_pid else {
            return;
        };
        let name = detail
            .and_then(|d| d.processes.iter().find(|p| p.pid == pid))
            .map(|p| p.name.clone())
            .unwrap_or_default();
        self.confirm_kill = Some((pid, name, force));
    }
    /// Whether a click on row `line` of the page is on its tabs (and switches to the other one).
    pub fn click(&mut self, line: isize, column: usize) -> Outcome {
        if line != 0 {
            return Outcome::Nothing;
        }
        // (the tabs are drawn first: " CPU  Memory ")
        if column < 5 {
            self.switch_tab(Tab::Cpu)
        } else if column < 13 {
            self.switch_tab(Tab::Memory)
        } else {
            Outcome::Nothing
        }
    }

    /// The processes listed, in order, each with the tree drawn before its name (in tree mode).
    fn rows<'a>(&self, detail: &'a SystemDetail) -> Vec<(&'a ProcessStat, String)> {
        let filter = self.filter.to_lowercase();
        let matches = |p: &ProcessStat| {
            filter.is_empty()
                || p.name.to_lowercase().contains(&filter)
                || p.command.to_lowercase().contains(&filter)
                || p.pid.to_string() == filter
        };
        let compare = |a: &&ProcessStat, b: &&ProcessStat| {
            let order = match self.sort {
                Sort::Cpu => a.cpu_percent.total_cmp(&b.cpu_percent),
                Sort::Memory => a.memory_bytes.cmp(&b.memory_bytes),
                Sort::Pid => a.pid.cmp(&b.pid),
                Sort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                Sort::Elapsed => a.run_time_seconds.cmp(&b.run_time_seconds),
                Sort::Disk => (a.disk_read_bytes_per_second + a.disk_write_bytes_per_second)
                    .cmp(&(b.disk_read_bytes_per_second + b.disk_write_bytes_per_second)),
            };
            let order = if self.sort.descending() {
                order.reverse()
            } else {
                order
            };
            let order = if self.reverse { order.reverse() } else { order };
            order.then(a.pid.cmp(&b.pid))
        };
        if !self.tree || !filter.is_empty() {
            let mut rows: Vec<&ProcessStat> =
                detail.processes.iter().filter(|p| matches(p)).collect();
            rows.sort_by(compare);
            return rows.into_iter().map(|p| (p, String::new())).collect();
        }
        // the tree: each process under its parent, siblings in the sort order
        let by_pid: BTreeMap<u32, &ProcessStat> =
            detail.processes.iter().map(|p| (p.pid, p)).collect();
        let mut children: BTreeMap<u32, Vec<&ProcessStat>> = BTreeMap::new();
        let mut roots: Vec<&ProcessStat> = vec![];
        for process in &detail.processes {
            match process
                .parent_pid
                .filter(|parent| *parent != process.pid && by_pid.contains_key(parent))
            {
                Some(parent) => children.entry(parent).or_default().push(process),
                None => roots.push(process),
            }
        }
        for siblings in children.values_mut() {
            siblings.sort_by(compare);
        }
        roots.sort_by(compare);
        let mut rows = vec![];
        let mut visited = BTreeSet::new();
        fn walk<'a>(
            process: &'a ProcessStat,
            prefix: &str,
            branch: &str,
            children: &BTreeMap<u32, Vec<&'a ProcessStat>>,
            visited: &mut BTreeSet<u32>,
            rows: &mut Vec<(&'a ProcessStat, String)>,
        ) {
            // (a parent's pid can be taken again by a later process: no cycles)
            if !visited.insert(process.pid) {
                return;
            }
            rows.push((process, format!("{}{}", prefix, branch)));
            let Some(kids) = children.get(&process.pid) else {
                return;
            };
            let child_prefix = match branch {
                "" => String::new(),
                "└─ " => format!("{}   ", prefix),
                _ => format!("{}│  ", prefix),
            };
            for (index, kid) in kids.iter().enumerate() {
                let branch = if index + 1 == kids.len() {
                    "└─ "
                } else {
                    "├─ "
                };
                walk(kid, &child_prefix, branch, children, visited, rows);
            }
        }
        for root in &roots {
            walk(root, "", "", &children, &mut visited, &mut rows);
        }
        // (processes only reachable through a cycle)
        for process in &detail.processes {
            if !visited.contains(&process.pid) {
                walk(process, "", "", &children, &mut visited, &mut rows);
            }
        }
        rows
    }

    /// Draws the page; `selected` and `scroll` are the list's, `hits` gets the row each listed
    /// process is drawn on (to click it).
    pub fn render(
        &mut self,
        detail: Option<&SystemDetail>,
        selected: &mut usize,
        scroll: &mut usize,
        hits: &mut Vec<(usize, usize)>,
        rows: usize,
        cols: usize,
    ) {
        self.render_title(detail, cols);
        let Some(detail) = detail else {
            let text = Text::from(" Reading the system's load…").dim_all();
            print_text_with_coordinates(text, 0, 2, Some(cols), None);
            self.render_footer(rows, cols);
            return;
        };
        // the rows left for the meters and graph, once the title, list and footer have theirs
        let top_budget = rows.saturating_sub(2 + 1 + MIN_LIST_ROWS);
        let mut y = 1;
        match self.tab {
            Tab::Cpu => {
                y += render_core_bars(detail, y, top_budget.saturating_sub(3).max(1), cols);
            },
            Tab::Memory => {
                y += render_memory_bars(detail, y, cols);
            },
        }
        let used = y - 1;
        let graph_rows = top_budget.saturating_sub(used + 1).min(MAX_GRAPH_ROWS);
        if graph_rows >= 2 {
            let history = match self.tab {
                Tab::Cpu => &detail.cpu_history,
                Tab::Memory => &detail.memory_history,
            };
            render_graph(self.tab.title(), history, y, graph_rows, cols);
            y += graph_rows + 1;
        }
        self.render_list(
            detail,
            selected,
            scroll,
            hits,
            y,
            rows.saturating_sub(y + 1),
            cols,
        );
        self.render_footer(rows, cols);
    }

    fn render_title(&self, detail: Option<&SystemDetail>, cols: usize) {
        let mut line = String::from(" CPU  Memory ");
        let (tab_start, tab_end) = match self.tab {
            Tab::Cpu => (0, 5),
            Tab::Memory => (5, 13),
        };
        if let Some(detail) = detail {
            line.push_str(&format!(
                "  Tasks: {}  Uptime: {}",
                detail.processes.len(),
                format_uptime(detail.uptime_seconds)
            ));
            if let Some((one, five, fifteen)) = detail.load_average {
                line.push_str(&format!("  Load: {:.2} {:.2} {:.2}", one, five, fifteen));
            }
            if !detail.cpu_brand.is_empty() && self.tab == Tab::Cpu {
                line.push_str(&format!("  {}", detail.cpu_brand));
                if detail.cpu_frequency_mhz > 0 {
                    line.push_str(&format!(
                        " @ {:.2} GHz",
                        detail.cpu_frequency_mhz as f64 / 1000.0
                    ));
                }
            }
        }
        let line = truncate(&line, cols);
        let len = line.chars().count();
        let text = Text::from(line)
            .color_range(2, tab_start..tab_end.min(len))
            .dim_range(13.min(len)..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_list(
        &mut self,
        detail: &SystemDetail,
        selected: &mut usize,
        scroll: &mut usize,
        hits: &mut Vec<(usize, usize)>,
        y: usize,
        height: usize,
        cols: usize,
    ) {
        let listed = self.rows(detail);
        self.last_len = listed.len();
        // the process selected stays selected, unless the selection was moved
        if *selected != self.last_selected {
            self.selected_pid = listed.get(*selected).map(|(p, _)| p.pid);
        } else if let Some(index) = self
            .selected_pid
            .and_then(|pid| listed.iter().position(|(p, _)| p.pid == pid))
        {
            *selected = index;
        } else {
            *selected = (*selected).min(listed.len().saturating_sub(1));
            self.selected_pid = listed.get(*selected).map(|(p, _)| p.pid);
        }
        self.last_selected = *selected;
        let columns = Columns::fitting(cols);
        let header = columns.header(self.sort, cols);
        let sort_label = columns.sort_range(self.sort, &header);
        let mut text = Text::from(header.clone()).color_range(2, ..);
        if let Some(range) = sort_label {
            text = text.color_range(3, range);
        }
        print_text_with_coordinates(text.opaque(), 0, y, Some(cols), None);
        let height = height.saturating_sub(1);
        self.list_rows = height;
        // the whole command line under the expanded process takes rows of its own
        let expanded_rows = |pid: u32, command: &str| -> Vec<String> {
            if self.expanded != Some(pid) || command.is_empty() {
                return vec![];
            }
            let width = cols.saturating_sub(4).max(10);
            let chars: Vec<char> = command.chars().collect();
            chars
                .chunks(width)
                .take(6)
                .map(|chunk| format!("    {}", chunk.iter().collect::<String>()))
                .collect()
        };
        let heights: Vec<usize> = listed
            .iter()
            .map(|(p, _)| 1 + expanded_rows(p.pid, &p.command).len())
            .collect();
        clamp_scroll_rows(selected, scroll, &heights, height);
        let mut row = y + 1;
        for (index, (process, tree)) in listed.iter().enumerate().skip(*scroll) {
            if row >= y + 1 + height {
                break;
            }
            let line = columns.row(process, tree, detail.memory_total_bytes, cols);
            let mut text = Text::from(line.text);
            for (start, end, percent) in line.loads {
                text = color_load(text, start..end, percent);
            }
            if let Some((start, end)) = line.args {
                text = text.dim_range(start..end);
            }
            if index == *selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, row, Some(cols), None);
            hits.push((row, index));
            row += 1;
            for more in expanded_rows(process.pid, &process.command) {
                if row >= y + 1 + height {
                    break;
                }
                print_text_with_coordinates(
                    Text::from(truncate(&more, cols)).dim_all(),
                    0,
                    row,
                    Some(cols),
                    None,
                );
                row += 1;
            }
        }
        if listed.is_empty() {
            let text = Text::from(" No process matches").dim_all();
            print_text_with_coordinates(text, 0, y + 1, Some(cols), None);
        }
    }

    fn render_footer(&self, rows: usize, cols: usize) {
        let y = rows.saturating_sub(1);
        if let Some((pid, name, force)) = &self.confirm_kill {
            let line = format!(
                "{} {} ({})?  <y> yes  <any key> no",
                if *force { "Kill" } else { "End" },
                pid,
                name
            );
            let text = Text::from(truncate(&line, cols))
                .error_color_range(0..4)
                .color_substring(3, "<y>")
                .color_substring(3, "<any key>");
            print_text_with_coordinates(text, 0, y, Some(cols), None);
            return;
        }
        if self.typing_filter {
            let line = format!("Filter: {}▏  <Enter> keep  <Esc> clear", self.filter);
            let text = Text::from(truncate(&line, cols))
                .color_range(2, 0..7)
                .color_substring(3, "<Enter>")
                .color_substring(3, "<Esc>");
            print_text_with_coordinates(text, 0, y, Some(cols), None);
            return;
        }
        let mut line = String::new();
        if !self.filter.is_empty() {
            line.push_str(&format!("[{}]  ", self.filter));
        }
        line.push_str(&format!(
            "<Tab> {}  <s> sort: {}{}  <t> tree{}  </> filter  <k> end  <K> kill  <Enter> command  <Esc> close",
            match self.tab {
                Tab::Cpu => "memory",
                Tab::Memory => "CPU",
            },
            self.sort.label(),
            if self.reverse { " ↑" } else { "" },
            if self.tree { " (on)" } else { "" },
        ));
        let mut text = Text::from(truncate(&line, cols));
        for key in [
            "<Tab>", "<s>", "<t>", "</>", "<k>", "<K>", "<Enter>", "<Esc>",
        ] {
            text = text.color_substring(3, key);
        }
        print_text_with_coordinates(text, 0, y, Some(cols), None);
    }
}

/// Keeps the selected row in view, rows having these heights.
fn clamp_scroll_rows(selected: &mut usize, scroll: &mut usize, heights: &[usize], height: usize) {
    let rows = |range: &[usize]| range.iter().sum::<usize>();
    *selected = (*selected).min(heights.len().saturating_sub(1));
    *scroll = (*scroll).min(*selected);
    while *scroll < *selected && rows(&heights[*scroll..=*selected]) > height {
        *scroll += 1;
    }
    while *scroll > 0 && rows(&heights[*scroll - 1..]) <= height {
        *scroll -= 1;
    }
}

/// The columns of the process list that fit in a width.
struct Columns {
    virt: bool,
    disk: bool,
    elapsed: bool,
    status: bool,
}

struct Row {
    text: String,
    // the char ranges of the loads, to color them
    loads: Vec<(usize, usize, f32)>,
    // the arguments after the program, dimmed
    args: Option<(usize, usize)>,
}

impl Columns {
    fn fitting(cols: usize) -> Self {
        Columns {
            virt: cols >= 110,
            disk: cols >= 90,
            elapsed: cols >= 75,
            status: cols >= 130,
        }
    }
    fn header(&self, _sort: Sort, cols: usize) -> String {
        let mut line = format!("{:>7} {:>6} {:>6} {:>7}", "PID", "CPU%", "MEM%", "RES");
        if self.virt {
            line.push_str(&format!(" {:>7}", "VIRT"));
        }
        if self.disk {
            line.push_str(&format!(" {:>8}", "DISK/s"));
        }
        if self.elapsed {
            line.push_str(&format!(" {:>9}", "ELAPSED"));
        }
        if self.status {
            line.push_str(&format!(" {:<8}", "STATE"));
        }
        line.push_str("  Command");
        pad(&line, cols)
    }
    /// Where the column the list is sorted by is in the header.
    fn sort_range(&self, sort: Sort, header: &str) -> Option<std::ops::Range<usize>> {
        let label = match sort {
            Sort::Cpu => "CPU%",
            Sort::Memory => "MEM%",
            Sort::Pid => "PID",
            Sort::Name => "Command",
            Sort::Elapsed if self.elapsed => "ELAPSED",
            Sort::Disk if self.disk => "DISK/s",
            Sort::Elapsed | Sort::Disk => return None,
        };
        let start = header.find(label)?;
        let start = header[..start].chars().count();
        Some(start..start + label.chars().count())
    }
    fn row(&self, p: &ProcessStat, tree: &str, total_memory: u64, cols: usize) -> Row {
        let memory_percent = if total_memory == 0 {
            0.0
        } else {
            (p.memory_bytes as f64 / total_memory as f64 * 100.0) as f32
        };
        let mut line = format!("{:>7} ", p.pid);
        let mut loads = vec![];
        let cpu = format!("{:>6.1}", p.cpu_percent);
        loads.push((
            line.chars().count(),
            line.chars().count() + 6,
            p.cpu_percent,
        ));
        line.push_str(&cpu);
        line.push(' ');
        let start = line.chars().count();
        line.push_str(&format!("{:>6.1}", memory_percent));
        loads.push((start, start + 6, memory_percent));
        line.push_str(&format!(" {:>7}", format_bytes(p.memory_bytes)));
        if self.virt {
            line.push_str(&format!(" {:>7}", format_bytes(p.virtual_memory_bytes)));
        }
        if self.disk {
            let disk = p.disk_read_bytes_per_second + p.disk_write_bytes_per_second;
            let shown = if disk == 0 {
                "0".to_owned()
            } else {
                format_bytes(disk)
            };
            line.push_str(&format!(" {:>8}", shown));
        }
        if self.elapsed {
            line.push_str(&format!(" {:>9}", format_elapsed(p.run_time_seconds)));
        }
        if self.status {
            line.push_str(&format!(" {:<8}", truncate(&p.status, 8)));
        }
        line.push_str("  ");
        line.push_str(tree);
        line.push_str(&p.name);
        let args = arguments(&p.command, &p.name);
        let mut args_range = None;
        if !args.is_empty() {
            line.push(' ');
            let start = line.chars().count();
            line.push_str(args);
            args_range = Some((start, line.chars().count()));
        }
        let text = pad(&truncate(&line, cols), cols);
        let len = text.chars().count();
        let args = args_range
            .map(|(start, end)| (start.min(len), end.min(len)))
            .filter(|(start, end)| start < end);
        Row { text, loads, args }
    }
}

/// The arguments of a command line: what comes after the program (which may be quoted, or a path
/// with spaces that ends with the process' name, eg. `C:\Program Files\Mozilla Firefox\firefox.exe`).
fn arguments<'a>(command: &'a str, name: &str) -> &'a str {
    let command = command.trim_start();
    let lower = command.to_lowercase();
    let name = name.to_lowercase();
    if !command.starts_with('"') && !name.is_empty() && lower.len() == command.len() {
        if let Some(position) = lower.find(&name) {
            let end = position + name.len();
            let at_boundary = command[end..]
                .chars()
                .next()
                .map_or(true, |c| c == ' ' || c == '"');
            if at_boundary && command.is_char_boundary(end) {
                return command[end..].trim_start_matches('"').trim();
            }
        }
    }
    let rest = if let Some(quoted) = command.strip_prefix('"') {
        match quoted.find('"') {
            Some(end) => &quoted[end + 1..],
            None => "",
        }
    } else {
        match command.find(' ') {
            Some(end) => &command[end..],
            None => "",
        }
    };
    rest.trim()
}

/// The load of each CPU, htop style, in as many columns as fit. Returns the rows drawn.
fn render_core_bars(detail: &SystemDetail, y: usize, max_rows: usize, cols: usize) -> usize {
    // the total first, on its own row
    let total = bar_line(
        "CPU",
        detail.cpu_percent,
        &format!("{:.1}%", detail.cpu_percent),
        cols,
    );
    print_bar(total, 0, y, cols);
    let cores = &detail.cpu_per_core;
    if cores.is_empty() || max_rows < 2 {
        return 1;
    }
    let label_width = (cores.len().saturating_sub(1)).to_string().len().max(2);
    // columns of at least 24 characters, as few rows as fit
    let max_columns = (cols / 24).max(1);
    let mut columns = 1;
    while columns < max_columns && (cores.len() + columns - 1) / columns > max_rows - 1 {
        columns += 1;
    }
    if cols >= 160 {
        columns = columns.max(4).min(max_columns);
    } else if cols >= 80 {
        columns = columns.max(2).min(max_columns);
    }
    let core_rows = ((cores.len() + columns - 1) / columns).min(max_rows - 1);
    let width = cols / columns;
    for (index, percent) in cores.iter().enumerate() {
        let column = index / core_rows;
        let row = index % core_rows;
        if column >= columns {
            break;
        }
        let label = format!("{:>label_width$}", index);
        let line = bar_line(
            &label,
            *percent,
            &format!("{:.0}%", percent),
            width.saturating_sub(1),
        );
        print_bar(line, column * width, y + 1 + row, width.saturating_sub(1));
    }
    1 + core_rows
}

/// The memory and swap in use, htop style. Returns the rows drawn.
fn render_memory_bars(detail: &SystemDetail, y: usize, cols: usize) -> usize {
    let percent = |used: u64, total: u64| {
        if total == 0 {
            0.0
        } else {
            (used as f64 / total as f64 * 100.0) as f32
        }
    };
    let memory = percent(detail.memory_used_bytes, detail.memory_total_bytes);
    let value = format!(
        "{}/{}",
        format_bytes(detail.memory_used_bytes),
        format_bytes(detail.memory_total_bytes)
    );
    print_bar(bar_line("Mem", memory, &value, cols), 0, y, cols);
    let swap = percent(detail.swap_used_bytes, detail.swap_total_bytes);
    let value = format!(
        "{}/{}",
        format_bytes(detail.swap_used_bytes),
        format_bytes(detail.swap_total_bytes)
    );
    print_bar(bar_line("Swp", swap, &value, cols), 0, y + 1, cols);
    let available = detail
        .memory_total_bytes
        .saturating_sub(detail.memory_used_bytes);
    let line = format!(
        " used {} ({:.0}%) · available {} · total {} · swap {}",
        format_bytes(detail.memory_used_bytes),
        memory,
        format_bytes(available),
        format_bytes(detail.memory_total_bytes),
        format_bytes(detail.swap_total_bytes),
    );
    print_text_with_coordinates(
        Text::from(truncate(&line, cols)).dim_all(),
        0,
        y + 2,
        Some(cols),
        None,
    );
    3
}

/// A bar: `label[|||||     value]`, filled to `percent` of its width.
struct BarLine {
    text: String,
    // the chars of the fill, and the load to color it by
    fill: (usize, usize),
    percent: f32,
    label_len: usize,
}

fn bar_line(label: &str, percent: f32, value: &str, width: usize) -> BarLine {
    let label_len = label.chars().count();
    let inner = width.saturating_sub(label_len + 2);
    let value_len = value.chars().count();
    let filled = ((percent.clamp(0.0, 100.0) / 100.0) * inner as f32).round() as usize;
    let mut cells: Vec<char> = (0..inner)
        .map(|i| if i < filled { '|' } else { ' ' })
        .collect();
    // the value over the end of the bar
    if value_len < inner {
        for (i, c) in value.chars().enumerate() {
            cells[inner - value_len + i] = c;
        }
    }
    // (the value is not colored)
    let fill_end = if value_len < inner {
        filled.min(inner - value_len)
    } else {
        filled
    };
    let text = format!("{}[{}]", label, cells.iter().collect::<String>());
    BarLine {
        text,
        fill: (label_len + 1, label_len + 1 + fill_end),
        percent,
        label_len,
    }
}

fn print_bar(bar: BarLine, x: usize, y: usize, width: usize) {
    let mut text = Text::from(truncate(&bar.text, width)).color_range(1, 0..bar.label_len);
    if bar.fill.0 < bar.fill.1 {
        text = color_load(text, bar.fill.0..bar.fill.1, bar.percent);
    }
    print_text_with_coordinates(text, x, y, Some(width), None);
}

fn color_load(text: Text, range: std::ops::Range<usize>, percent: f32) -> Text {
    if percent >= CRITICAL_PERCENT {
        text.error_color_range(range)
    } else if percent >= WARN_PERCENT {
        text.color_range(0, range)
    } else if percent >= 1.0 {
        text.success_color_range(range)
    } else {
        text
    }
}

/// The history of a load as a graph of braille dots (two samples a column, four levels a row),
/// newest on the right, with its title, how long it goes back, and its now, average and peak.
fn render_graph(title: &str, history: &[f32], y: usize, rows: usize, cols: usize) {
    const GUTTER: usize = 5;
    let width = cols.saturating_sub(GUTTER + 1).max(1);
    let shown = &history[history.len().saturating_sub(width * 2)..];
    let caption = if shown.is_empty() {
        format!(" {} history", title)
    } else {
        let now = shown.last().copied().unwrap_or(0.0);
        let average = shown.iter().sum::<f32>() / shown.len() as f32;
        let peak = shown.iter().copied().fold(0.0, f32::max);
        format!(
            " {} history · last {} · now {:.0}% · average {:.0}% · peak {:.0}%",
            title,
            format_elapsed(shown.len() as u64),
            now,
            average,
            peak
        )
    };
    print_text_with_coordinates(
        Text::from(truncate(&caption, cols)).color_range(2, 1..1 + title.chars().count() + 8),
        0,
        y,
        Some(cols),
        None,
    );
    let lines = braille_graph(shown, width, rows);
    for (row, line) in lines.into_iter().enumerate() {
        // the percent this row starts at, from the bottom
        let row_percent = (rows - row) as f32 / rows as f32 * 100.0;
        let label = if row == 0 {
            "100%"
        } else if row == rows / 2 && rows > 2 {
            " 50%"
        } else if row + 1 == rows {
            "  0%"
        } else {
            ""
        };
        let line = format!("{:>4}│{}", label, line);
        let len = line.chars().count();
        let text = color_load(
            Text::from(line).dim_range(0..GUTTER),
            GUTTER..len,
            row_percent.max(1.0),
        );
        print_text_with_coordinates(text, 0, y + 1 + row, Some(cols), None);
    }
}

/// The rows of a braille graph of `values` (in percent), right-aligned in `width` columns.
pub fn braille_graph(values: &[f32], width: usize, rows: usize) -> Vec<String> {
    const LEFT: [u32; 4] = [0x40, 0x04, 0x02, 0x01];
    const RIGHT: [u32; 4] = [0x80, 0x20, 0x10, 0x08];
    let levels = rows * 4;
    let level_of = |value: f32| -> usize {
        let level = (value.clamp(0.0, 100.0) / 100.0 * levels as f32).round() as usize;
        // anything at all shows a dot
        if value >= 0.5 {
            level.max(1)
        } else {
            level
        }
    };
    let values = &values[values.len().saturating_sub(width * 2)..];
    // (pairs from the right: the newest sample in the last column's right half)
    let mut columns: Vec<(Option<usize>, Option<usize>)> = vec![(None, None); width];
    let mut column = width;
    let mut index = values.len();
    while column > 0 && index > 0 {
        column -= 1;
        let right = values.get(index - 1).map(|v| level_of(*v));
        let left = if index >= 2 {
            values.get(index - 2).map(|v| level_of(*v))
        } else {
            None
        };
        columns[column] = (left, right);
        index = index.saturating_sub(2);
    }
    (0..rows)
        .map(|row| {
            // the levels below this row
            let below = (rows - 1 - row) * 4;
            columns
                .iter()
                .map(|(left, right)| {
                    let mut bits = 0;
                    for (level, dots) in [(left, &LEFT), (right, &RIGHT)] {
                        if let Some(level) = level {
                            let in_row = level.saturating_sub(below).min(4);
                            for dot in dots.iter().take(in_row) {
                                bits |= dot;
                            }
                        }
                    }
                    if bits == 0 {
                        ' '
                    } else {
                        char::from_u32(0x2800 + bits).unwrap_or(' ')
                    }
                })
                .collect()
        })
        .collect()
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{}B", bytes)
    } else if value < 10.0 {
        format!("{:.1}{}", value, UNITS[unit])
    } else {
        format!("{:.0}{}", value, UNITS[unit])
    }
}

fn format_elapsed(seconds: u64) -> String {
    let (days, rest) = (seconds / 86400, seconds % 86400);
    let (hours, minutes, secs) = (rest / 3600, rest % 3600 / 60, rest % 60);
    if days > 0 {
        format!("{}d{:02}h", days, hours)
    } else if hours > 0 {
        format!("{}:{:02}:{:02}", hours, minutes, secs)
    } else {
        format!("{}:{:02}", minutes, secs)
    }
}

fn format_uptime(seconds: u64) -> String {
    let days = seconds / 86400;
    let rest = seconds % 86400;
    let clock = format!(
        "{:02}:{:02}:{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    );
    match days {
        0 => clock,
        1 => format!("1 day, {}", clock),
        days => format!("{} days, {}", days, clock),
    }
}

fn truncate(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_owned();
    }
    let mut truncated: String = s.chars().take(width.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

fn pad(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        s.to_owned()
    } else {
        format!("{}{}", s, " ".repeat(width - len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent: Option<u32>, cpu: f32) -> ProcessStat {
        ProcessStat {
            pid,
            parent_pid: parent,
            name: format!("p{}", pid),
            cpu_percent: cpu,
            ..Default::default()
        }
    }

    #[test]
    fn the_graph_fills_from_the_bottom_with_the_newest_on_the_right() {
        let rows = braille_graph(&[100.0, 0.0], 2, 2);
        assert_eq!(rows.len(), 2);
        // the left half of the last column is full, its right half empty, the first column has
        // no samples
        assert_eq!(rows[0], " \u{2847}");
        assert_eq!(rows[1], " \u{2847}");
        let rows = braille_graph(&[50.0], 1, 2);
        assert_eq!(rows[0], " ");
        assert_eq!(rows[1], "\u{28B8}");
    }

    #[test]
    fn a_tiny_load_still_shows_a_dot() {
        let rows = braille_graph(&[1.0], 1, 4);
        assert_eq!(rows[3], "\u{2880}");
    }

    #[test]
    fn the_tree_puts_children_under_their_parent_and_survives_cycles() {
        let detail = SystemDetail {
            processes: vec![
                process(1, None, 0.0),
                process(2, Some(1), 5.0),
                process(3, Some(1), 10.0),
                process(4, Some(3), 0.0),
                // a cycle (pids reused on Windows)
                process(5, Some(6), 0.0),
                process(6, Some(5), 0.0),
            ],
            ..Default::default()
        };
        let mut monitor = Monitor::new(Tab::Cpu);
        monitor.tree = true;
        let rows: Vec<(u32, String)> = monitor
            .rows(&detail)
            .into_iter()
            .map(|(p, tree)| (p.pid, tree))
            .collect();
        assert_eq!(
            rows,
            vec![
                (1, "".to_owned()),
                (3, "├─ ".to_owned()),
                (4, "│  └─ ".to_owned()),
                (2, "└─ ".to_owned()),
                (5, "".to_owned()),
                (6, "└─ ".to_owned()),
            ]
        );
    }

    #[test]
    fn the_selected_process_stays_selected_as_the_order_changes() {
        let mut detail = SystemDetail {
            processes: vec![process(1, None, 50.0), process(2, None, 10.0)],
            memory_total_bytes: 1,
            ..Default::default()
        };
        let mut monitor = Monitor::new(Tab::Cpu);
        let (mut selected, mut scroll, mut hits) = (1, 0, vec![]);
        monitor.render_list(&detail, &mut selected, &mut scroll, &mut hits, 0, 10, 80);
        assert_eq!(monitor.selected_pid, Some(2));
        detail.processes[1].cpu_percent = 90.0;
        monitor.render_list(&detail, &mut selected, &mut scroll, &mut hits, 0, 10, 80);
        assert_eq!((selected, monitor.selected_pid), (0, Some(2)));
    }

    #[test]
    fn arguments_come_after_the_program() {
        assert_eq!(
            arguments("\"C:\\Program Files\\x.exe\" --a b", "x.exe"),
            "--a b"
        );
        assert_eq!(arguments("/usr/bin/vim file", "vim"), "file");
        assert_eq!(arguments("vim", "vim"), "");
        assert_eq!(
            arguments(
                "C:\\Program Files\\Mozilla Firefox\\firefox.exe -contentproc 1",
                "firefox.exe"
            ),
            "-contentproc 1"
        );
        // (a name that is not in the command line)
        assert_eq!(arguments("/usr/lib/x/real-bin --flag", "x"), "--flag");
    }

    #[test]
    fn bytes_are_short() {
        assert_eq!(format_bytes(512), "512B");
        assert_eq!(format_bytes(1536), "1.5K");
        assert_eq!(format_bytes(32 * 1024 * 1024 * 1024), "32G");
    }
}
