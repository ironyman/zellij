# Agent providers: Antigravity (`agy`) and OpenCode support, built so more agents can follow

Status: design, not implemented. Date: 2026-12-14.

## Goal

Make every AI feature work with Antigravity CLI (`agy`). Today these features are written for
Claude Code, and some also handle Codex. Adding the next agent should mean writing one
description of it plus the adapters that apply, not editing the ~40 matches and lists spread
over the server, palette, bars, bridge and mobile app.

Also in scope:

1. An **agent panes** list, opened from the AI meter's right-click menu ("Agent panes"; left
   clicking the meter opens the Agent status page). It shows the status each agent
   reports over OSC, is sorted by when each pane last finished, can be grouped by folder, and
   shows each pane's folder.
2. A setting that picks **which agent's usage** the `ai` / `ai7` meters show. It defaults to
   Claude and can be changed from the AI menu. Each meter shows only the limit windows the
   chosen agent actually reports.

## Facts this design rests on (checked on this machine)

### Every agent we ship already reports its status over OSC 7501

This is the protocol `zellij-server/src/attention/program_status.rs` parses. Each agent asks
first (`ESC ] 7501 ; ?`) and only reports once the terminal answers. Captured from a pty that
answers the query:

| Agent | `app=` | Seen (msg decoded) |
|---|---|---|
| Claude Code | `claude-code` | `working`, then `working` "Writing probe.txt", then `done` · `blocked:kind=question` "answer: Which color do you like, red or blue? (Red · Blue)" · `blocked:kind=permission` "trust this folder" · Esc while blocked goes to `idle`, with no `done` |
| agy | `antigravity` | `idle`, then `working` "Reply With Just Hi", then `done` "hi" (the reply itself) · `blocked:kind=permission` "Approve Bash: echo hello" / "Trust this folder?" · `blocked:kind=auth` "Sign in required" · `OSC 9;4` progress |
| OpenCode | `opencode` | `idle`, then `working`, plus a child record `id=ses_…:title="New session …"` (**the session id**), then `clear:id=ses_…`, then `idle`. **No `done`**: a turn ends with working going to idle |

So for each agent pane we can tell, without hooks:

- that it is an agent pane and which agent;
- whether it is working, waiting on you (and why: permission, question with its options, or
  sign-in), done or idle;
- a short description of the current action, or agy's reply.

When a turn ends: Claude and agy send `done`, while OpenCode goes from working to idle. Going
from working or blocked to idle **without** a `done` means the turn was interrupted.

Only OpenCode says which conversation the pane is running.

So we know each pane's agent and state, including "waiting for permission", **without hooks**.
That also covers agy, which has no permission hook. Hooks still add what OSC can't: conversation
id, transcript path, the prompt, the title, and why a turn stopped.

The `app` values are not our agent keys (`claude-code` vs `claude`), so each agent's
description lists the `app` names it reports.

Note: `grid.rs` drops `OSC 9;4` (ConEmu progress) as a ConEmu sub-command. Turning it into a
progress value is a small optional addition. 7501 already carries `progress=`.

### agy hooks

Format: `~/.gemini/config/hooks.json` (global; per workspace it's `.agents/hooks.json`).

- It is a JSON object of named hooks, so we can own one key, `"zellij"`, and install or remove
  it without touching anyone else's hooks.
- Events: `SessionStart`, `PreToolUse` / `PostToolUse` (matcher `"*"`), `PreInvocation`,
  `PostInvocation`, `Stop`. There is no notification, permission or session-end event.
- stdin is camelCase JSON: `conversationId`, `transcriptPath`, `cwd`, `modelName`,
  `lastUserInput`, `hookEventName`.
  - `PreInvocation` adds `invocationNum`; `0` means a new user turn.
  - `Stop` adds `terminationReason`: `NO_TOOL_CALL` | `USER_CANCELED` | `ERROR` | `MAX_*` …
- **Differences from Claude** that the hook binary must handle:
  - Hooks run **synchronously** and block the agent loop. The default timeout is 30 s.
  - stdout must be a **JSON object**. Anything else is logged as an error (it fails open).
  - Commands run through `cmd /c` on Windows.

### agy data

All under `~/.gemini/antigravity-cli/`.

- **Transcript:** `brain/<id>/.system_generated/logs/transcript_full.jsonl` (also
  `transcript.jsonl`). Each line has `step_index`, `source` (`USER_EXPLICIT` | `MODEL` …),
  `type` (`USER_INPUT` | `PLANNER_RESPONSE` …), `status`, `created_at`, `content`, `model`,
  `input_tokens`, `cache_read_tokens`, `output_tokens`.
  - User text is wrapped in `<USER_REQUEST>…</USER_REQUEST>` followed by `<ADDITIONAL_METADATA>`
    and `<USER_SETTINGS_CHANGE>` blocks, which must be stripped.
  - Tool-step shapes are still to be captured from a longer conversation.
- **Index:** `cache/conversation_metadata.json` gives each id's `Title`, `Preview`, `NumSteps`,
  `UpdatedAt`, `WorkspaceURIs`, `Archived` and `Pinned`.
  - `conversation_summaries.db` has the same data in SQLite (with FTS5). We read the JSON so
    we don't need SQLite.
  - `annotations/<id>.pbtxt` holds `title:"…"`.
- **Resume:** `agy --conversation <id>` (`-r`). There is no fork flag.
- **Usage:** `agy usage` prints one tab-separated row per limit window:
  `Gemini Models	Weekly Limit Remaining	99%	2026-12-21T23:54:39Z`. It shows **remaining**
  percent; the meter shows used = 100 − remaining. Depending on the account there may or may
  not be a 5-hour row.
- **Pricing:** none published in the data. Cost shows "-", as it already does for `gemini-*`.

### OpenCode data

- **Database:** `~/.local/share/opencode/opencode.db` (SQLite, 750 MB here). It is partway
  through a schema change: `session` + `message` + `part`, and `session_v2` +
  `session_message` + `session_part`, are both in use.
  - Session rows carry `title`, `directory`, `parent_id`, `time_archived`, and `tokens_*` +
    `cost` totals.
  - `message.data` is JSON with `role`, `modelID`, `tokens{input,output,reasoning,cache{read,write}}`
    and **`cost`**, so OpenCode needs no pricing table.
  - The same file holds `account` / `credential` tables with tokens. We open it read-only and
    query only the session and message tables.
- **CLI:** `opencode session list --format json` (current project only),
  `opencode session export <id>` (JSON). Resume: `opencode --session <id>`.
- **Hooks:** none in the Claude sense. OpenCode has JS plugins (`~/.config/opencode`,
  `@opencode-ai/plugin`) that get its events. Because OSC already gives OpenCode's session id
  and state, it doesn't need one.
- **Usage limits:** none for its free models; `opencode stats` gives totals.

### Claude without hooks

`~/.claude/sessions/<pid>.json` exists on Windows too. It holds `pid` (Claude's process),
`sessionId`, `cwd`, `status` (`busy` / `waiting`) and `updatedAt`. The server knows each pane's
process, so finding the Claude process under the pane and reading this file gives the pane's
conversation and transcript, with no hook.

## OSC 7501 vs hooks: what each feature needs

| Feature | From OSC 7501 (+ files) | Still needs a hook? |
|---|---|---|
| Agent panes list: state, why it waits, done recency | All agents | No |
| Tab blink when an agent finishes (`MarkPaneAttention`) | The server sets it on `done`, or on OpenCode's working → idle | No: the Claude hook's action is no longer needed |
| "Finished" / "needs input" notifications for agents in panes | `done` / `blocked` + `msg`; title from the pane, OpenCode's OSC title, or the session file | No |
| Interrupted | working/blocked → idle without `done` | No: replaces Claude's transcript scan for panes |
| AI tasks: done / failed | Tasks run in panes: `done` / `error` / idle | No, **for every agent**; today only Claude reports, through hooks injected with `--settings` |
| Remote: question card | `kind=question` + "question (A · B)" as text | Simple questions no; multi-question and multiSelect read the transcript, which needs the link below |
| Pane ↔ conversation link (Agents "go to pane", Remote chat, typing into the pane, session titles) | OpenCode: OSC `id=`. Claude: the session file via the pane's process | **agy: yes** (or guess by folder from `cache/last_conversations.json`, which fails with two in one folder) |
| Prompt text and current tool | Not in OSC; `msg` gives a short description. The transcript has both once linked | Only for agy (through the link) |
| End reasons (`clear`, `logout`), API errors (`StopFailure`) | `error` state is in the protocol (not seen yet); end = pane closed / `clear` | Only to keep Claude's exact reasons. Minor |
| Sessions **outside** Zellij (eg. a VS Code terminal) | Not visible to OSC. History and Claude's live status come from files | Yes, for notifications about them (`ai_notifications "all"`) |

**Conclusion:**

- State, attention, notifications for panes, interruptions and AI task status all move to
  OSC 7501. They then work the same for every agent that reports it, with no per-agent code.
- The hook stays **optional**. It is needed only for:
  - agy's pane ↔ conversation link;
  - notifications about sessions running outside Zellij;
  - Claude's exact end reasons.
- So "Track AI agent sessions" offers hooks for Claude (outside-Zellij notifications) and agy
  (the link); OpenCode needs none.

## Design

### 1. One registry: `zellij_utils::agents`

This replaces `zellij_utils::ai_agents::AiAgent`. It is plain data, so plugins (wasm), the
server, the CLI and the bridge all share it.

```rust
pub struct AgentSpec {
    pub key: &'static str,            // "antigravity": the NewAgentTab name and the index/protocol key
    pub label: &'static str,          // "Antigravity"
    pub program: &'static str,        // "agy"
    pub aliases: &'static [&'static str],       // ["agy"]: also accepted as a key
    pub osc_apps: &'static [&'static str],      // ["antigravity"]: OSC 7501 app= values
    pub process_names: &'static [&'static str], // ["agy"]: for the process-gone check
    pub install_dirs: &'static [KnownFolder],   // moved from ai_agents::known_folders
    pub home: HomeDir,                // env override + default, eg. (None, "~/.gemini/antigravity-cli")
    pub prompt_template: &'static str,          // "agy -i {prompt}" (AI tasks)
    pub resume: Option<&'static str>,           // "agy --conversation {id}"
    pub resume_fork: Option<&'static str>,      // None: the UI hides "fork"
    pub capabilities: Capabilities,   // hooks, history, usage, chat, archive: what's implemented
}

pub const AGENTS: &[AgentSpec] = &[CLAUDE, CODEX, OPENCODE, ANTIGRAVITY];
pub fn by_key(key: &str) -> Option<&'static AgentSpec>;   // key or alias, case-insensitive
pub fn by_osc_app(app: &str) -> Option<&'static AgentSpec>;
```

Behaviour that does I/O lives next to the code that already does it. It sits behind small
traits, with one implementation per agent, and is looked up by `key`. Each feature lists
**only the agents that implement it**, so an agent can start with launching and pane status
and gain the rest over time:

| Trait | Lives in | Claude | Codex | agy | OpenCode |
|---|---|---|---|---|---|
| `HookAdapter` (install, uninstall, status, normalize). Optional, see above | `src/agent_hook/` + palette | yes | – | **new** | not needed |
| `PaneLink` (pane → conversation id) | server | session file by pid | – | hook | OSC `id=` |
| `HistorySource` (find, parse, titles, live) | `src/agent_history/` | yes | yes | **new** | **new** (SQLite, read-only) |
| `UsageProvider` (command + parse) | `zellij-utils/src/agent_usage.rs` | yes | later | **new** | – |
| `ChatReader` (transcript → chat entries) | `zellij-remote/src/host/transcript/` | yes | later | **new** | **new** (`session export`) |
| cost | `claude_sessions::model_prices`, keyed by model prefix | table | table (est.) | none | **saved per message** |

Adding an agent therefore means: one `AgentSpec`, plus whichever of these adapters it supports.
Nothing else has a per-agent `match`.

#### Options

The four `*_command` fields, each copied through options.rs, proto, protobuf_conversion, kdl,
`SettingKey` and both settings UIs, become one map:

```kdl
agent_commands {
    claude "claude --model opus"
    antigravity ""          // "" hides it
}
```

The old `claude_command` / `codex_command` / `opencode_command` / `antigravity_command` are
still parsed and fold into the map. They are written back as the map.

Later (not needed for agy): user-defined agents in the same block, with `program`, `osc_app`
and `resume`. Those get launching, pane status and resume with no code.

### 2. Hooks: one binary, normalized events

`zellij --agent-hook <agent> <cache> [run]` replaces `--claude-session-hook`, which stays as an
alias for `--agent-hook claude`.

The hook turns the agent's payload into a shared event before saving it, so the palette and the
bridge never see agent-specific JSON:

```rust
enum AgentEvent {
    SessionStarted,
    PromptSubmitted { prompt: String },
    ToolStarted { tool: String },             // quiet: no pipe to the palette
    ToolFinished,                             // quiet
    NeedsInput { kind: BlockedKind, msg: String },
    TurnDone,
    TurnInterrupted,
    TurnFailed { error: String },
    SessionEnded { reason: String },
}
```

The `.evt` file gains an `agent <key>` header line. Its body is the normalized event, then the
raw payload (still capped at 8 KB) for debugging. The other headers and the
`MarkPaneAttention` / `KeybindPipe` sending stay the same; the pipe is renamed
`agent_session_event` and the palette accepts both names.

| agy event | → `AgentEvent` |
|---|---|
| `SessionStart` | `SessionStarted` |
| `PreInvocation` with `invocationNum == 0` | `PromptSubmitted { lastUserInput }` (later invocations are quiet) |
| `PreToolUse` / `PostToolUse` | `ToolStarted { toolCall.name }` / `ToolFinished` |
| `Stop` with `NO_TOOL_CALL`, `MAX_*`, `TERMINAL_*` | `TurnDone` |
| `Stop` with `USER_CANCELED` | `TurnInterrupted`. Claude has to scan its transcript to learn this |
| `Stop` with `ERROR` | `TurnFailed { error }` |
| no event | `NeedsInput` comes from OSC 7501 `blocked`; `SessionEnded` from the existing process check (`process_names = ["agy"]`) |

Because agy runs hooks synchronously, the agy adapter:

- prints `{}`;
- installs with `"timeout": 5`;
- hands the session IPC (`tell_session`) to a detached child, so the agent loop never waits on
  Zellij;
- sends no pipe at all on the quiet events.

Installing writes the `"zellij"` key into `~/.gemini/config/hooks.json`, using the palette's
existing copy-edit-copy-back with a change check.

The palette's `claude_sessions` becomes `agent_sessions`:

- sessions are keyed by `(agent, id)`;
- `apply()` matches on `AgentEvent`, not on Claude event names;
- "Track Claude sessions" becomes "Track AI agent sessions", one checkbox per agent that has
  hooks;
- the existing `claude_sessions.kdl` is read as `agent = claude`.

### 3. Agents page (history)

`agent_history::index` already has the right shape: each source fills
`Conversation` / `Message` / `ModelUsage` through a line parser. The change:

- `Sources` becomes `Vec<(&AgentSpec, &dyn HistorySource)>`.
- The hard-coded Claude and Codex blocks and the `match agent` turn into a loop over it.
- The agy source:
  - lists `brain/*/.system_generated/logs/transcript_full.jsonl`;
  - takes titles, cwd (the first `WorkspaceURIs` entry) and archived state from
    `cache/conversation_metadata.json`;
  - strips the `<USER_REQUEST>` wrapper, and counts `input_tokens` / `cache_read_tokens` /
    `output_tokens` per `model`.
- Bump `INDEX_VERSION` to 5.

In the palette, `agent_label`, `resume_command` and the agent filter read the registry. "Fork"
is hidden when `resume_fork` is `None`. Archiving stays Claude-only behind
`capabilities.archive` (agy doesn't delete old conversations as far as we know).

### 4. AI usage meters: choose the agent

New option, also in the configuration plugin and the palette:

```kdl
ai_usage_agent "claude"   // claude | antigravity | codex: any agent with a UsageProvider
```

`claude_usage` becomes `agent_usage`:

```rust
pub struct AgentUsage { pub agent: String, pub taken_at: u64, pub windows: Vec<UsageWindow> }
pub struct UsageWindow { pub kind: WindowKind, pub used_percent: f32, pub resets_at: Option<u64> }
pub enum WindowKind { Session /* ~5h */, Weekly, Other(String) }
```

- **Claude:** the current `claude -p /usage` command and parser (`session` maps to Session,
  `weekly_all` to Weekly).
- **agy:** run `agy usage` and parse each row by its label. "Weekly" maps to Weekly; a 5-hour
  or session label maps to Session; anything else is Other. **A missing 5-hour row is normal**:
  it just produces no Session window. Used = 100 − remaining.
- **Codex (later):** the newest rollout's `token_count.rate_limits` primary/secondary.

The cache becomes one file per agent (`agent_usage/<key>.kdl`), so switching agents shows the
last reading at once. `ClaudeUsageReader` in `system_stats.rs` reads the selected agent's file
and runs its provider when the reading is stale.

`SystemMeter::ClaudeSession` / `ClaudeWeekly` become `AiSession` / `AiWeekly`. Their names
`ai` / `ai7` and aliases `claude` / `claude7` are kept; `SystemStats` fields are renamed the
same way. **If the selected agent reports no Session window, the `ai` part is not drawn**:
the meter shows just the weekly part, with no `-` placeholder. The same rule covers any window
an agent lacks.

In the AI menu, a row under the title:

```
 AI                                         📌
 Weekly usage: 37%   5h: 12%
 Usage of:  (•) Claude   ( ) Antigravity
```

- Only agents that are installed and have a `UsageProvider` are listed.
- Clicking one calls `reconfigure("ai_usage_agent \"antigravity\"", true)`, which saves it in
  the config file.
- The menu's "Show Claude usage" item becomes "Show <agent> usage".

### 5. Agent panes in the AI menu

#### Server

The attention tracker already keeps the 7501 records per pane, but `session_attention()` drops
idle panes, and nothing keeps "when did it last finish". Add per pane:

```rust
pub struct AgentPane {
    pub pane_id: PaneId,
    pub tab_id: usize,
    pub tab_name: String,
    pub agent: String,          // registry key, from by_osc_app(record.app)
    pub state: ProgramState,    // idle | working | blocked | done | error
    pub kind: Option<BlockedKind>,
    pub msg: Option<String>,    // the decoded 7501 msg, eg. "Approve Bash: echo hello"
    pub progress: Option<u8>,
    pub since_ms: u64,          // current state since
    pub last_done_ms: Option<u64>,
    pub cwd: Option<String>,
}
```

- **A pane becomes an agent pane** when its root 7501 record has an `app` the registry knows,
  or when it was opened by `NewAgentTab` (tagged before the agent's first report).
- **It stops being one** on 7501 clear or reset, when the pane closes, or when the foreground
  process goes back to the shell.
- **`last_done_ms`** is set when the state goes to `done`, or from `working` to `idle`, since
  some agents report idle rather than done. A hook `TurnDone` for that pane also sets it.
- **`cwd`**, in order of preference: the hook's `cwd` for that pane, then the shell's OSC 7,
  then the pane process's working directory (already used for "the focused pane's folder").
- It is sent as `SessionAttention.agent_panes: Vec<AgentPane>` (`#[serde(default)]`), in the
  update the bars already subscribe to. The session manager and the bridge get it for free.

#### Bars: the AI menu

```
 Agent panes          ☐ Group by folder   ☐ Full path
  ✓ Claude      zellij        done           2m
  ● Antigravity earlypipeline Approve Bash: echo hello
  ⠋ OpenCode    docs          working        14s
```

- **Sorting:** by `last_done_ms`, newest first. Panes that haven't finished yet come after them,
  newest first by `since_ms`.
- **Grouping by folder:** a header per folder, and groups are ordered by their newest finish.
- **Row contents:** the attention status symbol and colour for the state, the agent label, the
  folder, the `msg` (or the state name), and how long ago it finished or how long it has been
  in that state.
- **Clicking a row** focuses that pane, switching tabs if needed. Rows are part of the menu's
  existing item list, so the keyboard works too.
- **Empty list:** "No AI agents running in this session".

Options, toggled from the checkboxes in that header (saved with `reconfigure`) and also listed
in the configuration plugin and palette:

```kdl
agent_panes_group_by_path false
agent_panes_path "last"      // "last": the folder's name | "full": the whole path, with ~ for home
```

Full paths too long for the menu are shortened from the left (`…/repos/zellij`).

### 6. Zellij Remote

- `ChatReader` is a trait. The current `transcript.rs` becomes the Claude reader; the agy reader
  maps `USER_INPUT` steps to user messages and `PLANNER_RESPONSE` to assistant messages
  (tool steps to follow).
- `state_json` sends an `agents` list (key, label, capabilities) and each session's `agent`.
  The app's hard-coded agent list (`sessions_screen.dart`), `zellij.rs`'s `AI_AGENTS` and the
  `'claude'` defaults read it instead, so **a new agent needs no app release**.
- Notifications say "<label> finished" / "<label> needs input".
- Permission answers: Claude's `1` / `2` / Esc move to `AgentSpec.permission_keys`. **agy's
  keys are unverified.** Until they are, the app shows agy's permission request (from the 7501
  `msg`) with only "Open terminal".
- Claude's `AskUserQuestion` card stays Claude-only behind a capability.

## Status (2026-12-15)

Built, without hooks:

- **Agent panes** (from the AI meter's right-click menu) lists the agent panes of the session from
  their OSC 7501 status (symbol, agent, folder, state, how long ago), most recently finished
  first, in a menu that can be pinned to stay open; its settings: `agent_panes_group_by_path`,
  `agent_panes_path`. Clicking a pane focuses it. Left clicking the AI meter opens the Agent
  status page; its right-click menu has the usage, "Show agent status", "Agent panes", Agent
  search, and `ai_usage_agent`.
- **Usage per agent**: `ai_usage_agent "antigravity"` reads `agy usage` into its own cache file.
  An agent without a 5-hour limit shows its weekly usage in the AI meter (labelled `AI7`).
- **Tab blink + git refresh** when any agent finishes its turn (`AttentionEvent::AgentFinished`,
  from `agent_turn` in `zellij-utils/src/attention.rs`). Before, only the Claude hook did this.
- **Notifications** from the command palette for every agent: "<Agent> finished", "... stopped
  (error)", "... needs input" (with what it asks, eg. the permission). Claude sessions the hooks
  still track are not told about twice.
- **AI task status** (running/done/failed) from the status of the task's pane, for every agent,
  not only Claude.
- **Agents page** history for Antigravity and OpenCode (commit c00316182).

Console host: agents report only after Zellij answers their `ESC]7501;?`. The inbox conhost and
old OpenConsole builds (eg. WezTerm's `conpty.dll`, which is on PATH when WezTerm is installed)
drop that answer. `auto` used to pick a PATH `conpty.dll` first; it now tries Windows Terminal's
OpenConsole before it.

Not built yet: pane ↔ conversation links (step 6 below: Claude's `~/.claude/sessions/<pid>.json`,
OpenCode's `id=ses_…` child record, `agy --log-file` for agy that Zellij starts) and so "go to
pane" from the Agents page; the Remote chat reader for agy/OpenCode; OSC 9;4 progress.

## Order of work

Each step leaves everything working.

1. **Registry + options map.** Move `AiAgent` to `agents::AgentSpec`; add `agent_commands` and
   fold in the old options; replace the bridge's agent list and the app's with the registry
   (sent in `state_json`).
2. **Agent panes.** `AgentPane` in the tracker, the AI menu list, and the two settings. This
   works for Claude, agy and OpenCode right away, through OSC 7501 alone.
3. **Attention from OSC.** Tab blink and notifications on `done` / `blocked`, interrupts, and
   AI task status from OSC for every agent. The Claude hook's `MarkPaneAttention` becomes
   redundant (keep it until this lands).
4. **Pane links.** Claude through the session file, OpenCode through OSC `id=`.
5. **Usage selection.** The `agent_usage` types, the agy provider, `ai_usage_agent`, and
   Session-less meters.
6. **History.** The `HistorySource` loop, then the agy and OpenCode sources.
7. **Hooks, now optional.** `--agent-hook`, `AgentEvent`, `zellij agent-hooks
   install|uninstall|status <agent>`; Claude adapter (outside-Zellij notifications), agy
   adapter (pane link).
8. **Remote.** `ChatReader` for agy and OpenCode; per-agent notification text and permission
   keys.

## Still to verify

- [ ] Whether agy's tool steps, errors and multi-turn conversations show up in
      `transcript_full.jsonl`. Capture a longer conversation.
- [ ] That agy runs hooks with the pane's environment (`ZELLIJ_PANE_ID`, `ZELLIJ_SESSION_NAME`).
- [x] End-of-turn state: Claude and agy send `done`, OpenCode goes from working to idle.
- [ ] Whether any agent sends `state=error` (eg. on an API error).
- [ ] OpenCode: which schema (`session` or `session_v2`) new sessions go to, and the
      `migration` ids to check before reading.
- [ ] agy's keys for its permission prompt.
- [ ] `agy usage` output on an account that has a 5-hour window (the row's label).
- [ ] Codex `rate_limits` field names (Codex isn't installed here).

How it was checked: a pywinpty script ran each agent in a ConPTY, answered the OSC 7501, OSC 11
and DA1 queries, and listed the OSC sequences the agent printed.

## Open questions

- Should panes waiting on you (`blocked`) be pinned above the finished-first order? The
  current proposal only marks them with ●.
- Should the agent panes list include other sessions? `GlobalAttention` already has them.
