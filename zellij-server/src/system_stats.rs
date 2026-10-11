//! Samples the system's resource usage for the `system_meters` shown in the bars.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use sysinfo::{DiskRefreshKind, Disks, Networks, System};
use zellij_utils::consts::ZELLIJ_CACHE_DIR;
use zellij_utils::data::{
    Event, SystemMeter, SystemMetersLabels, SystemMetersPosition, SystemMetersStyle, SystemStats,
};
use zellij_utils::input::options::Options;

use crate::plugins::PluginInstruction;
use crate::thread_bus::ThreadSenders;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
// rates measured over less than this are too noisy to be taken as the network's peak
const MINIMUM_PEAK_INTERVAL: Duration = Duration::from_millis(500);
// the peak is saved again when it grows by more than this
const PEAK_SAVE_GROWTH: f64 = 1.05;

/// The meter related options, see `Options::system_meters`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct MeterSettings {
    pub meters: Vec<SystemMeter>,
    pub position: SystemMetersPosition,
    pub style: SystemMetersStyle,
    pub labels: SystemMetersLabels,
}

impl MeterSettings {
    pub fn from_options(options: &Options) -> Self {
        MeterSettings {
            meters: options
                .system_meters
                .as_deref()
                .and_then(|meters| SystemMeter::parse_list(meters).ok())
                .unwrap_or_default(),
            position: options
                .system_meters_position
                .as_deref()
                .and_then(|position| position.parse().ok())
                .unwrap_or_default(),
            style: options
                .system_meters_style
                .as_deref()
                .and_then(|style| style.parse().ok())
                .unwrap_or_default(),
            labels: options
                .system_meters_labels
                .as_deref()
                .and_then(|labels| labels.parse().ok())
                .unwrap_or_default(),
        }
    }
}

/// Owns the sampling thread, which ends when this is dropped (along with the session).
pub struct SystemStatsSampler {
    settings_sender: mpsc::Sender<MeterSettings>,
    current_settings: MeterSettings,
}

impl SystemStatsSampler {
    pub fn start(senders: ThreadSenders, settings: MeterSettings) -> Self {
        let (settings_sender, settings_receiver) = mpsc::channel();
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
            let _ = self.settings_sender.send(settings);
        }
    }
}

fn sample_loop(
    senders: ThreadSenders,
    mut settings: MeterSettings,
    settings_receiver: mpsc::Receiver<MeterSettings>,
) {
    let mut sampler: Option<Sampler> = None;
    loop {
        let stats = if settings.meters.is_empty() {
            // also sent once when the meters are turned off, so that plugins clear them
            sampler = None;
            SystemStats {
                meters: vec![],
                position: settings.position,
                style: settings.style,
                labels: settings.labels,
                ..Default::default()
            }
        } else {
            sampler.get_or_insert_with(Sampler::new).sample(&settings)
        };
        let update = PluginInstruction::Update(vec![(None, None, Event::SystemStats(stats))]);
        if senders.send_to_plugin(update).is_err() {
            return;
        }
        let next_settings = if settings.meters.is_empty() {
            // nothing to sample until the meters are turned on
            settings_receiver
                .recv()
                .map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            settings_receiver.recv_timeout(SAMPLE_INTERVAL)
        };
        match next_settings {
            Ok(new_settings) => {
                // only the latest settings matter
                settings = settings_receiver.try_iter().last().unwrap_or(new_settings);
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
    last_sample: Instant,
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
            last_sample: Instant::now(),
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
            ..Default::default()
        };
        // only refresh what is shown
        for meter in &settings.meters {
            match meter {
                SystemMeter::Cpu => {
                    self.system.refresh_cpu_usage();
                    stats.cpu_percent = self.system.global_cpu_usage();
                },
                SystemMeter::Ram => {
                    self.system.refresh_memory();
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
            }
        }
        stats
    }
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
            ..Default::default()
        };
        assert_eq!(
            MeterSettings::from_options(&options),
            MeterSettings {
                meters: vec![SystemMeter::Net, SystemMeter::Cpu],
                position: SystemMetersPosition::Top,
                style: SystemMetersStyle::Bars,
                labels: SystemMetersLabels::Ascii,
            }
        );
        assert_eq!(
            MeterSettings::from_options(&Options::default()),
            MeterSettings::default()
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
