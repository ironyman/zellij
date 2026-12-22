//! Claude Code sessions running in this Zellij session's panes: the server tells which
//! conversation each agent pane holds (`PaneInfo::agent_conversation`, from Claude Code's
//! `~/.claude/sessions/<pid>.json`), and the pane's OSC 7501 status how it goes (see
//! `update_claude_sessions` in the palette). They are listed with the AI tasks. Also what a
//! session used and changed, added up from its transcript (see `start_stats`).

use std::collections::BTreeMap;
use std::fs;

use zellij_tile::prelude::run_command_with_env_variables_and_cwd;

use crate::tasks;

/// What a session is doing, as its pane's status tells.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SessionState {
    // working on a prompt
    Working,
    // waiting for the user: a permission, a question...
    NeedsInput,
    // finished its turn (or has not been given anything yet)
    Idle,
    // the session ended (why, if known)
    Ended(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub id: String,
    pub cwd: String,
    // the Zellij session and pane it runs in, if it does
    pub zellij_session: Option<String>,
    pub pane: Option<u32>,
    pub state: SessionState,
    // the tool it is running, or what it waits for
    pub activity: Option<String>,
    // the first prompt (what the session is about) and the last one
    pub first_prompt: Option<String>,
    pub last_prompt: Option<String>,
    // the title Claude Code gave the session (what it shows in the terminal's title), once it has
    // one: from the hook of the last turn that ended
    pub claude_title: Option<String>,
    // seconds since the epoch
    pub started: u64,
    pub updated: u64,
    // the time of the last event applied (nanoseconds), so that events arriving out of order (the
    // hooks run in the background) do not undo later ones
    pub last_event: u64,
    // the transcript (where Claude Code keeps the conversation), see `start_stats`
    pub transcript: Option<String>,
    // the run of an AI task it is (`(task id, run)`), see `hook_command_for_run`
    pub task_run: Option<(u64, u64)>,
    // the Claude Code process it runs in (pid, start time in seconds since the epoch), as its hook
    // found it: when it is gone, so is the session (see `start_process_check`)
    pub process: Option<(u32, u64)>,
}

/// What a session used and changed so far, added up from its transcript (and its subagents'
/// transcripts) by `start_stats`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionStats {
    // the transcript it was added up from
    pub transcript: Option<String>,
    pub models: Vec<ModelTokens>,
    // by the Edit and Write tools (not by commands Claude ran)
    pub lines_added: u64,
    pub lines_removed: u64,
}

/// The tokens of one model (`<model>/fast` in fast mode).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelTokens {
    pub model: String,
    pub input: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl ModelTokens {
    /// All the input: new, written to the cache and read from it.
    pub fn total_input(&self) -> u64 {
        self.input + self.cache_write_5m + self.cache_write_1h + self.cache_read
    }
    /// What it would cost at API prices, in dollars, if the model's prices are known.
    pub fn cost(&self) -> Option<f64> {
        let (model, fast) = match self.model.strip_suffix("/fast") {
            Some(model) => (model, true),
            None => (self.model.as_str(), false),
        };
        let (input, output, cache_read) = model_prices(model)?;
        let tokens = |count: u64, price: f64| count as f64 * price / 1_000_000.0;
        let cost = tokens(self.input, input)
            + tokens(self.cache_write_5m, input * 1.25)
            + tokens(self.cache_write_1h, input * 2.0)
            + tokens(self.cache_read, cache_read)
            + tokens(self.output, output);
        // (fast mode is twice the price)
        Some(if fast { cost * 2.0 } else { cost })
    }
}

/// API prices in dollars per million tokens - input, output and cache reads - by model id (eg.
/// "claude-opus-5-5", maybe with a date or "[1m]" after it). Cache writes are 1.25 times the
/// input price for 5 minutes, twice for an hour.
fn model_prices(model: &str) -> Option<(f64, f64, f64)> {
    const PRICES: &[(&str, (f64, f64, f64))] = &[
        ("claude-fable-5-1", (10.0, 50.0, 0.25)),
        ("claude-mythos-5-1", (10.0, 50.0, 0.25)),
        ("claude-fable-5", (10.0, 50.0, 1.0)),
        ("claude-mythos-5", (10.0, 50.0, 1.0)),
        ("claude-opus-5-5", (4.0, 20.0, 0.2)),
        ("claude-opus-5", (5.0, 25.0, 0.5)),
        ("claude-opus-4-8", (5.0, 25.0, 0.5)),
        ("claude-opus-4-7", (5.0, 25.0, 0.5)),
        ("claude-opus-4-6", (5.0, 25.0, 0.5)),
        ("claude-opus-4-5", (5.0, 25.0, 0.5)),
        ("claude-opus-4", (15.0, 75.0, 1.5)),
        ("claude-sonnet-5-5", (2.0, 10.0, 0.2)),
        ("claude-sonnet-5", (2.0, 10.0, 0.2)),
        ("claude-sonnet-4", (3.0, 15.0, 0.3)),
        ("claude-haiku-4-5", (1.0, 5.0, 0.1)),
        // (Codex: OpenAI's prices for GPT-5, an estimate for the models after it)
        ("gpt-5", (1.25, 10.0, 0.125)),
    ];
    // the longest id that starts it, so that "claude-opus-5-5" is not taken for "claude-opus-5"
    PRICES
        .iter()
        .filter(|(id, _)| model.starts_with(id))
        .max_by_key(|(id, _)| id.len())
        .map(|(_, prices)| *prices)
}

impl SessionStats {
    pub fn tokens_in(&self) -> u64 {
        self.models.iter().map(ModelTokens::total_input).sum()
    }
    pub fn tokens_out(&self) -> u64 {
        self.models.iter().map(|m| m.output).sum()
    }
    /// The cost at API prices, and whether that is all of it (the prices of some models may not
    /// be known).
    pub fn cost(&self) -> (f64, bool) {
        let costs: Vec<Option<f64>> = self
            .models
            .iter()
            .filter(|m| m.total_input() + m.output > 0)
            .map(ModelTokens::cost)
            .collect();
        (
            costs.iter().flatten().sum(),
            costs.iter().all(Option::is_some),
        )
    }
}

/// A count, short: 950, 12k, 3.4M.
pub fn format_count(count: u64) -> String {
    match count {
        0..=999 => count.to_string(),
        1_000..=9_999 => format!("{:.1}k", count as f64 / 1_000.0),
        10_000..=999_999 => format!("{}k", count / 1_000),
        _ => format!("{:.1}M", count as f64 / 1_000_000.0),
    }
}

impl Session {
    pub fn is_live(&self) -> bool {
        !matches!(self.state, SessionState::Ended(_))
    }
    /// What the session is about: the title Claude Code gave it, or else (until it has one) its
    /// first prompt, on one line.
    pub fn title(&self) -> String {
        match self.claude_title.as_ref().or(self.first_prompt.as_ref()) {
            Some(title) => one_line(title),
            None => "Claude session".to_owned(),
        }
    }
    pub fn tab_name(&self) -> String {
        tasks::tab_name_for(&self.title())
    }
}

impl Session {
    /// Why the session ended, or why its last turn did not finish (an API error), to show.
    pub fn outcome(&self) -> Option<String> {
        match &self.state {
            SessionState::Ended(reason) => Some(format!(
                "ended: {}",
                describe_end_reason(reason.as_deref().unwrap_or("other"))
            )),
            SessionState::Idle => self
                .activity
                .as_ref()
                .filter(|a| a.starts_with("API error"))
                .cloned(),
            _ => None,
        }
    }
}

/// An end reason as people read it: those of Claude Code's `SessionEnd`, and ours (see `end`).
pub fn describe_end_reason(reason: &str) -> String {
    match reason {
        "clear" => "/clear (continued as a new session)",
        "resume" => "/resume (switched to another session)",
        "logout" => "logged out",
        "prompt_input_exit" => "exited",
        "bypass_permissions_disabled" => "bypass permissions disabled",
        "other" => "exited",
        "pane closed" => "its pane was closed",
        "Zellij session exited" => "its Zellij session exited",
        "process exited" => {
            "Claude exited without ending the session (killed, or its terminal was closed)"
        },
        "no events" => "no events for a long time (presumed gone)",
        other => other,
    }
    .to_owned()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The command that continues a session in a new tab (as a fork if it may still run).
pub fn resume_command(session: &Session, fork: bool) -> (String, Vec<String>) {
    let mut args = vec!["--resume".to_owned(), session.id.clone()];
    if fork {
        args.push("--fork-session".to_owned());
    }
    (tasks::DEFAULT_AGENT.to_owned(), args)
}

/// The script that adds up what a session used and changed (see `start_stats`) on Windows. Its
/// arguments: the session's transcript (`?` if not known) and its id, to find the transcript with
/// when it is not known (`<config dir>/projects/*/<id>.jsonl`). It prints `transcript <path>`,
/// `lines <added> <removed>` and a `model <id> <input> <5m writes> <1h writes> <cache reads>
/// <output>` line per model.
const STATS_SCRIPT_PS1: &str = r#"# Adds up what a Claude Code session used (tokens by model) and changed (lines), from its
# transcript and its subagents' - for the AI tasks of the Zellij command palette.
param([string]$Transcript, [string]$Id)
try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding $false } catch {}
if (-not $Transcript -or -not (Test-Path -LiteralPath $Transcript)) {
    $config = if ($env:CLAUDE_CONFIG_DIR) { $env:CLAUDE_CONFIG_DIR } else { Join-Path $env:USERPROFILE '.claude' }
    $Transcript = Get-ChildItem -LiteralPath (Join-Path $config 'projects') -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { Join-Path $_.FullName "$Id.jsonl" } |
        Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if (-not $Transcript) { [Console]::Error.WriteLine("no transcript found for session $Id"); exit 2 }
}
$models = @{}
$added = [long]0
$removed = [long]0
$paths = @($Transcript)
$subagents = Join-Path (Join-Path (Split-Path -Parent $Transcript) $Id) 'subagents'
if (Test-Path -LiteralPath $subagents) {
    $paths += @(Get-ChildItem -LiteralPath $subagents -Filter '*.jsonl' | ForEach-Object { $_.FullName })
}
foreach ($path in $paths) {
    $lastId = '-'
    $lastModel = '-'
    $lastUsage = [long[]]@(0, 0, 0, 0, 0)
    $stream = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite')
    $reader = New-Object IO.StreamReader($stream, [Text.Encoding]::UTF8)
    try {
        while ($null -ne ($line = $reader.ReadLine())) {
            if ($line.Contains('"role":"assistant"') -and $line.Contains('"usage":{')) {
                $msg = if ($line -match '"id":"(msg_[^"]+)"') { $Matches[1] } else { '-' }
                $model = if ($line -match '"model":"([^"]+)"') { $Matches[1] } else { 'unknown' }
                if ($line.Contains('"speed":"fast"')) { $model += '/fast' }
                $u = $line.Substring($line.IndexOf('"usage":{'))
                $get = { param($key) if ($u -match ('"' + $key + '":(\d+)')) { [long]$Matches[1] } else { [long]0 } }
                $write1h = & $get 'ephemeral_1h_input_tokens'
                $usage = [long[]]@((& $get 'input_tokens'), ((& $get 'cache_creation_input_tokens') - $write1h), $write1h, (& $get 'cache_read_input_tokens'), (& $get 'output_tokens'))
                # a reply is written once per content block, each with its usage so far
                if ($msg -ne '-' -and $msg -eq $lastId -and $models.ContainsKey($lastModel)) {
                    for ($k = 0; $k -lt 5; $k++) { $models[$lastModel][$k] -= $lastUsage[$k] }
                }
                if (-not $models.ContainsKey($model)) { $models[$model] = [long[]]@(0, 0, 0, 0, 0) }
                for ($k = 0; $k -lt 5; $k++) { $models[$model][$k] += $usage[$k] }
                $lastId = $msg; $lastModel = $model; $lastUsage = $usage
            } elseif ($line.Contains('"toolUseResult":{')) {
                $r = $line.Substring($line.IndexOf('"toolUseResult":{'))
                if ($r.StartsWith('"toolUseResult":{"type":"create"')) {
                    if ($r -match '"content":"((?:[^"\\]|\\.)*)"') {
                        # (without escaped backslashes, so that "\\n" is not taken for a line break)
                        $c = $Matches[1].Replace('\\', '')
                        if ($c.Length -gt 0) {
                            $added += ([regex]::Matches($c, '\\n')).Count + [int](-not $c.EndsWith('\n'))
                        }
                    }
                } elseif ($r.Contains('"structuredPatch":[')) {
                    $added += ([regex]::Matches($r, '[\[,]"\+')).Count
                    $removed += ([regex]::Matches($r, '[\[,]"-')).Count
                }
            }
        }
    } finally { $reader.Close() }
}
"transcript $Transcript"
"lines $added $removed"
foreach ($m in $models.Keys) { "model $m $($models[$m] -join ' ')" }
"#;

/// The same for everything else.
const STATS_SCRIPT_SH: &str = r#"# Adds up what a Claude Code session used (tokens by model) and changed (lines), from its
# transcript and its subagents' - for the AI tasks of the Zellij command palette.
transcript=$1
id=$2
if [ ! -f "$transcript" ]; then
    transcript=$(ls "${CLAUDE_CONFIG_DIR:-$HOME/.claude}"/projects/*/"$id".jsonl 2>/dev/null | head -n 1)
    [ -n "$transcript" ] || { echo "no transcript found for session $id" >&2; exit 2; }
fi
printf 'transcript %s\n' "$transcript"
LC_ALL=C awk '
function num(s, key) {
    if (match(s, "\"" key "\":[0-9]+")) return substr(s, RSTART + length(key) + 3, RLENGTH - length(key) - 3) + 0
    return 0
}
FNR == 1 { lastid = "-"; lastmodel = "-"; for (k = 1; k <= 5; k++) last[k] = 0 }
index($0, "\"role\":\"assistant\"") && index($0, "\"usage\":{") {
    id = "-"; if (match($0, /"id":"msg_[^"]+"/)) id = substr($0, RSTART + 6, RLENGTH - 7)
    model = "unknown"; if (match($0, /"model":"[^"]+"/)) model = substr($0, RSTART + 9, RLENGTH - 10)
    if (index($0, "\"speed\":\"fast\"")) model = model "/fast"
    u = substr($0, index($0, "\"usage\":{"))
    w = num(u, "ephemeral_1h_input_tokens")
    use[1] = num(u, "input_tokens"); use[2] = num(u, "cache_creation_input_tokens") - w; use[3] = w
    use[4] = num(u, "cache_read_input_tokens"); use[5] = num(u, "output_tokens")
    # a reply is written once per content block, each with its usage so far
    if (id != "-" && id == lastid && (lastmodel in models)) for (k = 1; k <= 5; k++) tok[lastmodel, k] -= last[k]
    models[model] = 1
    for (k = 1; k <= 5; k++) { tok[model, k] += use[k]; last[k] = use[k] }
    lastid = id; lastmodel = model
    next
}
index($0, "\"toolUseResult\":{") {
    r = substr($0, index($0, "\"toolUseResult\":{"))
    if (index(r, "\"toolUseResult\":{\"type\":\"create\"") == 1) {
        if (match(r, /"content":"([^"\\]|\\.)*"/)) {
            c = substr(r, RSTART + 11, RLENGTH - 12)
            gsub(/\\\\/, "", c)
            if (c != "") { t = c; added += gsub(/\\n/, "", t) + (substr(c, length(c) - 1) != "\\n") }
        }
    } else if (index(r, "\"structuredPatch\":[")) {
        t = r; added += gsub(/[\[,]"\+/, "", t); t = r; removed += gsub(/[\[,]"-/, "", t)
    }
}
END {
    printf "lines %d %d\n", added, removed
    for (m in models) printf "model %s %d %d %d %d %d\n", m, tok[m, 1], tok[m, 2], tok[m, 3], tok[m, 4], tok[m, 5]
}' "$transcript" $(ls "$(dirname "$transcript")/$id/subagents/"*.jsonl 2>/dev/null)
"#;

const STATS_SCRIPT: &str = "zellij_claude_session_stats";

fn stats_script_name(windows: bool) -> String {
    format!("{}.{}", STATS_SCRIPT, if windows { "ps1" } else { "sh" })
}

/// Writes the script that adds up a session's stats into the cache folder (again on every start,
/// so that it is up to date). Only the palette runs it, so it is there when it is needed.
pub fn write_stats_script(windows: bool) {
    let script = if windows {
        STATS_SCRIPT_PS1
    } else {
        STATS_SCRIPT_SH
    };
    let path = format!("/cache/{}", stats_script_name(windows));
    if fs::read_to_string(&path).ok().as_deref() != Some(script) {
        if let Err(e) = fs::write(&path, script) {
            eprintln!("Failed to write {}: {}", path, e);
        }
    }
}

const STATS_CONTEXT_KEY: &str = "command_palette_claude_session_stats";

/// Adds up what a session used and changed, from its transcript (found from its id if not
/// known). The result should be passed to `handle_stats_result`.
pub fn start_stats(session_id: &str, transcript: Option<&str>, windows: bool) {
    let transcript = transcript.unwrap_or("?");
    let script = stats_script_name(windows);
    let command: Vec<&str> = if windows {
        vec![
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &script,
            transcript,
            session_id,
        ]
    } else {
        vec!["sh", &script, transcript, session_id]
    };
    let mut context = BTreeMap::new();
    context.insert(STATS_CONTEXT_KEY.to_owned(), session_id.to_owned());
    run_command_with_env_variables_and_cwd(
        &command,
        BTreeMap::new(),
        std::path::PathBuf::from("/cache"),
        context,
    );
}

/// The stats of a session (by id), if this result belongs to `start_stats`.
pub fn handle_stats_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<(String, Result<SessionStats, String>)> {
    let session_id = context.get(STATS_CONTEXT_KEY)?.clone();
    let result = match exit_code {
        Some(0) => Ok(parse_stats(&String::from_utf8_lossy(stdout))),
        _ => Err(first_line(stderr)),
    };
    Some((session_id, result))
}

/// Reads what the stats script printed.
pub fn parse_stats(output: &str) -> SessionStats {
    let mut stats = SessionStats::default();
    for line in output.lines() {
        let line = line.trim_end();
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        let number = |n: &str| n.parse::<i64>().unwrap_or(0).max(0) as u64;
        match key {
            "transcript" => stats.transcript = Some(value.to_owned()),
            "lines" => {
                let mut numbers = value.split(' ').map(number);
                stats.lines_added = numbers.next().unwrap_or(0);
                stats.lines_removed = numbers.next().unwrap_or(0);
            },
            "model" => {
                let mut fields = value.split(' ');
                let model = fields.next().unwrap_or("unknown").to_owned();
                let mut numbers = fields.map(number);
                let mut next = || numbers.next().unwrap_or(0);
                stats.models.push(ModelTokens {
                    model,
                    input: next(),
                    cache_write_5m: next(),
                    cache_write_1h: next(),
                    cache_read: next(),
                    output: next(),
                });
            },
            _ => {},
        }
    }
    // the most used first
    stats
        .models
        .sort_by_key(|m| std::cmp::Reverse(m.total_input() + m.output));
    stats
}

fn first_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("unknown error")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_priced_by_model() {
        let tokens = |model: &str| ModelTokens {
            model: model.to_owned(),
            input: 1_000_000,
            cache_write_5m: 1_000_000,
            cache_write_1h: 1_000_000,
            cache_read: 1_000_000,
            output: 1_000_000,
        };
        // 4 + 5 + 8 + 0.2 + 20
        assert_eq!(tokens("claude-opus-5-5").cost(), Some(37.2));
        assert_eq!(tokens("claude-opus-5-5[1m]").cost(), Some(37.2));
        assert_eq!(tokens("claude-opus-5-5/fast").cost(), Some(74.4));
        // 5 + 6.25 + 10 + 0.5 + 25
        assert_eq!(tokens("claude-opus-5").cost(), Some(46.75));
        assert_eq!(tokens("claude-opus-4-1-20250805").cost(), Some(140.25));
        assert_eq!(tokens("claude-sonnet-4-5-20250929").cost(), Some(28.05));
        // (Codex: GPT-5's prices) 1.25 + 1.5625 + 2.5 + 0.125 + 10
        assert_eq!(tokens("gpt-5.3-codex").cost(), Some(15.4375));
        assert_eq!(tokens("gemini-3").cost(), None);
        let stats = SessionStats {
            models: vec![tokens("claude-haiku-4-5"), tokens("unknown")],
            lines_added: 1,
            lines_removed: 0,
            transcript: None,
        };
        let parsed = parse_stats(
            "transcript C:\\a b\\s.jsonl\r\nlines 12 3\nmodel x/fast 0 0 0 0 7\nmodel claude-opus-5-5 1 2 3 4 5\n",
        );
        assert_eq!(parsed.transcript.as_deref(), Some("C:\\a b\\s.jsonl"));
        assert_eq!((parsed.lines_added, parsed.lines_removed), (12, 3));
        // the most used first
        assert_eq!(parsed.models[0].model, "claude-opus-5-5");
        assert_eq!(parsed.models[0].cache_read, 4);
        // (the unknown model is left out of the cost, which is then a lower bound)
        let (cost, complete) = stats.cost();
        assert_eq!(((cost * 100.0).round(), complete), (935.0, false));
        assert_eq!(
            (stats.tokens_in(), stats.tokens_out()),
            (8_000_000, 2_000_000)
        );
        assert_eq!(format_count(950), "950");
        assert_eq!(format_count(1_250), "1.2k");
        assert_eq!(format_count(45_600), "45k");
    }
}
