//! The system resource meters (the `system_meters` option), drawn in place of the right side of
//! the tab bar or the status/compact bar.

use std::collections::BTreeMap;
use zellij_tile::prelude::*;
use zellij_tile_utils::style;

// disk throughput (where the server cannot tell how busy the disk is) is shown relative to a
// recent peak, which decays so that a single burst does not flatten the meter for the rest of
// the session
const DISK_PEAK_DECAY: f64 = 0.95;

const WARN_PERCENT: f64 = 70.0;
const CRITICAL_PERCENT: f64 = 90.0;

/// Clicking the meters asks the command palette (which runs in the background) to launch a task
/// manager. This is what a `MessagePlugin "zellij:command-palette"` keybinding does - a message
/// sent with `pipe_message_to_plugin` carries the caller's cwd in its plugin configuration, which
/// does not match the running palette, so the server would start (and show) another palette.
pub fn launch_task_manager() {
    let action = actions::Action::KeybindPipe {
        name: Some("launch_task_manager".to_owned()),
        payload: None,
        args: None,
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
}

impl SystemMeters {
    /// Returns whether anything visible changed.
    pub fn update(&mut self, stats: SystemStats) -> bool {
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
    pub fn are_shown_at(&self, position: SystemMetersPosition) -> bool {
        self.stats.as_ref().map_or(false, |stats| {
            !stats.meters.is_empty() && stats.position == position
        })
    }
    /// The meters for the bar at `position`, if they are shown there, and how many columns they
    /// take.
    pub fn render(
        &self,
        position: SystemMetersPosition,
        palette: &Styling,
    ) -> Option<(String, usize)> {
        let stats = self.stats.as_ref()?;
        if stats.meters.is_empty() || stats.position != position {
            return None;
        }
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

impl<'a> Painter<'a> {
    fn label(&self, text: &str) -> String {
        let colors = self.palette.text_unselected;
        style!(colors.base, colors.background)
            .dimmed()
            .paint(text)
            .to_string()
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
        style!(foreground, colors.background)
            .bold()
            .paint(text)
            .to_string()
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
        }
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
            .render(SystemMetersPosition::Bottom, &Styling::default())
            .unwrap();
        let output = strip_ansi(&output);
        assert_eq!(len, output.chars().count());
        output
    }

    #[test]
    fn renders_each_style_and_labels_only_at_its_position() {
        let mut meters = SystemMeters::default();
        let all = SystemMeter::ALL.to_vec();
        meters.update(stats(all.clone(), SystemMetersStyle::Bars));
        assert!(meters
            .render(SystemMetersPosition::Top, &Styling::default())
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
            .render(SystemMetersPosition::Bottom, &Styling::default())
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
