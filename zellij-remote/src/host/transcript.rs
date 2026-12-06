//! A Claude session's conversation, read from its transcript (the JSON lines file Claude Code
//! writes as it goes, whose path the session's hooks report), for a device's chat view
//! (`session.transcript`, `session.follow`, `session.entry`).
//!
//! Everything Claude Code keeps about the conversation comes through: the user's prompts (and the
//! images in them), Claude's answers and thinking, each tool call with its input, its result
//! (with the diff, for edits) and its sub agent's own conversation (in `subagents/` next to the
//! transcript), and notes for slash commands, shell commands, interruptions, compactions, hook
//! messages and edits made outside Claude Code. With `everything`, also what Claude Code itself
//! hides: system reminders, meta entries and the attachments it adds to the context.
//!
//! Long texts are cut (tool results at [`Limits::BRIEF`]'s size) and say how long they are; the
//! whole of an entry, images and all, is read by its offset (`entry`). The transcript is read a
//! piece at a time, by byte offsets: the last [`MAX_CHUNK`] bytes first, then what was written
//! after (`After`), or before (`Before`, to scroll back). Only whole lines are read, so a line
//! Claude Code is still writing is read the next time.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

/// The most bytes of the transcript read per request (most of it is tool results and images,
/// which are cut: what is sent is far smaller).
pub const MAX_CHUNK: u64 = 2 * 1024 * 1024;
/// The longest line `entry` reads (an entry with big images).
const MAX_ENTRY: usize = 12 * 1024 * 1024;
const MAX_SUMMARY: usize = 300;

/// Which part of the transcript to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// The end.
    Last,
    /// What follows this offset.
    After(u64),
    /// What comes before this offset.
    Before(u64),
}

/// What is read, and how much of it.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Also what Claude Code hides (reminders, meta entries, attachments).
    pub everything: bool,
    /// Prompts, answers and thinking.
    pub text: usize,
    /// Tool results, tool inputs and diffs.
    pub result: usize,
    /// Notes (command output, attachments).
    pub note: usize,
    /// Whether images come with their data.
    pub images: bool,
}

impl Limits {
    /// For the conversation as it is shown.
    pub const BRIEF: Limits = Limits {
        everything: false,
        text: 32 * 1024,
        result: 2 * 1024,
        note: 2 * 1024,
        images: false,
    };
    /// For one entry, in full (`entry`).
    pub const FULL: Limits = Limits {
        everything: true,
        text: 4 << 20,
        result: 4 << 20,
        note: 4 << 20,
        images: true,
    };

    pub fn brief(everything: bool) -> Limits {
        Limits {
            everything,
            ..Limits::BRIEF
        }
    }
}

/// A piece of a transcript: its messages, which bytes they come from (`start..end`), the
/// transcript's size, and whether more follows `end` (when the piece was cut at [`MAX_CHUNK`]).
pub struct Piece {
    pub messages: Vec<Message>,
    pub start: u64,
    pub end: u64,
    pub size: u64,
    pub more: bool,
}

/// An image in a message: its type, its size (in base64), and its data when asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub media_type: String,
    pub size: usize,
    pub data: Option<String>,
}

/// A message as a device shows it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Message {
    pub id: String,
    /// `user`, `assistant`, `thinking`, `tool`, `result` or `note`
    pub role: &'static str,
    /// what kind of note (`command`, `output`, `interrupted`, `compacted`, `reminder`, `meta`,
    /// `hook`, `edited`, `task`, `attachment`), of user message (`command`, `queued`), or of
    /// thinking (`redacted`)
    pub kind: Option<String>,
    pub text: String,
    /// how long the text was, when it was cut
    pub cut: Option<usize>,
    pub time: Option<String>,
    /// the folder Claude was in, for the paths it mentions
    pub cwd: Option<String>,
    /// a tool call's (and its result's) tool and id
    pub tool: Option<String>,
    pub tool_id: Option<String>,
    /// a tool call's input (as JSON), or a note's details
    pub detail: Option<String>,
    /// a tool result's diff (for edits), unified
    pub diff: Option<String>,
    /// a failed tool call's result
    pub error: bool,
    /// the sub agent a tool call started (its conversation: `agent_path`)
    pub agent: Option<String>,
    /// the file it is about (a file tool's, or an edit outside Claude Code)
    pub file: Option<String>,
    pub images: Vec<Image>,
    /// where its line starts in the transcript (to read it whole: `entry`)
    pub offset: u64,
}

impl Message {
    pub fn to_json(&self) -> Value {
        let mut value =
            json!({"id": self.id, "role": self.role, "text": self.text, "offset": self.offset});
        let object = value.as_object_mut().expect("an object");
        let mut put = |key: &str, v: Value| {
            if !v.is_null() {
                object.insert(key.to_owned(), v);
            }
        };
        put("kind", json!(self.kind));
        put("cut", json!(self.cut));
        put("time", json!(self.time));
        put("tool", json!(self.tool));
        put("tool_id", json!(self.tool_id));
        put("detail", json!(self.detail));
        put("diff", json!(self.diff));
        put("agent", json!(self.agent));
        if self.error {
            put("error", json!(true));
        }
        if !self.images.is_empty() {
            let images: Vec<Value> = self
                .images
                .iter()
                .map(|i| {
                    let mut image = json!({"media_type": i.media_type, "size": i.size});
                    if let Some(data) = &i.data {
                        image["data"] = json!(data);
                    }
                    image
                })
                .collect();
            put("images", json!(images));
        }
        value
    }
}

/// The transcript of a sub agent of the session whose transcript is `transcript`.
pub fn agent_path(transcript: &Path, agent: &str) -> Result<PathBuf> {
    if agent.is_empty()
        || !agent
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("invalid agent id");
    }
    let path = transcript
        .with_extension("")
        .join("subagents")
        .join(format!("agent-{}.jsonl", agent));
    if !path.is_file() {
        bail!("no transcript for that sub agent");
    }
    Ok(path)
}

pub fn read(path: &Path, range: Range, limits: Limits) -> Result<Piece> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        // (Claude Code writes the transcript once something is said: until then it is empty)
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Piece {
                messages: vec![],
                start: 0,
                end: 0,
                size: 0,
                more: false,
            })
        },
        Err(e) => {
            return Err(e).with_context(|| format!("cannot open the transcript {}", path.display()))
        },
    };
    let size = file.metadata()?.len();
    let (mut start, end) = match range {
        Range::Last => (size.saturating_sub(MAX_CHUNK), size),
        Range::Before(before) => {
            let before = before.min(size);
            (before.saturating_sub(MAX_CHUNK), before)
        },
        Range::After(after) => {
            let after = after.min(size);
            (after, (after + MAX_CHUNK).min(size))
        },
    };
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = vec![0u8; (end - start) as usize];
    file.read_exact(&mut bytes)?;
    // whole lines only: from the first one that starts in the piece (reading forward starts at
    // one: the last piece's end), to the last one that ends in it
    let mut from = 0;
    if start > 0 && !matches!(range, Range::After(_)) {
        from = bytes
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |newline| newline + 1);
    }
    let mut to = bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(from, |newline| (newline + 1).max(from));
    // (a single line longer than a piece - eg. with big images - is passed over, not stuck on)
    if to == from && matches!(range, Range::After(_)) && end - start == MAX_CHUNK {
        to = bytes.len();
    }
    let messages = parse(&bytes[from..to], start + from as u64, limits);
    let more = matches!(range, Range::After(_)) && end < size;
    start += from as u64;
    let end = start + (to - from) as u64;
    Ok(Piece {
        messages,
        start,
        end,
        size,
        more,
    })
}

/// The messages of the line at `offset`, whole, images and all.
pub fn entry(path: &Path, offset: u64) -> Result<Vec<Message>> {
    let mut file = File::open(path)
        .with_context(|| format!("cannot open the transcript {}", path.display()))?;
    file.seek(SeekFrom::Start(offset))?;
    let mut line = vec![];
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if let Some(newline) = buffer[..n].iter().position(|&b| b == b'\n') {
            line.extend_from_slice(&buffer[..newline]);
            break;
        }
        line.extend_from_slice(&buffer[..n]);
        if line.len() > MAX_ENTRY {
            bail!("that entry is too big");
        }
    }
    Ok(parse(&line, offset, Limits::FULL))
}

/// The messages of whole transcript lines, the first of which starts at `offset`.
pub fn parse(bytes: &[u8], offset: u64, limits: Limits) -> Vec<Message> {
    let mut messages = vec![];
    let mut at = offset;
    for line in bytes.split(|&b| b == b'\n') {
        let line_offset = at;
        at += line.len() as u64 + 1;
        // (the many entries that are not about the conversation start with their type)
        if line.is_empty()
            || (line.starts_with(br#"{"type":""#)
                && !line.starts_with(br#"{"type":"user""#)
                && !line.starts_with(br#"{"type":"assistant""#)
                && !line.starts_with(br#"{"type":"attachment""#))
        {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        messages.extend(messages_of(&entry, line_offset, limits));
    }
    messages
}

/// Builds the messages of one entry.
struct Entry<'a> {
    entry: &'a Value,
    offset: u64,
    limits: Limits,
    found: Vec<Message>,
}

impl Entry<'_> {
    fn push(
        &mut self,
        role: &'static str,
        kind: Option<&str>,
        text: &str,
        max: usize,
    ) -> &mut Message {
        let id = self.entry["uuid"].as_str().unwrap_or("");
        let n = self.found.len();
        let (text, cut) = clip(text, max);
        self.found.push(Message {
            id: if n == 0 {
                id.to_owned()
            } else {
                format!("{}.{}", id, n)
            },
            role,
            kind: kind.map(str::to_owned),
            text,
            cut,
            time: self.entry["timestamp"].as_str().map(str::to_owned),
            cwd: self.entry["cwd"].as_str().map(str::to_owned),
            offset: self.offset,
            ..Message::default()
        });
        self.found.last_mut().expect("just pushed")
    }

    fn image(&self, block: &Value) -> Option<Image> {
        let source = &block["source"];
        let data = source["data"].as_str()?;
        Some(Image {
            media_type: source["media_type"]
                .as_str()
                .unwrap_or("image/png")
                .to_owned(),
            size: data.len(),
            data: self.limits.images.then(|| data.to_owned()),
        })
    }
}

fn messages_of(entry: &Value, offset: u64, limits: Limits) -> Vec<Message> {
    let mut e = Entry {
        entry,
        offset,
        limits,
        found: vec![],
    };
    let kind = entry["type"].as_str().unwrap_or("");
    if kind == "attachment" {
        attachment(&mut e);
        return e.found;
    }
    if !matches!(kind, "user" | "assistant") {
        return vec![];
    }
    if entry["isCompactSummary"] == true {
        let summary = texts_of(&entry["message"]["content"]).join("\n");
        let note = e.push(
            "note",
            Some("compacted"),
            "The conversation was compacted",
            limits.note,
        );
        note.detail = Some(clip(&summary, limits.text).0);
        return e.found;
    }
    let meta = entry["isMeta"] == true;
    if meta && !limits.everything {
        return vec![];
    }
    let content = &entry["message"]["content"];
    if kind == "user" {
        user(&mut e, content, meta);
    } else {
        assistant(&mut e, content);
    }
    e.found
}

fn texts_of(content: &Value) -> Vec<&str> {
    match content {
        Value::String(text) => vec![text.as_str()],
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect(),
        _ => vec![],
    }
}

fn user(e: &mut Entry, content: &Value, meta: bool) {
    let limits = e.limits;
    let blocks: Vec<Value> = match content {
        Value::String(text) => vec![json!({"type": "text", "text": text})],
        Value::Array(blocks) => blocks.clone(),
        _ => vec![],
    };
    // (the message images go with: the prompt, or one made for them)
    let mut prompt: Option<usize> = None;
    for block in &blocks {
        match block["type"].as_str() {
            Some("text") => {
                let text = block["text"].as_str().unwrap_or("");
                if meta {
                    if !text.trim().is_empty() {
                        e.push("note", Some("meta"), text.trim(), limits.note);
                    }
                    continue;
                }
                for reminder in tags(text, "system-reminder") {
                    if limits.everything {
                        e.push("note", Some("reminder"), &reminder, limits.note);
                    }
                }
                let text = without_tag(text, "system-reminder");
                if let Some((role, kind, text)) = user_text(&text, limits) {
                    if role == "user" {
                        prompt.get_or_insert(e.found.len());
                    }
                    e.push(
                        role,
                        kind,
                        &text,
                        if role == "user" {
                            limits.text
                        } else {
                            limits.note
                        },
                    );
                }
            },
            Some("image") => {
                let Some(image) = e.image(block) else {
                    continue;
                };
                let index = match prompt {
                    Some(index) => index,
                    None => {
                        let index = e.found.len();
                        e.push("user", None, "", limits.text);
                        prompt = Some(index);
                        index
                    },
                };
                e.found[index].images.push(image);
            },
            Some("tool_result") => tool_result(e, block),
            _ => {},
        }
    }
}

fn tool_result(e: &mut Entry, block: &Value) {
    let limits = e.limits;
    let content = &block["content"];
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| match p["type"].as_str() {
                Some("text") => p["text"].as_str().map(str::to_owned),
                Some("tool_reference") => p["tool_name"]
                    .as_str()
                    .map(|name| format!("(the {} tool)", name)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    let images: Vec<Image> = content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["type"] == "image")
        .filter_map(|p| e.image(p))
        .collect();
    let structured = &e.entry["toolUseResult"];
    let diff = structured["structuredPatch"]
        .as_array()
        .map(|hunks| unified(hunks))
        .filter(|d| !d.is_empty());
    let agent = structured["agentId"].as_str().map(str::to_owned);
    let result = e.push("result", None, text.trim_end(), limits.result);
    result.tool_id = block["tool_use_id"].as_str().map(str::to_owned);
    result.error = block["is_error"] == true;
    result.diff = diff.map(|d| clip(&d, limits.result * 2).0);
    result.agent = agent;
    result.images = images;
}

/// Claude Code's structured patch, as a unified diff.
fn unified(hunks: &[Value]) -> String {
    let mut out = String::new();
    for hunk in hunks {
        let n = |key: &str| hunk[key].as_u64().unwrap_or(0);
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            n("oldStart"),
            n("oldLines"),
            n("newStart"),
            n("newLines")
        ));
        for line in hunk["lines"].as_array().into_iter().flatten() {
            out.push_str(line.as_str().unwrap_or(""));
            out.push('\n');
        }
    }
    out
}

fn assistant(e: &mut Entry, content: &Value) {
    let limits = e.limits;
    for block in content.as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => {
                let text = block["text"].as_str().unwrap_or("").trim();
                if !text.is_empty() {
                    e.push("assistant", None, text, limits.text);
                }
            },
            Some("thinking") => {
                let text = block["thinking"].as_str().unwrap_or("").trim();
                // (most thinking is kept only encrypted: nothing to show, but that it happened)
                if !text.is_empty() || limits.everything {
                    e.push("thinking", None, text, limits.text);
                }
            },
            Some("redacted_thinking") if limits.everything => {
                e.push("thinking", Some("redacted"), "", limits.text);
            },
            Some("tool_use") | Some("server_tool_use") => {
                let name = block["name"].as_str().unwrap_or("tool").to_owned();
                let input = &block["input"];
                let summary = tool_summary(&name, input);
                let detail = serde_json::to_string_pretty(input).unwrap_or_default();
                let tool = e.push("tool", None, &summary, limits.text);
                tool.file = ["file_path", "notebook_path"]
                    .iter()
                    .find_map(|key| input[*key].as_str())
                    .filter(|_| {
                        matches!(
                            name.as_str(),
                            "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit"
                        )
                    })
                    .map(str::to_owned);
                // (a question's input is what a device shows to answer it: whole)
                let most = if name == "AskUserQuestion" {
                    limits.text
                } else {
                    limits.result
                };
                tool.detail = Some(clip(&detail, most).0);
                tool.tool_id = block["id"].as_str().map(str::to_owned);
                tool.tool = Some(name);
            },
            _ => {},
        }
    }
}

/// The attachments Claude Code adds to the context: those it shows, or (with `everything`) all.
fn attachment(e: &mut Entry) {
    let limits = e.limits;
    let attachment = &e.entry["attachment"];
    let kind = attachment["type"].as_str().unwrap_or("");
    let field = |key: &str| {
        attachment[key]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    match kind {
        "queued_command" => {
            if let Some(prompt) = field("prompt") {
                e.push("user", Some("queued"), prompt, limits.text);
            }
        },
        "edited_text_file" => {
            let file = field("filename").unwrap_or("a file").to_owned();
            let snippet = field("snippet").map(|s| clip(s, limits.result).0);
            let note = e.push(
                "note",
                Some("edited"),
                &format!("Edited outside Claude Code: {}", file),
                limits.note,
            );
            note.detail = snippet;
            note.file = Some(file);
        },
        "hook_system_message"
        | "hook_blocking_error"
        | "hook_error_during_execution"
        | "hook_stopped_continuation" => {
            let text = field("content")
                .or_else(|| field("blockingError"))
                .or_else(|| field("stderr"))
                .unwrap_or(kind);
            let hook = field("hookName").map_or(String::new(), |name| format!("{}: ", name));
            let text = format!("{}{}", hook, text);
            e.push("note", Some("hook"), &text, limits.note);
        },
        _ if limits.everything => {
            // (whatever it says first, if anything)
            let text = [
                "content",
                "prompt",
                "snippet",
                "filename",
                "path",
                "displayPath",
                "message",
            ]
            .iter()
            .find_map(|key| match &attachment[*key] {
                Value::String(text) => Some(text.trim().to_owned()),
                Value::Object(inner) => inner
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                _ => None,
            })
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| serde_json::to_string_pretty(attachment).unwrap_or_default());
            let detail = clip(&text, limits.note).0;
            let label = kind.replace('_', " ");
            let note = e.push("note", Some("attachment"), &label, limits.note);
            note.detail = Some(detail);
        },
        _ => {},
    }
}

/// What a user entry's text shows as: a prompt, or a note (slash commands' and shell commands'
/// output, interruptions, task notifications); `None` for nothing to show.
fn user_text(text: &str, limits: Limits) -> Option<(&'static str, Option<&'static str>, String)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with("[Request interrupted") {
        return Some(("note", Some("interrupted"), "Interrupted".to_owned()));
    }
    if let Some(name) = tag(text, "command-name") {
        let args = tag(text, "command-args").unwrap_or_default();
        let command = if name.starts_with('/') {
            name
        } else {
            format!("/{}", name)
        };
        return Some((
            "user",
            Some("command"),
            format!("{} {}", command, args).trim().to_owned(),
        ));
    }
    if let Some(command) = tag(text, "bash-input") {
        return Some(("user", Some("command"), format!("! {}", command)));
    }
    for output in [
        "bash-stdout",
        "bash-stderr",
        "local-command-stdout",
        "local-command-stderr",
    ] {
        if let Some(out) = tag(text, output) {
            let out = out.trim();
            return (!out.is_empty()).then(|| ("note", Some("output"), out.to_owned()));
        }
    }
    if let Some(notification) = tag(text, "task-notification") {
        let summary = tag(&notification, "summary").unwrap_or(notification);
        return Some(("note", Some("task"), summary));
    }
    if text.starts_with('<') {
        // (another of Claude Code's own: shown only with `everything`)
        return limits
            .everything
            .then(|| ("note", Some("meta"), text.to_owned()));
    }
    Some(("user", None, text.to_owned()))
}

/// The text inside the first `<name>...</name>`, if there is one.
fn tag(text: &str, name: &str) -> Option<String> {
    tags(text, name).into_iter().next()
}

/// The texts inside each `<name>...</name>`.
fn tags(text: &str, name: &str) -> Vec<String> {
    let open = format!("<{}>", name);
    let close = format!("</{}>", name);
    let mut found = vec![];
    let mut rest = text;
    while let Some(from) = rest.find(&open) {
        let inner = &rest[from + open.len()..];
        match inner.find(&close) {
            Some(to) => {
                found.push(inner[..to].trim().to_owned());
                rest = &inner[to + close.len()..];
            },
            None => {
                found.push(inner.trim().to_owned());
                break;
            },
        }
    }
    found
}

/// The text with every `<name>...</name>` taken out.
fn without_tag(text: &str, name: &str) -> String {
    let open = format!("<{}>", name);
    let close = format!("</{}>", name);
    let mut out = String::new();
    let mut rest = text;
    while let Some(from) = rest.find(&open) {
        out.push_str(&rest[..from]);
        match rest[from..].find(&close) {
            Some(to) => rest = &rest[from + to + close.len()..],
            None => {
                rest = "";
                break;
            },
        }
    }
    out.push_str(rest);
    out
}

/// A tool call in a line, as Claude Code sums it up: `Bash(cargo test)`, `Edit(src/main.rs)`.
fn tool_summary(name: &str, input: &Value) -> String {
    let field = |key: &str| input[key].as_str().map(str::trim).filter(|v| !v.is_empty());
    let detail = match name {
        "Bash" => field("description").or_else(|| field("command")),
        "Read" | "Write" | "Edit" | "MultiEdit" => field("file_path"),
        "NotebookEdit" => field("notebook_path"),
        "Grep" | "Glob" => field("pattern"),
        "WebFetch" => field("url"),
        "WebSearch" => field("query"),
        "Agent" | "Task" => field("description"),
        "TodoWrite" => Some("updated the to-do list"),
        _ => None,
    }
    .map(str::to_owned)
    .or_else(|| {
        // (the first text it was given)
        input
            .as_object()?
            .values()
            .find_map(|v| v.as_str().map(str::to_owned))
    })
    .unwrap_or_default();
    let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    if detail.is_empty() {
        name.to_owned()
    } else {
        format!("{}({})", name, clip(&detail, MAX_SUMMARY).0)
    }
}

/// At most `max` bytes of the text (on a character boundary), and its length when it was cut.
fn clip(text: &str, max: usize) -> (String, Option<usize>) {
    if text.len() <= max {
        return (text.to_owned(), None);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}…", &text[..end]), Some(text.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRANSCRIPT: &str = concat!(
        r#"{"type":"ai-title","aiTitle":"Fix it"}"#,
        "\n",
        r#"{"parentUuid":null,"isSidechain":false,"type":"user","message":{"role":"user","content":"fix the bug in src/a.rs"},"uuid":"u1","timestamp":"2026-11-24T02:44:42.302Z","cwd":"/work"}"#,
        "\n",
        r#"{"parentUuid":"u1","isSidechain":false,"type":"assistant","message":{"id":"m1","content":[{"type":"thinking","thinking":"","signature":"x"}]},"uuid":"a0"}"#,
        "\n",
        r#"{"parentUuid":"u1","isSidechain":false,"type":"assistant","message":{"id":"m1","content":[{"type":"thinking","thinking":"Where is it?"}]},"uuid":"a00"}"#,
        "\n",
        r#"{"parentUuid":"u1","isSidechain":false,"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"Looking at `src/a.rs`."}]},"uuid":"a1","cwd":"/work"}"#,
        "\n",
        r#"{"parentUuid":"a1","isSidechain":false,"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"/work/src/a.rs","old_string":"x","new_string":"y"}}]},"uuid":"a2"}"#,
        "\n",
        r#"{"parentUuid":"a2","isSidechain":false,"type":"user","message":{"role":"user","content":[{"tool_use_id":"t1","type":"tool_result","content":"The file was updated"}]},"uuid":"r1","toolUseResult":{"structuredPatch":[{"oldStart":3,"oldLines":1,"newStart":3,"newLines":1,"lines":["-x","+y"]}]}}"#,
        "\n",
        r#"{"parentUuid":"a2","isSidechain":false,"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Agent","input":{"description":"Look around","prompt":"go"}}]},"uuid":"a3"}"#,
        "\n",
        r#"{"parentUuid":"a3","isSidechain":false,"type":"user","message":{"content":[{"tool_use_id":"t2","type":"tool_result","is_error":true,"content":[{"type":"text","text":"failed"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0K"}}]}]},"uuid":"r2","toolUseResult":{"agentId":"abc123"}}"#,
        "\n",
        r#"{"parentUuid":"a2","isSidechain":false,"type":"user","isMeta":true,"message":{"content":"<local-command-caveat>x</local-command-caveat>"},"uuid":"m2"}"#,
        "\n",
        r#"{"parentUuid":"a2","isSidechain":false,"type":"user","message":{"content":"<command-name>/model</command-name>\n<command-args>opus</command-args>"},"uuid":"c1"}"#,
        "\n",
        r#"{"parentUuid":"a2","isSidechain":false,"type":"user","message":{"content":"<local-command-stdout>Set model to opus</local-command-stdout>"},"uuid":"c2"}"#,
        "\n",
        r#"{"parentUuid":"a2","isSidechain":false,"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]},"uuid":"i1"}"#,
        "\n",
        r#"{"parentUuid":"a2","isSidechain":false,"type":"user","message":{"content":[{"type":"text","text":"thanks, see this<system-reminder>be nice</system-reminder>"},{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"/9j/4AAQ"}}]},"uuid":"u2"}"#,
        "\n",
        r#"{"parentUuid":"u2","isSidechain":false,"type":"attachment","attachment":{"type":"edited_text_file","filename":"/work/b.rs","snippet":"1\tfn b()"},"uuid":"at1"}"#,
        "\n",
        r#"{"parentUuid":"u2","isSidechain":false,"type":"attachment","attachment":{"type":"date","content":"Today is Monday"},"uuid":"at2"}"#,
        "\n",
    );

    fn shown(messages: &[Message]) -> Vec<(&str, &str)> {
        messages.iter().map(|m| (m.role, m.text.as_str())).collect()
    }

    #[test]
    fn the_conversation_comes_through() {
        let messages = parse(TRANSCRIPT.as_bytes(), 0, Limits::BRIEF);
        assert_eq!(
            shown(&messages),
            [
                ("user", "fix the bug in src/a.rs"),
                ("thinking", "Where is it?"),
                ("assistant", "Looking at `src/a.rs`."),
                ("tool", "Edit(/work/src/a.rs)"),
                ("result", "The file was updated"),
                ("tool", "Agent(Look around)"),
                ("result", "failed"),
                ("user", "/model opus"),
                ("note", "Set model to opus"),
                ("note", "Interrupted"),
                ("user", "thanks, see this"),
                ("note", "Edited outside Claude Code: /work/b.rs"),
            ]
        );
        let at = |text: &str| messages.iter().find(|m| m.text == text).unwrap();
        assert_eq!(
            at("fix the bug in src/a.rs").time.as_deref(),
            Some("2026-11-24T02:44:42.302Z")
        );
        let edit = at("Edit(/work/src/a.rs)");
        assert_eq!(
            (edit.tool.as_deref(), edit.tool_id.as_deref()),
            (Some("Edit"), Some("t1"))
        );
        assert_eq!(edit.file.as_deref(), Some("/work/src/a.rs"));
        assert!(edit
            .detail
            .as_deref()
            .unwrap()
            .contains("\"old_string\": \"x\""));
        let result = at("The file was updated");
        assert_eq!(result.tool_id.as_deref(), Some("t1"));
        assert_eq!(result.diff.as_deref(), Some("@@ -3,1 +3,1 @@\n-x\n+y\n"));
        let failed = at("failed");
        assert!(failed.error);
        assert_eq!(failed.agent.as_deref(), Some("abc123"));
        assert_eq!(
            failed.images,
            [Image {
                media_type: "image/png".into(),
                size: 8,
                data: None
            }]
        );
        assert_eq!(at("thanks, see this").images.len(), 1);
        assert_eq!(at("/model opus").kind.as_deref(), Some("command"));
        // each message knows its line, to be read whole
        let offset = TRANSCRIPT.find(r#"{"parentUuid":"a3""#).unwrap() as u64;
        assert_eq!(failed.offset, offset);
    }

    #[test]
    fn everything_has_what_claude_code_hides() {
        let messages = parse(TRANSCRIPT.as_bytes(), 0, Limits::brief(true));
        let kinds: Vec<(&str, Option<&str>)> = messages
            .iter()
            .map(|m| (m.role, m.kind.as_deref()))
            .collect();
        assert!(kinds.contains(&("note", Some("meta"))));
        assert!(kinds.contains(&("note", Some("reminder"))));
        assert!(kinds.contains(&("note", Some("attachment"))));
        // the empty thinking too
        assert_eq!(messages.iter().filter(|m| m.role == "thinking").count(), 2);
        let date = messages.iter().find(|m| m.text == "date").unwrap();
        assert_eq!(date.detail.as_deref(), Some("Today is Monday"));
    }

    #[test]
    fn long_texts_are_cut_and_entries_read_whole() {
        let dir = std::env::temp_dir().join(format!("zellij-remote-entry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let long = "x".repeat(10_000);
        let line = format!(
            r#"{{"type":"user","message":{{"content":[{{"tool_use_id":"t","type":"tool_result","content":[{{"type":"text","text":"{}"}},{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"QUJD"}}}}]}}]}},"uuid":"r"}}"#,
            long
        );
        std::fs::write(&path, format!("{}{}\n", TRANSCRIPT, line)).unwrap();
        let last = read(&path, Range::Last, Limits::BRIEF).unwrap();
        let result = last.messages.last().unwrap();
        assert_eq!(result.cut, Some(10_000));
        assert!(result.text.len() < 3000);
        assert_eq!(result.images[0].data, None);
        let whole = entry(&path, result.offset).unwrap();
        assert_eq!(whole[0].text, long);
        assert_eq!(whole[0].cut, None);
        assert_eq!(whole[0].images[0].data.as_deref(), Some("QUJD"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn it_is_read_in_pieces_of_whole_lines() {
        let dir =
            std::env::temp_dir().join(format!("zellij-remote-transcript-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let count = parse(TRANSCRIPT.as_bytes(), 0, Limits::BRIEF).len();
        // a line still being written at the end
        let partial = r#"{"type":"user","message":{"content":"half"#;
        std::fs::write(&path, format!("{}{}", TRANSCRIPT, partial)).unwrap();
        let last = read(&path, Range::Last, Limits::BRIEF).unwrap();
        assert_eq!(last.messages.len(), count);
        assert_eq!((last.start, last.end), (0, TRANSCRIPT.len() as u64));
        assert!(!last.more);
        // nothing new until the line is done
        assert!(read(&path, Range::After(last.end), Limits::BRIEF)
            .unwrap()
            .messages
            .is_empty());
        let rest = r#"","role":"user"},"uuid":"u3"}"#;
        std::fs::write(&path, format!("{}{}{}\n", TRANSCRIPT, partial, rest)).unwrap();
        let after = read(&path, Range::After(last.end), Limits::BRIEF).unwrap();
        assert_eq!(shown(&after.messages), [("user", "half")]);
        assert_eq!(after.messages[0].offset, last.end);
        // backwards
        let before = read(&path, Range::Before(TRANSCRIPT.len() as u64), Limits::BRIEF).unwrap();
        assert_eq!((before.messages.len(), before.start), (count, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_transcript_not_written_yet_is_empty() {
        let path = std::env::temp_dir().join("zellij-remote-no-such-transcript.jsonl");
        let piece = read(&path, Range::Last, Limits::BRIEF).unwrap();
        assert!(piece.messages.is_empty());
        assert_eq!(
            (piece.start, piece.end, piece.size, piece.more),
            (0, 0, 0, false)
        );
    }

    #[test]
    fn sub_agents_are_found_next_to_the_transcript() {
        let dir = std::env::temp_dir().join(format!("zellij-remote-agents-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("s1/subagents")).unwrap();
        std::fs::write(dir.join("s1/subagents/agent-abc123.jsonl"), "").unwrap();
        let transcript = dir.join("s1.jsonl");
        assert_eq!(
            agent_path(&transcript, "abc123").unwrap(),
            dir.join("s1/subagents/agent-abc123.jsonl")
        );
        assert!(agent_path(&transcript, "../x").is_err());
        assert!(agent_path(&transcript, "nope").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tools_are_summed_up() {
        assert_eq!(
            tool_summary(
                "Bash",
                &json!({"command": "ls -la", "description": "List files"})
            ),
            "Bash(List files)"
        );
        assert_eq!(
            tool_summary("Grep", &json!({"pattern": "fn main"})),
            "Grep(fn main)"
        );
        assert_eq!(tool_summary("Mystery", &json!({"x": 1})), "Mystery");
        assert_eq!(
            tool_summary("mcp__x__y", &json!({"q": "hello\n  world"})),
            "mcp__x__y(hello world)"
        );
    }
}
