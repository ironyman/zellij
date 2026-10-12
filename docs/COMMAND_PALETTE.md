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
exited one). Each page has a message so it can be bound to a key (or with <Ctrl k> in the palette):
bind "Alt w" {
    MessagePlugin "zellij:command-palette" {
        name "show_panes"  // or show_tabs, show_tab_panes, show_sessions, show_layouts
    };
}
Opened this way, <Esc> closes the palette instead of going back to the commands.

AI tasks:
An AI task is a prompt for an agent CLI, run in a new tab in a working directory: `claude "<prompt>"`
by default. "New AI task" opens a form with these fields:
- Prompt: what the agent should do. A multi-line editor: <Enter> adds a line, <↑↓> move between
  lines (and on to the other fields at the first and last line), long lines wrap. Pasting works,
  with line breaks.
- Directory: where to run it (starts as the directory of the focused pane)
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
to the start of the line and <Ctrl w> the word before the cursor. <Ctrl s> saves, <Ctrl r> saves
and runs the task right away.

"Show AI tasks" lists the tasks: running ones first, then upcoming ones with the time left, missed
ones, the ones run by hand, and the ones that ran, with how their last run went. <Enter> goes to the
tab of the task's last run if it is still open, and runs the task otherwise; <Ctrl r> runs it again,
<Ctrl e> edits it, <Ctrl x> deletes it. Typing filters the list; the last entry creates a new task
with what was typed as its prompt.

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
`osascript` on macOS. Editing a task keeps how its last run went.

Tasks are saved in the palette's cache folder, so every session sees them (on Windows:
`%LOCALAPPDATA%\zellij\cache\zellij_command-palette\plugin_cache\ai_tasks.kdl`). A scheduled task
runs (in a new tab in the background, whose pane stays open after the agent exits) only while a
Zellij session is running: it is checked every 10 seconds, and when several sessions are running
only one of them runs it. A task whose time passed more than 10 minutes ago without a session to
run it is shown as missed, and is not run automatically. A task waiting for usage is never missed:
it waits as long as it takes.

The usage comes from Claude Code's `/usage` command: the palette runs
`claude -p /usage --output-format stream-json --verbose --no-session-persistence`, which is a local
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
