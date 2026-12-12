In config %APPDATA%\Zellij\config\config.kdl:
Old (the binding for the plugin-only commit 50c36b523):

bind "Ctrl l" {
    LaunchOrFocusPlugin "command-palette" {
        floating true
        move_to_focused_tab true
    };
}
This makes Zellij open the floating pane itself, at its default size. The palette then resizes it after it appears.

New binding that opens command palette with stable size:
bind "Ctrl l" {
    MessagePlugin "zellij:command-palette" {
        name "open"
    };
}
This sends an "open" message to the palette that's already running in the background. The palette then opens its own pane at its final size and title, or focuses the pane if it's already open.

Secondary menus:
<Ctrl k> on an entry shows a menu of what else can be done with it: on a command, run it or bind it
to a key; on a git project, open it with VS Code, nvim or yazi, show its details or forget it. <Esc>
goes back to the list as it was. <Ctrl Alt k> binds the selected command to a key right away.

Keybindings of one mode:
The `show_keybindings` message shows the keybindings, only those of the input mode in its payload
if it has one (F1 in scroll mode does this, see the default config). The palette leaves that mode
while it is open, so that the keys reach it, and goes back to it when it is closed (or before
running what <Enter> picked):
bind "F1" {
    MessagePlugin "zellij:command-palette" {
        name "show_keybindings"
        payload "scroll"
    };
}

Detected paths:
The server shows the menu of a path detected in a pane (Ctrl k in scroll mode, or a right click on
the path) with the `detected_path_menu` message - see docs/PATH_DETECTION.md.

Meter order and narrow bars:
The meters are shown in the order `system_meters` lists them. In "Configure system meters", the
shown meters come first, in that order; Shift+Up/Down (or K/J) moves the selected one. When the bar
is too narrow for all of them, they are hidden one at a time from the end `system_meters_hide_from`
names: `right` (the default - the last meters go first) or `left`. In the tab bar and the compact
bar they come before the tabs other than the active one (which collapse first).

Claude usage meters:
Besides cpu, ram, disk and net, the system meters can show how much of the Claude subscription's
usage limits is used: `ai` (labelled AI) for the current session (5-hour) limit and `ai7` (AI7) for
the weekly one, eg. `system_meters "cpu ram ai ai7"`, or "Configure system meters" / "Toggle Claude
session usage meter (AI)" in the palette. They are read with `claude -p /usage` (see AI tasks below)
every 5 minutes, and right after a limit resets; a newer reading taken by the palette or another
session is shown as soon as it is saved. They show `-` until the first reading.
Clicking one of them (its label or value) shows what `claude -p /usage` says in a floating pane -
the limits (with a bar for each, colored like the meters), when they reset and what used them;
pressing any key closes it. So does the "Show
Claude usage" command, or a key bound to the `show_claude_usage` message.

Git meter:
The `git` meter (labelled GIT) shows the lines added and removed since the last commit (staged or
not, as `git diff HEAD --shortstat` counts them) in the repository of the focused terminal pane, eg.
`GIT +12 -3`, with K and M suffixes past 3 digits. It is counted every 3 seconds, and right away when
the focused pane goes to another folder; it is hidden when that pane is not in a repository.
Clicking it opens lazygit there in a large floating pane - so does the "Open lazygit in current
directory" command, or a key bound to the `open_lazygit` message.

Launching a task manager:
The "Launch task manager" command opens the first of btop, htop, bottom (btm) or top that is
installed in a floating pane. Clicking the system meters in the tab, status or compact bar does the
same (except for the Claude usage meters, see above). To bind it to a key:
bind "Alt t" {
    MessagePlugin "zellij:command-palette" {
        name "launch_task_manager"
    };
}

Pages listing what is in the session:
"Show tabs", "Show panes", "Show panes in current tab", "Show sessions" and "New tab from layout"
open a page of the palette listing those, filtered by what is typed. <Enter> goes to the tab or pane,
switches to the session (resurrecting an exited one, or creating a new one from the typed name) or
opens the layout in a new tab. On the tabs and panes pages, <Tab> "peeks": it goes to the tab or
pane but keeps the palette open (moving it along to that tab), so <↓> <Tab> <↓> <Tab>... looks
through them quickly. <Ctrl x> closes the tab or pane, or kills the session (deletes an
exited one). Each page has a message so it can be bound to a key (or with <Ctrl Alt k> in the palette):
bind "Alt w" {
    MessagePlugin "zellij:command-palette" {
        name "show_panes"  // or show_tabs, show_tab_panes, show_sessions, show_layouts
    };
}
Opened this way, <Esc> closes the palette instead of going back to the commands.

Git projects:
Each time the working directory of a pane changes (reported by the shell with OSC 7, or read from
its process), the server looks for the git repository it is in (the closest folder up with a
`.git`) and records its root with when it was last opened, in the cache folder
(`zellij_command-palette/plugin_cache/git_projects.kdl`, shared by every session; the 500 opened
most recently are kept). Moving around inside the project a pane is already in does not count as
opening it again. Turn it off with `git_tracking false` (or "Set git project tracking").
"Show git projects" lists them; <Tab> sorts them by when they were opened last or by name.
<Enter> opens a new tab in the project, <Ctrl k> shows a menu of what else can be done with it (open with VS Code, nvim or yazi, details, forget), and as shortcuts <Ctrl r> opens it in VS Code (`code`), <Ctrl e> in nvim and
<Ctrl y> in yazi (each in a new tab, closed when it exits), and <Ctrl x> forgets it (until a pane
goes there again). <Ctrl d> shows its details: the branch, the last commit, the uncommitted changes
(`git diff HEAD`), and the lines added and removed and commits made over the last 24 hours, 7, 30
and 90 days (on all branches, merges left out), also only by you (`git config user.email`).
<r> reads them again. Its message is `show_git_projects`.

AI tasks:
An AI task is a prompt for an agent CLI, run in a new tab in a working directory: `claude "<prompt>"`
by default. "New AI task" opens a form with these fields:
- Prompt: what the agent should do. A multi-line editor: <Enter> adds a line, <↑↓> move between
  lines (and on to the other fields at the first and last line), long lines wrap. Pasting works,
  with line breaks.
- Directory: where to run it (starts as the working directory of the shell you were in before
  opening the palette, even a floating one)
- Agent: the command to run (claude by default, eg. `codex`, `claude --model opus`). The prompt is
  passed as the last argument, or in place of `{prompt}` if the command has one
  (eg. `gemini -i {prompt}`).
- When: changed with <←→>. The day goes manual (run by hand only), when usage is available, today,
  tomorrow... - today starts on the next quarter hour. A day has an hour and a minute next to it,
  fields of their own: they wrap around (minutes in steps of 5), <PgUp>/<PgDn> move by 7, and
  typing digits sets the time directly: `1830` is 18:30 (typed on the day, it starts on the hour).
  <Backspace> sets it back to manual. The time left is shown next to it.
- Usage (when usage is available): how much has to be left. "any left" runs the task as soon as
  the Claude subscription's session (5-hour) limit is not used up, <→> goes through "session below
  90%" ... "below 10%", digits type the percentage, <Backspace> goes back to any. The weekly limit
  must not be used up either. Next to it: the current usage and when the session limit resets.
- Notify: when to get a desktop notification about a run, changed with <←→> (or <Space>): "first
  time it finishes" (the default) or "every turn" (whenever Claude finishes a turn in the session,
  eg. after more was typed in it).
<Tab> moves to the next field and <Shift Tab> to the previous one, going around (only the fields
that apply: no hour and minute without a day, no usage unless it waits for usage). <↑↓> move
between fields too (in the prompt, between its lines first). In the text fields, <←→> <Home> <End> move the cursor, <Ctrl ←→> by word, <Ctrl u> deletes
to the start of the line and <Ctrl w> (or <Ctrl Backspace>) the word before the cursor - in the
directory, a word is a path component. <Ctrl s> saves, <Ctrl r> saves and runs the task right away.

<F1> on any page lists all of its keys (the footer only has room for some); <↑↓> scroll them, any
other key closes them.

"Show AI tasks" lists the tasks (and the Claude sessions on this machine, once they are tracked, see
below) by where they are at, which the header counts and <Tab> / <Shift Tab> filter by:
- Needs input: Claude waits for a permission, an answer to a question or a plan approval
- Running: working on a prompt (with the tool it runs, if known)
- Idle: Claude finished its turn, its session is open for more
- Not started: not run yet - by hand, at its time (with the time left), or when usage is available
- Ended: the agent exited, or the session ended
Most recent first, except tasks that did not start, which are listed by when they run. <Enter> goes to
the pane of the task's last run if it is still open, and runs the task otherwise; <Ctrl r> runs it
again, <Ctrl e> edits it, <Ctrl x> deletes it. Typing searches the list; the last entry creates a new
task with what was typed as its prompt.

Each entry takes several rows: the prompt and where it is at, then (dimmed) the agent and when it
runs, or where its session is, the full directory and, for a session, its last prompt. <Alt d>
switches to one row per entry (the first of those rows next to the prompt) and back; the choice is
kept, and the Agents page shares it.

<Ctrl d> shows the details of a task or session: all of the above, its Claude session (id, where it
runs, when it started, its transcript) and what that session used and changed - tokens by model,
what they cost at API prices and the lines added and removed. These are added up from the
session's transcript (and its subagents' transcripts) when the details are shown, by a script in
the palette's cache folder (`zellij_claude_session_stats.ps1`, or `.sh`): `<r>` adds them up again,
<Enter> goes to (or runs, or continues) it, <Esc> goes back to the list.

Agents:
"Show agents" (its message is `show_agents`) lists every conversation with an AI agent on this
machine - Claude Code and Codex, in Zellij or not, now or months ago - and searches what was said
in them. It is apart from the AI tasks, which are prompts to run.
- The header filters the list (<Tab> / <Shift Tab>): all, live (running now), or one agent, with how
  many each has. On the right it says what it is doing (reading the conversations, searching, how
  many were found). The page's title is the pane's.
- Conversations that run now come first, marked `●` and with their state on the right (needs
  input, with what for, red; running, with the tool, green; idle), then the others, latest first,
  with how long ago they were last active.
- Typing searches the text of every message (and the titles and folders): a conversation matches
  when it has all the words, those with a message that has all of them first. Each one shows the
  messages that match best, with the words highlighted.
- Detailed (the default), an entry is its title and state, then the agent, where it runs, how many
  messages it has and its folder, then the messages that match (or the last prompt). Compact
  (<Alt d>), it is one row: the title, then what matched (or the agent and folder) and the state.
- <Enter> opens a preview: the conversation's title and state, what it is, then its messages,
  read-only, scrolled to the message that matched (or to the end), the words highlighted.
  <↑↓> <PgUp> <PgDn> <Home> <End> scroll (also <j k space b g G>), <n> / <N> go to the next or
  previous message that matches, <Esc> goes back to the list as it was.
- <Enter> in the preview, or <Alt Enter> on the list, goes to the conversation if it runs in a
  pane Zellij can reach (in this session or another one), and otherwise continues it in a new tab
  (`claude --resume <id>`, `codex resume <id>`) - as a fork (`--fork-session`) if it runs
  elsewhere, so that two agents never write to one conversation. <Ctrl r> always continues it in
  a new tab.

The palette cannot read the agents' files, so `zellij --agents <cache folder> index` (which the
page runs when it opens, then every minute while it is open) keeps an index of them in the
palette's cache folder (`agent_index`): what each conversation is (`conversations.json`) and its
messages as text, a file each (`text/`). Only the text the user and the agent wrote is kept, not
tool calls, their output or thinking. Transcripts only grow, so only what was added since is read:
the first index reads everything (it can take a minute), later ones a fraction of a second. A
conversation whose transcript was removed (eg. by Claude Code's `cleanupPeriodDays`) is removed
from the index too. Searching runs `zellij --agents <cache folder> search <words>`; which Claude
Code processes run now comes from Claude Code's own files (`sessions/` in its config folder), read
by `zellij --agents <cache folder> live` every few seconds, and what they do and where they run
from the hooks of "Track Claude sessions" (below), when they are installed. They are read from
`$CLAUDE_CONFIG_DIR` (or `~/.claude`) and `$CODEX_HOME` (or `~/.codex`).

Tracking Claude sessions:
"Track Claude sessions (install hooks)" (or the last entry of the task list, while they are not
tracked) adds hooks to Claude Code's user settings (`settings.json` in `$CLAUDE_CONFIG_DIR`, or
`~/.claude`) so that every Claude Code session on this machine - in Zellij or not - is listed with
the AI tasks. "Stop tracking Claude sessions (remove hooks)" removes them again. Only our hooks are
added or removed: the rest of the file is kept as it was (in the same order), the previous version
is saved next to it (`settings.json.zellij-backup`), and nothing is written if the file changed in
the meantime. Claude Code reads its hooks when it starts, so sessions started (or resumed) after
installing are tracked. Hooks installed by older versions (which ran a script in the cache folder,
`zellij_claude_session_hook.ps1` or `.sh`) are replaced when the palette starts.

The hooks run `zellij --claude-session-hook "<the palette's cache folder>"` (so `zellij` must be on
the PATH; the folder is created if it was removed) in the background (`async`, so they never hold
Claude up) on these events:
SessionStart, UserPromptSubmit, PreToolUse, PostToolUse, Notification, Stop and SessionEnd. It saves
the event (its first 8 KB) with the Zellij session and pane it ran in (`ZELLIJ_SESSION_NAME`,
`ZELLIJ_PANE_ID`) to `claude_session_events`; the palette reads them within 10 seconds and keeps the
sessions in `claude_sessions.kdl`. What that tells about a session:
- its id, working directory, first prompt (its title in the list) and last prompt
- running, the tool it runs (PreToolUse), or idle (Stop)
- needs input: a permission prompt (Notification), a question (AskUserQuestion) or a plan approval
  (ExitPlanMode) - until the tool ran (PostToolUse)
- ended (SessionEnd, with why: exit, /clear, logout...). Claude does not always get to say so (eg.
  its terminal was killed): a session in Zellij also ends when its pane is closed or exits, or its
  Zellij session exits. Outside Zellij (or in a Zellij session that was renamed - its panes keep the
  old name) there is no way to tell, and the session shows as it was last.
- its transcript (`transcript_path`), and the run of an AI task it is: tasks run Claude with this
  hook too, told the task and run (`<id>-<run>`), so that a task is linked to its session
- what it used and changed is added up from the transcript when its details are shown (<Ctrl d>):
  the tokens of every reply by model - input, cache writes (5 minutes and 1 hour), cache reads and
  output - and the lines added and removed by the Edit and Write tools. The cost is what those
  tokens cost at API prices (fast mode at twice the price): with a subscription, what the session
  would have cost, not what was paid; `≥` when a model's prices are not known to the palette. Lines
  changed by commands Claude ran (eg. a script, `git`) are not counted. A session tracked before
  transcripts were recorded is found by its id (`projects/*/<id>.jsonl` in Claude's config folder).
Not tracked: the conversation itself, and the process (there is no pid).
Since tasks run Claude with this hook too, a task's run is tracked even without installing it. The
usage checks (`claude -p /usage`) run without hooks, and a session that ended without a prompt
is not listed. Ended sessions are forgotten after 7 days; <Ctrl x> forgets one right away.

<Enter> on a session goes to its pane, in this Zellij session or another running one. Otherwise (it
ended, or runs outside Zellij) it continues the session in a new tab: `claude --resume <id>` in its
directory - with `--fork-session` (a copy of the conversation as a new session) if it may still be
running, so that two Claudes never write to one session. <Ctrl r> always continues it in a new tab
this way. A session that is the run of a task is not listed on its own: the task shows what it does
(eg. that it needs input).

Runs:
A task runs in a new tab of its own (named "AI: <prompt>"). Claude's session stays open there once
it is done, to look at what it did or carry on. The palette follows each run:
- running: the agent is working on the prompt (or on what was typed in its session since)
- done: Claude finished its turn. Claude Code is started with hooks (`--settings`) that write this
  to a status file in the palette's cache folder (`ai_task_status`); the palette reads it within 10
  seconds. Typing more in the session makes it running again.
- exited (with the exit code, if it was not 0): the agent quit, or its tab was closed. This is also
  how runs of other agents (which get no hooks) end.
When a run first finishes (or, with "every turn" in Notify, whenever Claude finishes a turn), a
desktop notification says so: a toast on Windows (through PowerShell), `notify-send` on Linux,
`osascript` on macOS. Editing a task keeps how its last run went. The `ai_notifications` option
says which work is told about ("all": all AI tasks, also Claude sessions started by hand;
"tasks": only scheduled AI tasks, the ones created with New AI task), and with
`ai_notifications_focused_pane false` there is no notification for work in the pane you are in.

Tasks are saved in the palette's cache folder, so every session sees them (on Windows:
`%LOCALAPPDATA%\zellij\cache\zellij_command-palette\plugin_cache\ai_tasks.kdl`). A scheduled task
runs (in a new tab in the background, whose pane stays open after the agent exits) only while a
Zellij session is running: it is checked every 10 seconds, and when several sessions are running
only one of them runs it. A task whose time passed more than 10 minutes ago without a session to
run it is shown as missed, and is not run automatically. A task waiting for usage is never missed:
it waits as long as it takes.

The usage comes from Claude Code's `/usage` command: the palette runs
`claude -p /usage --output-format stream-json --verbose --no-session-persistence --settings {"disableAllHooks":true}`, which is a local
command (no request to the model, so it costs nothing and is not saved as a session) and reports the
limits of the subscription Claude Code is logged in to. While a task waits for usage, it runs every
10 seconds - except while the last reading says the task cannot run before a limit resets (the
session usage only goes down when its window resets): then every 5 minutes, and every 10 seconds
again from the reset. While a task page is open, it runs every minute to show the usage.
The reading is shared with the other sessions through the cache folder (`claude_usage.kdl`).

Both pages have messages so they can be bound to keys:
bind "Alt a" {
    MessagePlugin "zellij:command-palette" {
        name "show_ai_tasks"  // or new_ai_task
    };
}
