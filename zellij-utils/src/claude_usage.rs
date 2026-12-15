//! How much of the Claude subscription's usage limits is used: shown by the `ai` and `ai7` system
//! meters, and waited for by the command palette's AI tasks.
//!
//! The numbers come from Claude Code's `/usage` command run in print mode (see `COMMAND`): it is a
//! local command (no request to the model, so it costs nothing, and with
//! `--no-session-persistence` nothing is saved) whose result carries a structured report of the
//! limits. Readings are shared through a file in the cache directory (see `FILE_NAME`), so that
//! the sessions and the palette do not all run the command.

use crate::ai_agents::AiAgent;
use serde_json::Value;

/// The command that reads the usage, and its arguments.
pub const COMMAND: &[&str] = &[
    "claude",
    "-p",
    "/usage",
    "--output-format",
    "stream-json",
    "--verbose",
    "--no-session-persistence",
    // so that no hooks run (eg. the ones tracking Claude sessions for the command palette)
    "--settings",
    r#"{"disableAllHooks":true}"#,
];

/// The file readings are shared through. It is in the command palette's plugin cache folder (the
/// palette sees that folder as `/cache`, the server finds it with `cache_file_path`).
pub const FILE_NAME: &str = "claude_usage.kdl";

/// Where the server finds `FILE_NAME`, given the cache directory (`ZELLIJ_CACHE_DIR`): in the
/// plugin cache folder of `zellij:command-palette` (see `make_plugin_url_path_safe`).
pub fn cache_file_path(cache_dir: &std::path::Path) -> std::path::PathBuf {
    cache_dir
        .join("zellij_command-palette")
        .join("plugin_cache")
        .join(FILE_NAME)
}

/// How often the usage is read while a task waits for it.
pub const CHECK_INTERVAL_SECONDS: u64 = 10;
/// How often it is read while the last reading says the waiting tasks cannot run until a limit
/// resets: the session usage only goes down when its window resets, so this is only in case
/// something else changed (eg. the plan).
pub const BLOCKED_CHECK_INTERVAL_SECONDS: u64 = 5 * 60;
/// How often it is read while it is only shown on a task page in the palette.
pub const SHOWN_CHECK_INTERVAL_SECONDS: u64 = 60;
/// How often the `ai` and `ai7` meters read it (sooner when a limit resets, and a newer reading
/// taken by the palette or another session is used as soon as it is saved).
pub const METER_CHECK_INTERVAL_SECONDS: u64 = 5 * 60;
/// How long a check can take before it is considered lost and run again.
pub const CHECK_TIMEOUT_SECONDS: u64 = 2 * 60;

/// Usage of one limit: how much is used (0 to 100) and when its window resets (seconds since the
/// epoch, UTC).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limit {
    pub percent: f64,
    pub resets_at: Option<u64>,
}

impl Limit {
    /// How much is used now: nothing once the window reset since the reading.
    pub fn percent_at(&self, now: u64) -> f64 {
        match self.resets_at {
            Some(resets_at) if resets_at <= now => 0.0,
            _ => self.percent,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeUsage {
    // the 5-hour window
    pub session: Option<Limit>,
    pub weekly: Option<Limit>,
    pub taken_at: u64,
}

impl ClaudeUsage {
    /// Whether a window reset since the reading was taken, so its numbers are out of date.
    pub fn is_outdated(&self, now: u64) -> bool {
        [self.session, self.weekly]
            .iter()
            .flatten()
            .any(|limit| limit.resets_at.map_or(false, |at| at <= now))
    }
    /// Whether a task waiting for session usage below `below` percent can run: the session
    /// window is below it and the weekly limit is not used up.
    pub fn allows(&self, below: u8, now: u64) -> bool {
        if self.is_outdated(now) {
            return false;
        }
        let session_ok = self
            .session
            .map_or(true, |session| session.percent < below as f64);
        let weekly_ok = self.weekly.map_or(true, |weekly| weekly.percent < 100.0);
        session_ok && weekly_ok
    }
    /// When to read the usage again for a task that waits for session usage below `below`:
    /// soon, unless this reading says it cannot run before a limit resets - then at that reset
    /// (and now and then until it).
    pub fn next_check(&self, below: u8) -> u64 {
        let soon = self.taken_at + CHECK_INTERVAL_SECONDS;
        let blocking = [(self.session, below as f64), (self.weekly, 100.0)]
            .into_iter()
            .filter_map(|(limit, threshold)| limit.filter(|limit| limit.percent >= threshold))
            .map(|limit| limit.resets_at)
            .collect::<Vec<_>>();
        if blocking.is_empty() {
            return soon;
        }
        // all the limits that block have to reset
        match blocking.into_iter().collect::<Option<Vec<u64>>>() {
            Some(resets) => {
                let until = resets.into_iter().max().unwrap_or(0);
                if until <= soon {
                    soon
                } else {
                    until.min(self.taken_at + BLOCKED_CHECK_INTERVAL_SECONDS)
                }
            },
            // not known when it resets
            None => soon,
        }
    }
    /// The contents of `FILE_NAME`.
    pub fn to_file(&self) -> String {
        let mut contents = format!(
            "// Claude subscription usage, read with `claude -p /usage`\ntaken_at {}\n",
            self.taken_at
        );
        for (name, limit) in [("session", self.session), ("weekly", self.weekly)] {
            if let Some(limit) = limit {
                contents.push_str(&format!("{} {}", name, limit.percent));
                if let Some(resets_at) = limit.resets_at {
                    contents.push_str(&format!(" {}", resets_at));
                }
                contents.push('\n');
            }
        }
        contents
    }
    pub fn from_file(contents: &str) -> Option<ClaudeUsage> {
        let mut usage = ClaudeUsage {
            session: None,
            weekly: None,
            taken_at: 0,
        };
        for line in contents.lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            let limit = || {
                Some(Limit {
                    percent: words.get(1)?.parse().ok()?,
                    resets_at: words.get(2).and_then(|w| w.parse().ok()),
                })
            };
            match words.first() {
                Some(&"taken_at") => usage.taken_at = words.get(1)?.parse().ok()?,
                Some(&"session") => usage.session = limit(),
                Some(&"weekly") => usage.weekly = limit(),
                _ => {},
            }
        }
        Some(usage)
    }
}

/// Finds the usage report in the `stream-json` output of `COMMAND`.
pub fn parse_report(output: &str, now: u64) -> Option<ClaudeUsage> {
    for line in output.lines() {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(limits) = message
            .pointer("/usage_report/rate_limits/limits")
            .and_then(Value::as_array)
        else {
            continue;
        };
        let limit = |kind: &str| {
            limits
                .iter()
                .find(|limit| limit.get("kind").and_then(Value::as_str) == Some(kind))
                .and_then(|limit| {
                    Some(Limit {
                        percent: limit.get("percent")?.as_f64()?,
                        resets_at: limit
                            .get("resets_at")
                            .and_then(Value::as_str)
                            .and_then(parse_timestamp),
                    })
                })
        };
        return Some(ClaudeUsage {
            session: limit("session"),
            weekly: limit("weekly_all"),
            taken_at: now,
        });
    }
    None
}

/// The command that reads Antigravity's usage. It prints a line per limit, its columns separated
/// by tabs: the models it is for, the limit, how much of it remains, and when it resets, eg.
/// "Gemini Models\tWeekly Limit Remaining\t99%\t2026-12-21T23:54:39Z". Not every plan has a
/// limit for the session (about 5 hours).
pub const ANTIGRAVITY_COMMAND: &[&str] = &["agy", "usage"];

/// The command that reads `agent`'s usage, if Zellij can read it (see `AiAgent::has_usage`).
pub fn command_for(agent: AiAgent) -> Option<&'static [&'static str]> {
    match agent {
        AiAgent::Claude => Some(COMMAND),
        AiAgent::Antigravity => Some(ANTIGRAVITY_COMMAND),
        _ => None,
    }
}

/// Reads `agent`'s usage in what its command (`command_for`) printed.
pub fn parse_output(agent: AiAgent, output: &str, now: u64) -> Option<ClaudeUsage> {
    match agent {
        AiAgent::Claude => parse_report(output, now),
        AiAgent::Antigravity => parse_antigravity_usage(output, now),
        _ => None,
    }
}

/// The file `agent`'s readings are shared through: `FILE_NAME` for Claude, eg.
/// "antigravity_usage.kdl" for the others.
pub fn file_name_for(agent: AiAgent) -> String {
    match agent {
        AiAgent::Claude => FILE_NAME.to_owned(),
        _ => format!("{}_usage.kdl", agent.name()),
    }
}

/// Where the server finds `file_name_for(agent)` (see `cache_file_path`).
pub fn cache_file_path_for(cache_dir: &std::path::Path, agent: AiAgent) -> std::path::PathBuf {
    cache_file_path(cache_dir).with_file_name(file_name_for(agent))
}

/// Reads the output of `ANTIGRAVITY_COMMAND`. A limit is the weekly one if its name says so, and
/// the session one if it speaks of hours or a session; when several models have one, the most
/// used counts. None if it has neither (eg. not logged in).
pub fn parse_antigravity_usage(output: &str, now: u64) -> Option<ClaudeUsage> {
    let mut usage = ClaudeUsage {
        session: None,
        weekly: None,
        taken_at: now,
    };
    for line in output.lines() {
        let columns: Vec<&str> = line.split('\t').map(str::trim).collect();
        let [_, name, value, rest @ ..] = columns.as_slice() else {
            continue;
        };
        let Ok(value) = value.trim_end_matches('%').trim().parse::<f64>() else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        let percent = if name.contains("remaining") {
            100.0 - value
        } else {
            value
        };
        let limit = Limit {
            percent: percent.clamp(0.0, 100.0),
            resets_at: rest.first().and_then(|time| parse_timestamp(time)),
        };
        let slot = if name.contains("week") {
            &mut usage.weekly
        } else if name.contains("hour") || name.contains("session") {
            &mut usage.session
        } else {
            continue;
        };
        if slot.map_or(true, |current| limit.percent > current.percent) {
            *slot = Some(limit);
        }
    }
    if usage.session.is_none() && usage.weekly.is_none() {
        None
    } else {
        Some(usage)
    }
}

/// Why `COMMAND` gave no reading, from what it printed on stderr.
pub fn failure_reason(stderr: &str) -> String {
    match stderr.lines().find(|l| !l.trim().is_empty()) {
        Some(reason) => format!("`claude -p /usage` failed: {}", reason.trim()),
        None => "could not read the usage from `claude -p /usage` (is Claude Code installed and logged in to a subscription?)".to_owned(),
    }
}

/// Parses an RFC 3339 time, eg. "2026-10-12T11:09:59.595967+00:00", into seconds since the epoch.
fn parse_timestamp(s: &str) -> Option<u64> {
    let (date, rest) = s.split_once('T')?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: i64 = date_parts.next()?.parse().ok()?;
    let day: i64 = date_parts.next()?.parse().ok()?;
    // the time, then the offset ("Z", "+hh:mm" or "-hh:mm")
    let offset_start = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
    let (time, offset) = rest.split_at(offset_start);
    let mut time_parts = time.split(':');
    let hours: i64 = time_parts.next()?.parse().ok()?;
    let minutes: i64 = time_parts.next()?.parse().ok()?;
    let seconds: f64 = time_parts.next().unwrap_or("0").parse().ok()?;
    let offset_seconds = match offset.chars().next() {
        Some(sign @ ('+' | '-')) => {
            let (h, m) = offset[1..].split_once(':').unwrap_or((&offset[1..], "0"));
            let value = h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60;
            if sign == '+' {
                value
            } else {
                -value
            }
        },
        _ => 0,
    };
    // days since 1970-01-01 (proleptic Gregorian calendar)
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146097 + day_of_era - 719468;
    let utc = days * 86400 + hours * 3600 + minutes * 60 + seconds as i64 - offset_seconds;
    u64::try_from(utc).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_usage_is_read_with_or_without_a_session_limit() {
        // (as `agy usage` printed it on a plan with only a weekly limit)
        let weekly_only = "Gemini Models\tWeekly Limit Remaining\t99%\t2026-12-21T23:54:39Z\n";
        let usage = parse_antigravity_usage(weekly_only, 7).unwrap();
        assert_eq!(usage.session, None);
        let weekly = usage.weekly.unwrap();
        assert_eq!(weekly.percent, 1.0);
        assert_eq!(weekly.resets_at, parse_timestamp("2026-12-21T23:54:39Z"));
        assert_eq!(usage.taken_at, 7);
        // a session limit, and the most used of two models' weekly limits
        let both = "Gemini Models\t5 Hour Limit Remaining\t40%\t2026-12-15T05:00:00Z\n\
                    Gemini Models\tWeekly Limit Remaining\t90%\t2026-12-21T23:54:39Z\n\
                    Claude Models\tWeekly Limit Remaining\t70%\t2026-12-21T23:54:39Z\n";
        let usage = parse_antigravity_usage(both, 0).unwrap();
        assert_eq!(usage.session.unwrap().percent, 60.0);
        assert_eq!(usage.weekly.unwrap().percent, 30.0);
        // not logged in: nothing to show
        assert_eq!(parse_antigravity_usage("Sign in required\n", 0), None);
    }

    #[test]
    fn each_agent_has_its_own_usage_file() {
        let cache = std::path::Path::new("cache");
        assert_eq!(
            cache_file_path_for(cache, AiAgent::Claude),
            cache_file_path(cache)
        );
        assert_eq!(
            cache_file_path_for(cache, AiAgent::Antigravity).file_name(),
            Some(std::ffi::OsStr::new("antigravity_usage.kdl"))
        );
    }

    // trimmed output of `claude -p /usage --output-format stream-json --verbose`
    const OUTPUT: &str = r#"{"type":"system","subtype":"init","session_id":"x"}
{"type":"assistant","message":{"content":[{"type":"text","text":"Current session: 65% used"}]},"usage_report":{"session":{"total_cost_usd":0},"rate_limits":{"limits":[{"kind":"session","group":"session","percent":65,"resets_at":"2026-10-12T11:09:59.595967+00:00","scope":null,"severity":"normal","is_active":true},{"kind":"weekly_all","group":"weekly","percent":37,"resets_at":"2026-10-18T02:59:59.595991+00:00","scope":null,"severity":"normal","is_active":false}]}}}
{"type":"result","subtype":"success","total_cost_usd":0}"#;

    // 2026-10-12 11:09:59 UTC
    const SESSION_RESET: u64 = 1_791_803_399;

    #[test]
    fn the_report_is_read() {
        let usage = parse_report(OUTPUT, 5).unwrap();
        assert_eq!(
            usage.session,
            Some(Limit {
                percent: 65.0,
                resets_at: Some(SESSION_RESET)
            })
        );
        assert_eq!(usage.weekly.map(|w| w.percent), Some(37.0));
        assert_eq!(usage.taken_at, 5);
        assert_eq!(parse_report("not json\n{}", 5), None);
        assert_eq!(
            parse_timestamp("2026-10-12T04:09:59-07:00"),
            Some(SESSION_RESET)
        );
        assert_eq!(parse_timestamp("2026-10-12T11:09:59Z"), Some(SESSION_RESET));
        assert_eq!(ClaudeUsage::from_file(&usage.to_file()), Some(usage));
    }

    #[test]
    fn tasks_run_below_the_threshold_until_the_window_resets() {
        let now = SESSION_RESET - 3600;
        let usage = parse_report(OUTPUT, now).unwrap();
        assert!(usage.allows(80, now));
        assert!(!usage.allows(50, now));
        // once the window resets, the numbers are out of date until read again
        assert!(!usage.allows(80, SESSION_RESET));
        assert!(usage.is_outdated(SESSION_RESET));
        assert_eq!(usage.session.unwrap().percent_at(now), 65.0);
        assert_eq!(usage.session.unwrap().percent_at(SESSION_RESET), 0.0);
        // read again soon while it could change, but not while waiting for a reset
        assert_eq!(usage.next_check(80), now + CHECK_INTERVAL_SECONDS);
        assert_eq!(usage.next_check(50), now + BLOCKED_CHECK_INTERVAL_SECONDS);
        let just_before_reset = ClaudeUsage {
            taken_at: SESSION_RESET - 60,
            ..usage.clone()
        };
        assert_eq!(just_before_reset.next_check(50), SESSION_RESET);
        let weekly_used_up = ClaudeUsage {
            weekly: Some(Limit {
                percent: 100.0,
                resets_at: None,
            }),
            ..usage.clone()
        };
        assert!(!weekly_used_up.allows(80, now));
    }
}
