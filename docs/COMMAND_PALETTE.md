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

The default preset binds it to Ctrl Shift ; ("{primary} Shift ;"). Ctrl ; alone does not open it.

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
Clicking one of them (its label or value) opens the Agent search page (see Agents below). Right clicking
opens a menu with "Agent search", "Show AI tasks", "Show Claude usage" and the AI tasks open in this
session. "Show Claude usage" (also a command, or a key bound to the `show_claude_usage` message)
shows what `claude -p /usage` says in a floating pane - the limits (with a bar for each, colored
like the meters), when they reset and what used them; pressing any key closes it.

Git meter:
The `git` meter (labelled GIT) shows the lines added and removed since the last commit (staged or
not, as `git diff HEAD --shortstat` counts them) in the repository of the focused terminal pane, eg.
`GIT +12 -3`, with K and M suffixes past 3 digits. It is counted every 3 seconds, and right away when
the focused pane goes to another folder; it is hidden when that pane is not in a repository.
Clicking it shows the Git changes page (the `show_git_changes` message). Its menu (right click)
also has "Open lazygit" - lazygit there in a large floating pane, as the "Open lazygit in current
directory" command or a key bound to the `open_lazygit` message does - and "Show git projects".

What clicking the meters does:
Each meter opens a built-in page; its menu (right click) starts with that page, then what clicking
it did before:
- cpu: the CPU page (`show_cpu`), then "Show memory" and "Open task manager". Clicking between the
  meters shows it too.
- ram: the Memory page (`show_memory`), then "Show CPU" and "Open task manager".
- disk: the file manager (Strider) in the focused pane's folder (`open_files`), then "Open yazi" and
  "Open nvim".
- git: the Git changes page, then "Show git repos", "Open lazygit" and "Show git projects".
- ai: the Agent status page (`show_agent_status`), then "Agent panes" (the same agents in a small
  menu that can be pinned), "Agent search", "Show AI tasks", "Show <agent> usage" and whose usage
  the meters show.

Git repos page:
"Show git repos" (the `show_git_repos` message) lists the git repositories found from the folders
the AI agents' conversations were in (as the Agent search index has them) and from the git
projects, the most recently active first, with how many conversations were in each. Typing
searches the repositories' folder names only. It stays current while it is open: new
conversations' folders are looked up with `git rev-parse --show-toplevel`, a few at a time, and
each answer is remembered. Enter opens the repository in a new tab; Ctrl k opens it with another
app; Ctrl d shows details, as on the Git projects page.
Each is also a command ("Show CPU", "Show memory", "Open files in current directory") and a message
a key can be bound to (`MessagePlugin "zellij:command-palette" { name "show_cpu"; }`).

CPU and Memory pages:
A task manager modeled on htop. The CPU page shows the load of each CPU, the Memory page the memory
and swap in use; both show a graph of that load over the last minutes (sampled once a second while
the meters are shown, so it goes back to before the page opened) and the processes, with their
CPU and memory use, resident and virtual memory, disk throughput and how long they have run.
<Tab> (or <c>, <m>) switches between them. <s> or <F6> sorts by the next column, <P> <M> <T> <N>
by CPU, memory, elapsed time or PID, <r> reverses the order, <t> or <F5> shows the processes as a
tree, </> filters them by name, command line or PID, <Enter> shows the whole command line, <k> or
<F9> ends the selected process (SIGTERM on Unix) and <K> kills it, both after asking. The server
samples the processes only while one of these pages is open.

File manager:
Strider is a file manager modeled on nnn (it is also the `filepicker` other plugins use). Four
contexts (<1>-<4>) each browse a folder; </> filters the listing as it is typed; <Space> selects
(across folders), <p> and <v> copy or move the selection into the folder shown (asking before
replacing anything), <x> deletes (after asking), <n> makes a file (or a folder, ending the name
with /), <r> renames, <y> copies the path. <Enter> goes into a folder or opens a file in the editor
in place of the file manager, which comes back when the editor quits; <o> opens it with the
system's default application, <t> opens a shell in the folder. <d> switches the detail mode (age and
size), <s> the order (name, size, time, extension), <.> hidden files. <?> lists every key. The
editor is the `scrollback_editor` option if set, else `EDITOR` or `VISUAL`, else the first of nvim,
vim, vi, edit (Windows) and nano on the PATH.

Two settings, each switched by a key (which is remembered, over the configuration):
- <b> (`contexts_row`, off by default): the row of contexts and the folder on top. Without it the
  folder is in the pane's title.
- <f> (`follow_cwd`, on by default): the file manager goes to the folder of the terminal pane last
  focused, and follows it as it changes. Focusing the file manager (or another plugin) leaves the
  terminal followed as it is; nothing moves while something is typed or asked, or while picking a
  file for another plugin.

Launching a task manager:
The "Launch task manager" command opens the first of btop, htop, bottom (btm) or top that is
installed in a floating pane (also from the menus of the CPU and memory meters). To bind it to a
key:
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
"Agent search" (formerly "Show agents"; its message is still `show_agents`) lists every conversation with an AI agent on this
machine - Claude Code, Codex, Antigravity CLI (`agy`) and OpenCode, in Zellij or not, now or
months ago - and searches what was said
in them. It is apart from the AI tasks, which are prompts to run.
- The header says which filters are on ("All conversations", or eg. "Claude · ~/source/repos/zellij
  · by creation"), and on the right what it is doing (reading the conversations, searching, how
  many were found) and how it searches ("full text", "titles · fuzzy"). The page's title is the
  pane's.
- <Tab> opens the filters, a row each (<↑↓> selects a row, <←→> or <Space> changes it, all of it
  applies at once; <Enter>, <Esc> or <Tab> goes back to the list):
  - Search in: the entire conversation (what was said, and the titles and folders), or the titles
    only (as typed, without running a search).
  - Fuzzy: off, or close words match too - in conversations, words of 5 letters or more match
    words a typo or two from them (`refcator` finds `refactor`, `authentcation` finds
    `authentication`), the words found highlighted; in titles, the letters of each word in order
    (`zbr` finds "Zellij bridge"), the best match first. What was typed is also looked for as a
    whole with typos in it (`buidling the wasm and the debug binray` finds "building the wasm and
    the debug binary"): in a message with at least half of its words, the best local alignment of
    it, scored the way fzf scores its matches (a Smith-Waterman alignment, with fzf's bonuses for
    word starts and consecutive letters, ported from fzf's `FuzzyMatchV2`, MIT; unlike fzf a letter
    may be left out or replaced), counts as the whole text when it scores at least 75% of a match
    without typos and covers no more than about half again as much text; what it found is
    highlighted.
  - Sort: live first (then the latest; the best match first while searching), last updated, or
    created.
  - Agent: all, or one of the agents there are conversations with, with how many each has.
  - Show: all, or only the ones that run now.
  - Folder: all folders, the current one (the focused pane's working directory, with the folders
    under it), or one typed: on this row, typing (part of a path, eg. `zellij`, `~/src`) keeps the
    conversations in a folder whose path has it, <Bksp> deletes, <Ctrl u> clears.
  - Columns: what the entries show besides the title - the agent, the folder, the date it was
    created, how long ago it was last active (the agent, folder and last activity at first);
    <←→> moves between them, <Space> turns one on or off. A conversation that runs always shows
    its state.
  - Archive: never (the default), or after a week, 2 weeks or 4 weeks: the Claude transcripts not
    active for that long (and not running) are moved, with their folder (subagents, tool output),
    from `~/.claude/projects/` to Zellij's data folder (`agent_archive/claude/projects/` in it:
    `%APPDATA%\Zellij\data\agent_archive` on Windows, `~/.local/share/zellij/agent_archive` on
    Linux) - not the cache, as it may be all there is of them - out of reach of Claude Code's
    `cleanupPeriodDays`. They are still listed and searched; continuing
    one moves it back first.
- On a conversation: <Alt a> shows only the conversations of its agent, <Alt w> only those in its
  folder (again: all of them), <Ctrl d> opens its details, and <Ctrl k> opens a menu with these,
  the preview, going to it and continuing it, opening its folder or its transcript's (the archive,
  if it is archived) - in yazi if it is installed, else in a new terminal pane - and deleting it,
  or all the conversations shown (narrowed by the filters and the search): after asking, their
  transcripts (with their folders) are deleted and the index forgets them; those that run are
  left out, and so are Antigravity's and OpenCode's (they keep more of a conversation than the
  transcript, so they are deleted in the agent). <Alt s> switches between searching titles and the
  entire conversation, <Alt z> turns fuzzy on and off, without opening the filters. These and the
  columns are kept from one time to the next (in the cache folder's `agent_search`); the other
  filters are reset when the palette closes.
- The details of a conversation (<Ctrl d>): its agent, state, folder, when it was created and
  last active (the time and how long ago), how many messages, its id and transcript, then the
  tokens it used (in - with how many were read from the cache and written to it - and out), what
  they would cost at API prices, and both by model. Claude's prices are those of the usage meter;
  Codex's are GPT-5's, an estimate for the models after it; OpenCode's cost is the one it counted
  itself; Antigravity's is not known ("?"). <Enter> opens the preview, <Ctrl Enter>
  goes to it (or continues it), <Ctrl r> continues it in a new tab, <Esc> goes back.
- Typing `in:<path>` (`in:"<path with spaces>"`) with the words keeps only the conversations in a
  folder whose path has it (eg. `in:repos/zellij`, `in:~/src`).
- Conversations that run now come first, marked `●` and with their state on the right (needs
  input, with what for, red; running, with the tool, green; idle), then the others, latest first,
  with how long ago they were last active.
- Typing searches the text of every message (and the titles and folders) for all that was
  typed, together, as whole words (case, line breaks and punctuation aside: `test, build wasm`
  finds "Test build wasm", not "attest build wasmtime") - the last word may be the start of one,
  still being typed (`ctrl enter repla` finds "Ctrl Enter replaces") - highlighted as one. Only if no
  conversation has it together are those with all the words shown (each at the start of a word:
  `build` finds "builds", not "rebuilds"), and the header says "found (words apart)". Text in quotes (`"stop the bridge"`)
  must be there as it is. Each one shows the messages that match best (the one with the sentence
  first, from where it is), with the words highlighted (in the titles too). The messages sent to
  Claude while it was working are searched too.
- Detailed (the default), an entry is its title and state, then the agent, where it runs, how many
  messages it has, when it was created and its folder (those of the columns that are on), then
  the messages that match (or the last prompt). Compact (<Alt d>), it is one row: the title (and
  what matched, while searching), then the columns, lined up, and the state. In a narrow pane the
  widest column is narrowed, then the last ones are left out, so that the title keeps some room.
- <Enter> opens a preview: the conversation's title and state, what it is, then its messages,
  read-only, scrolled to the message that matched (or to the end), the words highlighted.
  <↑↓> <PgUp> <PgDn> <Home> <End> scroll (also <j k space b g G>), <n> / <N> go to the next or
  previous message that matches (after the last, the first again; the one gone to is marked `◀`;
  when the words were found apart, only messages with all of them match), <Esc> goes back to the list as it was.
- <Enter> in the preview, or <Ctrl Enter> on the list, goes to the conversation if it runs in a
  pane Zellij can reach (in this session or another one), and otherwise continues it in a new tab
  (`claude --resume <id>`, `codex resume <id>`, `agy --conversation <id>`,
  `opencode --session <id>`) - as a fork (`--fork-session`) if it runs elsewhere, so that two
  agents never write to one conversation (Antigravity and OpenCode cannot fork: one of theirs
  that runs is not continued). <Ctrl r> always continues it in
  a new tab.

The palette cannot read the agents' files, so `zellij --agents <cache folder> index` (which the
page runs when it opens, then every minute while it is open) keeps an index of them in Zellij's
data folder (`agent_index` in it: `%APPDATA%\Zellij\data\agent_index` on Windows,
`~/.local/share/zellij/agent_index` on Linux - it may be all there is of conversations whose
transcript was deleted), copied to the palette's cache folder (`agent_index`), which is what the
palette reads; an index left in the cache folder by an older version is moved there once: what each conversation is (`conversations.json`) and its
messages as text, a file each (`text/`). Only the text the user and the agent wrote is kept, not
tool calls, their output or thinking. Transcripts only grow, so only what was added since is read:
the first index reads everything (it can take a minute), later ones a fraction of a second. A
conversation whose transcript was removed (eg. by Claude Code's `cleanupPeriodDays`, 30 days
by default) stays in the index, with its messages, so it can still be found and previewed, but
not continued (its details say "transcript deleted"). The index also counts the tokens of each
conversation: in Claude Code's transcripts, each reply's usage (a reply written in several parts
is counted once); in Codex's, the session's last total; in Antigravity's, each step of the model;
in OpenCode's, each reply, with what OpenCode says it cost. Indexing runs `zellij --agents <cache folder> index [--archive-after <days>]`, continuing an
archived conversation `... restore claude <id>`, deleting `... delete` (the conversations listed
in the cache folder's `agent_delete`). Searching runs `zellij --agents <cache folder> search
[--fuzzy] [--in <folder>]... [--phrase <text>]... -- <words>`; which Claude
Code processes run now comes from Claude Code's own files (`sessions/` in its config folder), read
by `zellij --agents <cache folder> live` every few seconds, and what they do and where they run
from the panes of this Zellij session (below). They are read from
`$CLAUDE_CONFIG_DIR` (or `~/.claude`), `$CODEX_HOME` (or `~/.codex`), `~/.gemini/antigravity-cli`
(the transcripts in `brain/`, the titles and folders in `cache/conversation_metadata.json`) and
`$XDG_DATA_HOME/opencode` (or `~/.local/share/opencode`, on Windows too: its database
`opencode.db`, opened read-only, of which only the session and message tables are read - both of
the schemas it is moving between; a session changed is read again whole, and the sessions of
subagents are left out).

Claude sessions in panes:
The Claude sessions running in this Zellij session's panes are listed with the AI tasks, with no
hook: every few seconds Zellij looks at the processes under each pane, and for Claude Code reads
`sessions/<pid>.json` in its config folder (`$CLAUDE_CONFIG_DIR`, or `~/.claude`) to know which
conversation the pane holds and its title (the server's `agent_resume`, which also saves the
conversation to resume a resurrected session). The palette gets it with the pane
(`PaneInfo::agent_conversation`), and how the session goes from the pane's OSC 7501 status:
- running (with what it does, eg. "Writing probe.txt"), needs input (with what it asks), or idle
- what it used and changed is added up from the transcript when its details are shown (<Ctrl d>):
  the tokens of every reply by model - input, cache writes (5 minutes and 1 hour), cache reads and
  output - and the lines added and removed by the Edit and Write tools. The cost is what those
  tokens cost at API prices (fast mode at twice the price): with a subscription, what the session
  would have cost, not what was paid; `≥` when a model's prices are not known to the palette. Lines
  changed by commands Claude ran (eg. a script, `git`) are not counted. The transcript is found by
  the session's id (`projects/*/<id>.jsonl` in Claude's config folder).
A session leaves the list when its pane closes or Claude exits. Conversations that ended, or run
outside Zellij, are on the Agents page. Notifications ("Claude finished", "needs input") come from
the OSC 7501 status of the panes, for every agent alike.

<Enter> on a session goes to its pane. <Ctrl r> continues it in a new tab instead:
`claude --resume <id>` in its directory, with `--fork-session` (a copy of the conversation as a new
session), so that two Claudes never write to one session. A session that is the run of a task is not listed on its own: the task shows what it does
(eg. that it needs input).

Runs:
A task runs in a new tab of its own (named "AI: <prompt>"). Claude's session stays open there once
it is done, to look at what it did or carry on. The palette follows each run:
- running: the agent is working on the prompt (or on what was typed in its session since)
- done: the agent finished its turn, as its pane's OSC 7501 status says. Typing more in the session
  makes it running again.
- exited (with the exit code, if it was not 0): the agent quit, or its tab was closed.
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
