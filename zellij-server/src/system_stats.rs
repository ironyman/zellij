//! Samples the system's resource usage for the `system_meters` shown in the bars.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use std::collections::{BTreeSet, HashMap, VecDeque};
use sysinfo::{
    DiskRefreshKind, Disks, Networks, Pid, ProcessRefreshKind, ProcessesToUpdate, Signal, System,
    UpdateKind,
};
use zellij_utils::ai_agents::AiAgent;
use zellij_utils::claude_usage::{self, ClaudeUsage};
use zellij_utils::consts::ZELLIJ_CACHE_DIR;
use zellij_utils::data::{
    AgentPanesPath, Event, ProcessStat, SystemDetail, SystemMeter, SystemMetersHideFrom,
    SystemMetersLabels, SystemMetersPosition, SystemMetersStyle, SystemStats,
};
use zellij_utils::git_projects;
use zellij_utils::input::options::Options;

use crate::plugins::PluginInstruction;
use crate::thread_bus::ThreadSenders;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
// rates measured over less than this are too noisy to be taken as the network's peak
const MINIMUM_PEAK_INTERVAL: Duration = Duration::from_millis(500);
// the peak is saved again when it grows by more than this
const PEAK_SAVE_GROWTH: f64 = 1.05;
// how often the Claude usage saved by the palette or other sessions is looked for
const CLAUDE_USAGE_FILE_READ_INTERVAL: Duration = Duration::from_secs(10);
// how often the lines changed in the repository of the focused pane are counted again (right
// away when the pane goes to another folder, another pane is focused or Claude finished in it)
const GIT_CHANGES_CHECK_INTERVAL: Duration = Duration::from_secs(10);

/// The working directory of the terminal pane focused last (by any client), which the git meter
/// is about. Set from the pty thread.
static FOCUSED_CWD: Mutex<Option<PathBuf>> = Mutex::new(None);
// the id of that pane (`u32::MAX` before one is focused)
static FOCUSED_TERMINAL: AtomicU32 = AtomicU32::new(u32::MAX);
// set when the lines changed should be counted again on the next sample
static GIT_CHANGES_STALE: AtomicBool = AtomicBool::new(false);

// how many samples of the CPU and memory load are kept (about one a second), for the history a
// task manager shows (see `SystemDetail`)
const HISTORY_LENGTH: usize = 600;
// how often the CPU frequency is read again while the detail is watched, in samples
const CPU_FREQUENCY_EVERY: u64 = 5;

/// The plugins watching `SystemDetail` (see `watch_detail`): it is sampled while there is one.
static DETAIL_WATCHERS: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
/// Wakes the sampling thread (eg. so that a plugin that starts watching gets the detail right
/// away, also while no meter is shown and the thread waits for the settings to change).
static WAKE_SAMPLER: Mutex<Option<mpsc::Sender<LoopMessage>>> = Mutex::new(None);

/// The plugin `plugin_id` starts (or stops) watching `SystemDetail` (see
/// `PluginCommand::WatchSystemDetail`). A plugin that is unloaded stops watching.
pub fn watch_detail(plugin_id: u32, watch: bool) {
    let changed = {
        let mut watchers = DETAIL_WATCHERS.lock().unwrap();
        if watch {
            watchers.insert(plugin_id)
        } else {
            watchers.remove(&plugin_id)
        }
    };
    if changed && watch {
        if let Some(sender) = WAKE_SAMPLER.lock().unwrap().as_ref() {
            let _ = sender.send(LoopMessage::Wake);
        }
    }
}

fn detail_is_watched() -> bool {
    !DETAIL_WATCHERS.lock().unwrap().is_empty()
}

/// Ends the process `pid` (see `PluginCommand::KillProcess`): on Unix asks it to (SIGTERM) unless
/// `force`d, which kills it (SIGKILL), as Windows always does.
pub fn kill_process(pid: u32, force: bool) {
    let mut system = System::new();
    let pid = Pid::from_u32(pid);
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    let Some(process) = system.process(pid) else {
        log::warn!("Cannot end process {}: it is not running", pid);
        return;
    };
    let ended = if force {
        process.kill()
    } else {
        // (no SIGTERM on Windows)
        process
            .kill_with(Signal::Term)
            .unwrap_or_else(|| process.kill())
    };
    if !ended {
        log::warn!("Failed to end process {}", pid);
    }
}

pub fn focused_cwd_changed(cwd: Option<PathBuf>) {
    *FOCUSED_CWD.lock().unwrap() = cwd;
}

/// Another terminal pane was focused: its changes are counted again even in the same folder.
pub fn focused_terminal_changed(terminal_id: u32, cwd: Option<PathBuf>) {
    FOCUSED_TERMINAL.store(terminal_id, Ordering::Relaxed);
    focused_cwd_changed(cwd);
    GIT_CHANGES_STALE.store(true, Ordering::Relaxed);
}

/// Claude finished a run in the terminal pane (see `Action::MarkPaneAttention`), which has likely
/// changed files if that pane is the focused one.
pub fn ai_finished_in_terminal(terminal_id: u32) {
    if FOCUSED_TERMINAL.load(Ordering::Relaxed) == terminal_id {
        GIT_CHANGES_STALE.store(true, Ordering::Relaxed);
    }
}

/// The meter related options, see `Options::system_meters`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct MeterSettings {
    pub meters: Vec<SystemMeter>,
    pub position: SystemMetersPosition,
    pub style: SystemMetersStyle,
    pub labels: SystemMetersLabels,
    pub hide_from: SystemMetersHideFrom,
    /// The AI agent whose usage the `ai` meters show (`AiAgent::name`)
    pub ai_usage_agent: String,
    pub agent_panes_group_by_path: bool,
    pub agent_panes_path: AgentPanesPath,
}

// used when the corresponding option is unset (or invalid)
const DEFAULT_SYSTEM_METERS: &str = "cpu ram disk net git ai";

impl MeterSettings {
    pub fn from_options(options: &Options) -> Self {
        MeterSettings {
            meters: options
                .system_meters
                .as_deref()
                .and_then(|meters| SystemMeter::parse_list(meters).ok())
                .unwrap_or_else(|| {
                    SystemMeter::parse_list(DEFAULT_SYSTEM_METERS).unwrap_or_default()
                }),
            position: options
                .system_meters_position
                .as_deref()
                .and_then(|position| position.parse().ok())
                .unwrap_or(SystemMetersPosition::Top),
            style: options
                .system_meters_style
                .as_deref()
                .and_then(|style| style.parse().ok())
                .unwrap_or(SystemMetersStyle::Text),
            labels: options
                .system_meters_labels
                .as_deref()
                .and_then(|labels| labels.parse().ok())
                .unwrap_or(SystemMetersLabels::Ascii),
            hide_from: options
                .system_meters_hide_from
                .as_deref()
                .and_then(|side| side.parse().ok())
                .unwrap_or_default(),
            ai_usage_agent: options
                .ai_usage_agent
                .as_deref()
                .and_then(AiAgent::from_name)
                .filter(|agent| agent.has_usage())
                .unwrap_or(AiAgent::Claude)
                .name()
                .to_owned(),
            agent_panes_group_by_path: options.agent_panes_group_by_path.unwrap_or(false),
            agent_panes_path: options
                .agent_panes_path
                .as_deref()
                .and_then(|path| path.parse().ok())
                .unwrap_or_default(),
        }
    }
}

/// What wakes the sampling thread: new settings, or a plugin that started watching the detail.
enum LoopMessage {
    Settings(MeterSettings),
    Wake,
}

/// Owns the sampling thread, which ends when this is dropped (along with the session).
pub struct SystemStatsSampler {
    settings_sender: mpsc::Sender<LoopMessage>,
    current_settings: MeterSettings,
}

impl SystemStatsSampler {
    pub fn start(senders: ThreadSenders, settings: MeterSettings) -> Self {
        let (settings_sender, settings_receiver) = mpsc::channel();
        *WAKE_SAMPLER.lock().unwrap() = Some(settings_sender.clone());
        let initial_settings = settings.clone();
        let spawned = thread::Builder::new()
            .name("system_stats".to_string())
            .spawn(move || sample_loop(senders, initial_settings, settings_receiver));
        if let Err(e) = spawned {
            log::error!("Failed to start the system stats thread: {}", e);
        }
        SystemStatsSampler {
            settings_sender,
            current_settings: settings,
        }
    }
    /// Applies changed settings right away (rather than on the next sample), so that toggling a
    /// meter is reflected immediately.
    pub fn update_settings(&mut self, settings: MeterSettings) {
        if settings != self.current_settings {
            self.current_settings = settings.clone();
            let _ = self.settings_sender.send(LoopMessage::Settings(settings));
        }
    }
}

fn sample_loop(
    senders: ThreadSenders,
    mut settings: MeterSettings,
    settings_receiver: mpsc::Receiver<LoopMessage>,
) {
    let mut sampler: Option<Sampler> = None;
    loop {
        let detail = detail_is_watched();
        let idle = settings.meters.is_empty() && !detail;
        let mut events = vec![];
        if idle {
            // also sent once when the meters are turned off, so that plugins clear them
            sampler = None;
            events.push(Event::SystemStats(SystemStats {
                meters: vec![],
                position: settings.position,
                style: settings.style,
                labels: settings.labels,
                hide_from: settings.hide_from,
                ai_usage_agent: settings.ai_usage_agent.clone(),
                agent_panes_group_by_path: settings.agent_panes_group_by_path,
                agent_panes_path: settings.agent_panes_path,
                ..Default::default()
            }));
        } else {
            let sampler = sampler.get_or_insert_with(Sampler::new);
            events.push(Event::SystemStats(sampler.sample(&settings)));
            if detail {
                events.push(Event::SystemDetail(sampler.sample_detail(&settings.meters)));
            }
        }
        let update =
            PluginInstruction::Update(events.into_iter().map(|e| (None, None, e)).collect());
        if senders.send_to_plugin(update).is_err() {
            return;
        }
        let message = if idle {
            // nothing to sample until the meters are turned on (or the detail is watched)
            settings_receiver
                .recv()
                .map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            settings_receiver.recv_timeout(SAMPLE_INTERVAL)
        };
        match message {
            Ok(message) => {
                // only the latest settings matter
                for message in std::iter::once(message).chain(settings_receiver.try_iter()) {
                    if let LoopMessage::Settings(new_settings) = message {
                        settings = new_settings;
                    }
                }
            },
            Err(RecvTimeoutError::Timeout) => {},
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

struct Sampler {
    system: System,
    networks: Networks,
    disks: Disks,
    // how busy the disk is, where that can be measured (otherwise the disk meter shows the read
    // and write rates)
    disk_time: Option<DiskTime>,
    network_peak: NetworkPeak,
    // (one per agent, made when its usage is first shown)
    usage_readers: HashMap<AiAgent, ClaudeUsageReader>,
    git_changes: GitChangesReader,
    last_sample: Instant,
    // the CPU and memory load of the last samples, oldest first (see `SystemDetail`)
    cpu_history: VecDeque<f32>,
    memory_history: VecDeque<f32>,
    // when the processes were last refreshed (their disk usage is since then), and how many
    // times the detail was sampled
    last_detail: Option<Instant>,
    detail_samples: u64,
}

impl Sampler {
    fn new() -> Self {
        let mut system = System::new();
        // CPU usage is computed between two refreshes
        system.refresh_cpu_usage();
        Sampler {
            system,
            networks: Networks::new_with_refreshed_list(),
            disks: Disks::new_with_refreshed_list_specifics(disk_refresh_kind()),
            disk_time: DiskTime::new(),
            network_peak: NetworkPeak::load(network_peak_path()),
            usage_readers: HashMap::new(),
            git_changes: GitChangesReader::default(),
            last_sample: Instant::now(),
            cpu_history: VecDeque::new(),
            memory_history: VecDeque::new(),
            last_detail: None,
            detail_samples: 0,
        }
    }
    fn sample_cpu(&mut self) -> f32 {
        self.system.refresh_cpu_usage();
        let percent = self.system.global_cpu_usage();
        push_history(&mut self.cpu_history, percent);
        percent
    }
    fn sample_memory(&mut self) {
        self.system.refresh_memory();
        let total = self.system.total_memory();
        let percent = if total == 0 {
            0.0
        } else {
            (self.system.used_memory() as f64 / total as f64 * 100.0) as f32
        };
        push_history(&mut self.memory_history, percent);
    }
    /// What a task manager shows (see `SystemDetail`). Right after `sample` with the same
    /// `meters`: the CPU and memory are only refreshed if it did not already.
    fn sample_detail(&mut self, meters: &[SystemMeter]) -> SystemDetail {
        if !meters.contains(&SystemMeter::Cpu) {
            self.sample_cpu();
        }
        if !meters.contains(&SystemMeter::Ram) {
            self.sample_memory();
        }
        if self.detail_samples % CPU_FREQUENCY_EVERY == 0 {
            self.system.refresh_cpu_frequency();
        }
        self.detail_samples += 1;
        let elapsed = self
            .last_detail
            .map_or(1.0, |last| last.elapsed().as_secs_f64().max(0.001));
        self.last_detail = Some(Instant::now());
        let remove_dead_processes = true;
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            remove_dead_processes,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_disk_usage()
                .with_cmd(UpdateKind::OnlyIfNotSet),
        );
        let per_second = |bytes: u64| (bytes as f64 / elapsed) as u64;
        let processes = self
            .system
            .processes()
            .values()
            // (threads are listed as processes of their own on Linux)
            .filter(|process| process.thread_kind().is_none())
            .map(|process| {
                let disk = process.disk_usage();
                ProcessStat {
                    pid: process.pid().as_u32(),
                    parent_pid: process.parent().map(|pid| pid.as_u32()),
                    name: process.name().to_string_lossy().into_owned(),
                    command: process
                        .cmd()
                        .iter()
                        .map(|part| part.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join(" "),
                    cpu_percent: process.cpu_usage(),
                    memory_bytes: process.memory(),
                    virtual_memory_bytes: process.virtual_memory(),
                    disk_read_bytes_per_second: per_second(disk.read_bytes),
                    disk_write_bytes_per_second: per_second(disk.written_bytes),
                    run_time_seconds: process.run_time(),
                    status: process.status().to_string(),
                }
            })
            .collect();
        let cpus = self.system.cpus();
        let load_average = if cfg!(windows) {
            None
        } else {
            let load = System::load_average();
            Some((load.one, load.five, load.fifteen))
        };
        SystemDetail {
            cpu_percent: self.system.global_cpu_usage(),
            cpu_per_core: cpus.iter().map(|cpu| cpu.cpu_usage()).collect(),
            cpu_brand: cpus
                .first()
                .map(|cpu| cpu.brand().trim().to_owned())
                .unwrap_or_default(),
            cpu_frequency_mhz: cpus.first().map_or(0, |cpu| cpu.frequency()),
            memory_used_bytes: self.system.used_memory(),
            memory_total_bytes: self.system.total_memory(),
            swap_used_bytes: self.system.used_swap(),
            swap_total_bytes: self.system.total_swap(),
            uptime_seconds: System::uptime(),
            load_average,
            processes,
            cpu_history: self.cpu_history.iter().copied().collect(),
            memory_history: self.memory_history.iter().copied().collect(),
        }
    }
    fn sample(&mut self, settings: &MeterSettings) -> SystemStats {
        let interval = self.last_sample.elapsed();
        let elapsed = interval.as_secs_f64().max(0.001);
        self.last_sample = Instant::now();
        let per_second = |bytes: u64| (bytes as f64 / elapsed) as u64;
        let mut stats = SystemStats {
            meters: settings.meters.clone(),
            position: settings.position,
            style: settings.style,
            labels: settings.labels,
            hide_from: settings.hide_from,
            ai_usage_agent: settings.ai_usage_agent.clone(),
            agent_panes_group_by_path: settings.agent_panes_group_by_path,
            agent_panes_path: settings.agent_panes_path,
            ..Default::default()
        };
        if settings.meters.iter().any(|meter| meter.is_claude_usage()) {
            let agent = AiAgent::from_name(&settings.ai_usage_agent).unwrap_or(AiAgent::Claude);
            let reader = self.usage_readers.entry(agent).or_insert_with(|| {
                ClaudeUsageReader::new(
                    agent,
                    claude_usage::cache_file_path_for(&ZELLIJ_CACHE_DIR, agent),
                )
            });
            if let Some(usage) = reader.current() {
                let now = unix_now();
                stats.claude_session_percent =
                    usage.session.map(|limit| limit.percent_at(now) as f32);
                stats.claude_weekly_percent =
                    usage.weekly.map(|limit| limit.percent_at(now) as f32);
            }
        }
        // only refresh what is shown
        for meter in &settings.meters {
            match meter {
                SystemMeter::Cpu => {
                    stats.cpu_percent = self.sample_cpu();
                },
                SystemMeter::Ram => {
                    self.sample_memory();
                    stats.memory_used_bytes = self.system.used_memory();
                    stats.memory_total_bytes = self.system.total_memory();
                },
                SystemMeter::Disk if self.disk_time.is_some() => {
                    stats.disk_busy_percent = self
                        .disk_time
                        .as_mut()
                        .and_then(|disk_time| disk_time.sample());
                },
                SystemMeter::Disk => {
                    let remove_not_listed_disks = true;
                    self.disks
                        .refresh_specifics(remove_not_listed_disks, disk_refresh_kind());
                    let (read, written) = self.disks.list().iter().map(|disk| disk.usage()).fold(
                        (0, 0),
                        |(read, written), usage| {
                            (read + usage.read_bytes, written + usage.written_bytes)
                        },
                    );
                    stats.disk_read_bytes_per_second = per_second(read);
                    stats.disk_write_bytes_per_second = per_second(written);
                },
                SystemMeter::Net => {
                    let remove_not_listed_interfaces = true;
                    self.networks.refresh(remove_not_listed_interfaces);
                    // the busiest interface rather than the sum of all of them, since traffic
                    // is often counted on several (eg. on a virtual switch and the adapter
                    // behind it)
                    if let Some((_, data)) = self
                        .networks
                        .iter()
                        .filter(|(name, _)| !is_loopback(name))
                        .max_by_key(|(_, data)| data.total_received() + data.total_transmitted())
                    {
                        stats.network_received_bytes_per_second = per_second(data.received());
                        stats.network_transmitted_bytes_per_second = per_second(data.transmitted());
                    }
                    if interval >= MINIMUM_PEAK_INTERVAL {
                        self.network_peak.observe(stats.network_bytes_per_second());
                    }
                    stats.network_peak_bytes_per_second = self.network_peak.bytes_per_second;
                },
                SystemMeter::Git => stats.git_changes = self.git_changes.current(),
                // read above
                SystemMeter::ClaudeSession | SystemMeter::ClaudeWeekly => {},
            }
        }
        stats
    }
}

fn push_history(history: &mut VecDeque<f32>, percent: f32) {
    if history.len() >= HISTORY_LENGTH {
        history.pop_front();
    }
    history.push_back(percent.clamp(0.0, 100.0));
}

/// The "% Disk Time" performance counter of the system drive (as shown by eg. the Resource
/// Monitor), clamped to 100% (it goes beyond that with several outstanding requests).
#[cfg(windows)]
struct DiskTime {
    query: isize,
    counter: isize,
}

#[cfg(windows)]
impl DiskTime {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Performance::{
            PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhOpenQueryW,
        };
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
        let path: Vec<u16> = format!("\\LogicalDisk({})\\% Disk Time", drive)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut query = 0;
        let mut counter = 0;
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                return None;
            }
            if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0 {
                PdhCloseQuery(query);
                return None;
            }
            // the counter is a rate between two collections, this is the first
            PdhCollectQueryData(query);
        }
        Some(DiskTime { query, counter })
    }
    fn sample(&mut self) -> Option<f32> {
        // not in windows-sys: "do not cap the value at 100", see PdhGetFormattedCounterValue
        const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
        use windows_sys::Win32::System::Performance::{
            PdhCollectQueryData, PdhGetFormattedCounterValue, PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE,
        };
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let mut value: PDH_FMT_COUNTERVALUE = std::mem::zeroed();
            if PdhGetFormattedCounterValue(
                self.counter,
                PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
                std::ptr::null_mut(),
                &mut value,
            ) != 0
            {
                return None;
            }
            Some(value.Anonymous.doubleValue.clamp(0.0, 100.0) as f32)
        }
    }
}

#[cfg(windows)]
impl Drop for DiskTime {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Performance::PdhCloseQuery(self.query);
        }
    }
}

#[cfg(not(windows))]
struct DiskTime;

#[cfg(not(windows))]
impl DiskTime {
    fn new() -> Option<Self> {
        None
    }
    fn sample(&mut self) -> Option<f32> {
        None
    }
}

/// An AI agent's subscription usage for the `ai` meters (see `claude_usage`): read again every
/// few minutes by running the agent (eg. `claude -p /usage`, `agy usage`) in the background, so that sampling is never held up by
/// it. Readings are shared through a file with the other sessions and the command palette, so a
/// recent one taken by them is used rather than reading it again.
struct ClaudeUsageReader {
    agent: AiAgent,
    path: PathBuf,
    // when the shared file was last looked at
    file_read: Option<Instant>,
    usage: Arc<Mutex<Option<ClaudeUsage>>>,
    // when the reading in the background started (a failed one keeps it, to retry later)
    check_started: Arc<Mutex<Option<u64>>>,
}

impl ClaudeUsageReader {
    fn new(agent: AiAgent, path: PathBuf) -> Self {
        ClaudeUsageReader {
            agent,
            path,
            file_read: None,
            usage: Arc::new(Mutex::new(None)),
            check_started: Arc::new(Mutex::new(None)),
        }
    }
    /// The latest reading, if there is one yet. Starts reading it again when it is old.
    fn current(&mut self) -> Option<ClaudeUsage> {
        let now = unix_now();
        // the meters are sampled every second, the file only changes every few minutes
        let read_file = self.file_read.map_or(true, |read| {
            read.elapsed() >= CLAUDE_USAGE_FILE_READ_INTERVAL
        });
        let saved = if read_file {
            self.file_read = Some(Instant::now());
            std::fs::read_to_string(&self.path)
                .ok()
                .and_then(|contents| ClaudeUsage::from_file(&contents))
        } else {
            None
        };
        let mut usage = self.usage.lock().unwrap();
        if let Some(saved) = saved {
            if usage
                .as_ref()
                .map_or(true, |usage| saved.taken_at > usage.taken_at)
            {
                *usage = Some(saved);
            }
        }
        let due = usage.as_ref().map_or(true, |usage| {
            usage.taken_at + claude_usage::METER_CHECK_INTERVAL_SECONDS <= now
                || usage.is_outdated(now)
        });
        let mut check_started = self.check_started.lock().unwrap();
        let checking = check_started.map_or(false, |started| {
            started + claude_usage::CHECK_TIMEOUT_SECONDS > now
        });
        if due && !checking {
            *check_started = Some(now);
            self.start_check();
        }
        usage.clone()
    }
    fn start_check(&self) {
        let agent = self.agent;
        let path = self.path.clone();
        let usage = self.usage.clone();
        let check_started = self.check_started.clone();
        let spawned = thread::Builder::new()
            .name("claude_usage".to_string())
            .spawn(move || match read_usage(agent) {
                Ok(reading) => {
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Err(e) = std::fs::write(&path, reading.to_file()) {
                        log::error!("Failed to save the Claude usage: {}", e);
                    }
                    *usage.lock().unwrap() = Some(reading);
                    *check_started.lock().unwrap() = None;
                },
                // retried once the check times out
                Err(e) => log::error!("Failed to read the {} usage: {}", agent.label(), e),
            });
        if let Err(e) = spawned {
            log::error!("Failed to start reading the Claude usage: {}", e);
        }
    }
}

/// Runs `agent`'s usage command (eg. `claude -p /usage`) and reads what it printed.
fn read_usage(agent: AiAgent) -> Result<ClaudeUsage, String> {
    let (program, args) = claude_usage::command_for(agent)
        .and_then(|command| command.split_first())
        .ok_or("no command to read the usage with")?;
    let output = background_command(program)
        .args(args)
        .output()
        .map_err(|e| format!("failed to run {}: {}", program, e))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    claude_usage::parse_output(agent, &stdout, unix_now()).ok_or_else(|| match agent {
        AiAgent::Claude => claude_usage::failure_reason(&String::from_utf8_lossy(&output.stderr)),
        _ => format!(
            "could not read the usage from `{}` (is it installed and logged in?)",
            claude_usage::command_for(agent)
                .unwrap_or_default()
                .join(" ")
        ),
    })
}

/// The lines added and removed in the repository of the focused pane, for the `git` meter:
/// counted with git in the background, since that can take a while in a large repository.
#[derive(Default)]
struct GitChangesReader {
    // the folder the last count started in, and when
    checked: Option<(PathBuf, Instant)>,
    // the folder of the latest count, and the count (none outside of a repository)
    changes: Arc<Mutex<Option<(PathBuf, Option<(u64, u64)>)>>>,
    checking: Arc<AtomicBool>,
}

impl GitChangesReader {
    /// The latest count in the folder of the focused pane, if it is in a repository. Starts
    /// counting again when it is old or about another folder.
    fn current(&mut self) -> Option<(u64, u64)> {
        let cwd = FOCUSED_CWD.lock().unwrap().clone()?;
        let due = GIT_CHANGES_STALE.load(Ordering::Relaxed)
            || self.checked.as_ref().map_or(true, |(checked, started)| {
                *checked != cwd || started.elapsed() >= GIT_CHANGES_CHECK_INTERVAL
            });
        // (asked for while counting, it waits for that count to end)
        if due && !self.checking.swap(true, Ordering::Relaxed) {
            GIT_CHANGES_STALE.store(false, Ordering::Relaxed);
            self.checked = Some((cwd.clone(), Instant::now()));
            self.start_check(cwd.clone());
        }
        match &*self.changes.lock().unwrap() {
            Some((counted, changes)) if *counted == cwd => *changes,
            _ => None,
        }
    }
    fn start_check(&self, cwd: PathBuf) {
        let changes = self.changes.clone();
        let checking = self.checking.clone();
        let spawned = thread::Builder::new()
            .name("git_changes".to_string())
            .spawn(move || {
                let counted = count_git_changes(&cwd);
                *changes.lock().unwrap() = Some((cwd, counted));
                checking.store(false, Ordering::Relaxed);
            });
        if let Err(e) = spawned {
            log::error!("Failed to start counting the git changes: {}", e);
            self.checking.store(false, Ordering::Relaxed);
        }
    }
}

/// The lines added and removed since the last commit (staged or not) in the repository `dir` is
/// in, if it is in one.
fn count_git_changes(dir: &Path) -> Option<(u64, u64)> {
    git_projects::find_root(dir)?;
    let output = background_command("git")
        .arg("-C")
        .arg(dir)
        .args(["--no-optional-locks", "diff", "HEAD", "--shortstat"])
        .output()
        .ok()?;
    if !output.status.success() {
        // there is no commit yet
        return Some((0, 0));
    }
    Some(parse_shortstat(&String::from_utf8_lossy(&output.stdout)))
}

/// Reads what `git diff --shortstat` prints, eg. "2 files changed, 10 insertions(+), 3
/// deletions(-)" (either of the last two is left out when it is zero, and all of it when nothing
/// changed).
fn parse_shortstat(stat: &str) -> (u64, u64) {
    let mut changes = (0, 0);
    for part in stat.split(',') {
        let mut words = part.split_whitespace();
        let count = words
            .next()
            .and_then(|count| count.parse().ok())
            .unwrap_or(0);
        match words.next() {
            Some(word) if word.starts_with("insertion") => changes.0 = count,
            Some(word) if word.starts_with("deletion") => changes.1 = count,
            _ => {},
        }
    }
    changes
}

/// A command run by the server, whose output is read.
fn background_command(program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        // a console program started from the (windowless) server would open a console window
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The highest network throughput seen on this machine, remembered across sessions (in the
/// cache directory) since it takes a while to see the link at full speed.
struct NetworkPeak {
    bytes_per_second: u64,
    saved: u64,
    path: Option<PathBuf>,
}

impl NetworkPeak {
    fn load(path: Option<PathBuf>) -> Self {
        let saved = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|peak| peak.trim().parse().ok())
            .unwrap_or(0);
        NetworkPeak {
            bytes_per_second: saved,
            saved,
            path,
        }
    }
    fn observe(&mut self, bytes_per_second: u64) {
        if bytes_per_second <= self.bytes_per_second {
            return;
        }
        self.bytes_per_second = bytes_per_second;
        if bytes_per_second as f64 > self.saved as f64 * PEAK_SAVE_GROWTH {
            if let Some(path) = &self.path {
                match std::fs::write(path, bytes_per_second.to_string()) {
                    Ok(()) => self.saved = bytes_per_second,
                    Err(e) => log::error!("Failed to save the network peak: {}", e),
                }
            }
        }
    }
}

fn network_peak_path() -> Option<PathBuf> {
    std::fs::create_dir_all(&*ZELLIJ_CACHE_DIR).ok()?;
    Some(ZELLIJ_CACHE_DIR.join("system_meters_network_peak"))
}

fn disk_refresh_kind() -> DiskRefreshKind {
    DiskRefreshKind::nothing().with_io_usage()
}

fn is_loopback(interface_name: &str) -> bool {
    interface_name == "lo" || interface_name.to_ascii_lowercase().contains("loopback")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_from_options_and_ignore_invalid_values() {
        let options = Options {
            system_meters: Some("net, cpu".to_owned()),
            system_meters_position: Some("top".to_owned()),
            system_meters_style: Some("nonsense".to_owned()),
            system_meters_labels: Some("ascii".to_owned()),
            ai_usage_agent: Some("antigravity".to_owned()),
            agent_panes_group_by_path: Some(true),
            agent_panes_path: Some("full".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            MeterSettings::from_options(&options),
            MeterSettings {
                meters: vec![SystemMeter::Net, SystemMeter::Cpu],
                position: SystemMetersPosition::Top,
                style: SystemMetersStyle::Text,
                labels: SystemMetersLabels::Ascii,
                hide_from: SystemMetersHideFrom::Right,
                ai_usage_agent: "antigravity".to_owned(),
                agent_panes_group_by_path: true,
                agent_panes_path: AgentPanesPath::Full,
            }
        );
        assert_eq!(
            MeterSettings::from_options(&Options::default()),
            MeterSettings {
                meters: vec![
                    SystemMeter::Cpu,
                    SystemMeter::Ram,
                    SystemMeter::Disk,
                    SystemMeter::Net,
                    SystemMeter::Git,
                    SystemMeter::ClaudeSession,
                ],
                position: SystemMetersPosition::Top,
                style: SystemMetersStyle::Text,
                labels: SystemMetersLabels::Ascii,
                hide_from: SystemMetersHideFrom::Right,
                ai_usage_agent: "claude".to_owned(),
                agent_panes_group_by_path: false,
                agent_panes_path: AgentPanesPath::Last,
            }
        );
        assert_eq!(
            MeterSettings::from_options(&Options {
                system_meters: Some(String::new()),
                ..Default::default()
            })
            .meters,
            vec![]
        );
    }

    #[test]
    fn sampling_reports_only_the_selected_meters() {
        let mut sampler = Sampler::new();
        let settings = MeterSettings {
            meters: vec![SystemMeter::Ram],
            ..Default::default()
        };
        let stats = sampler.sample(&settings);
        assert_eq!(stats.meters, vec![SystemMeter::Ram]);
        assert!(stats.memory_total_bytes > 0);
        assert!(stats.memory_used_bytes <= stats.memory_total_bytes);
        assert_eq!(stats.cpu_percent, 0.0);
    }

    #[test]
    fn the_claude_usage_saved_by_others_is_used() {
        let path =
            std::env::temp_dir().join(format!("zellij-claude-usage-test-{}", std::process::id()));
        let saved = ClaudeUsage {
            session: Some(claude_usage::Limit {
                percent: 65.0,
                resets_at: Some(unix_now() + 3600),
            }),
            weekly: None,
            taken_at: unix_now(),
        };
        std::fs::write(&path, saved.to_file()).unwrap();
        let mut reader = ClaudeUsageReader::new(AiAgent::Claude, path.clone());
        // recent enough: not read again
        assert_eq!(reader.current(), Some(saved));
        assert_eq!(*reader.check_started.lock().unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_git_changes_are_read_from_the_short_stat() {
        assert_eq!(
            parse_shortstat(
                " 2 files changed, 10 insertions(+), 3 deletions(-)
"
            ),
            (10, 3)
        );
        assert_eq!(
            parse_shortstat(
                " 1 file changed, 1 deletion(-)
"
            ),
            (0, 1)
        );
        assert_eq!(parse_shortstat(""), (0, 0));
    }

    #[test]
    fn the_network_peak_is_remembered_across_sessions() {
        let path =
            std::env::temp_dir().join(format!("zellij-network-peak-test-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut peak = NetworkPeak::load(Some(path.clone()));
        assert_eq!(peak.bytes_per_second, 0);
        peak.observe(1_000);
        peak.observe(500);
        assert_eq!(peak.bytes_per_second, 1_000);
        // small increases are not saved every time
        peak.observe(1_001);
        assert_eq!(
            NetworkPeak::load(Some(path.clone())).bytes_per_second,
            1_000
        );
        peak.observe(2_000);
        assert_eq!(
            NetworkPeak::load(Some(path.clone())).bytes_per_second,
            2_000
        );
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(windows)]
    #[test]
    fn the_disk_meter_reports_how_busy_the_disk_is_on_windows() {
        let mut sampler = Sampler::new();
        let settings = MeterSettings {
            meters: vec![SystemMeter::Disk],
            ..Default::default()
        };
        std::thread::sleep(Duration::from_millis(200));
        let busy = sampler
            .sample(&settings)
            .disk_busy_percent
            .expect("the % Disk Time counter is available");
        assert!((0.0..=100.0).contains(&busy));
    }
}
