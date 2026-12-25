# Docks

A dock is a strip along the left, right or bottom edge of the screen that holds panes. It is part
of the session, not of a tab: switching tabs keeps it where it is, with the same panes in it. The
tabs get the rest of the screen. There is no top dock (the tab bar is there).

Docking a pane is moving it, not copying it: a floating pane (or a tiled one) docked to the right
is no longer floating, and undocking it makes it floating again.

## What it is for

The panes worth keeping in view whatever tab you are in:

| Dock | What | How it behaves docked |
| --- | --- | --- |
| right | **Agent search** (palette page) | Enter or a click goes to the agent's pane (or resumes the conversation) and the list stays; Ctrl Enter shows its details; Esc doesn't close it. Narrow, each conversation takes two or three rows (title, then its state, agent, folder and date). |
| right | **Any palette page** | The palette key opens a new floating palette; the docked one stays. |
| right | **Inbox** (palette page) | What waits for you across tabs: panes that need you, commands or agents that failed or finished unseen. Enter goes there (and it leaves the list), Ctrl x mutes it. |
| left | **Git changes** (palette page) | The changed files of the focused terminal's repository (status letter, folder, name, lines added and removed; the totals and branch on top); follows you from repository to repository. Tab opens a file's diff right under it (line numbers in the gutter, PgUp/PgDn scroll it, kept up to date while an agent edits), Enter opens the whole diff in a floating pane, Ctrl e the file in `$EDITOR`, Alt c commits everything (`git add -A`, `git commit -m`: type the message, Enter). |
| left | **Agent status** (palette page) | The AI agents running in panes, in sections by what they need: Needs you (blocked on a permission or a question), Done (finished, not looked at yet), Working (a spinner), Idle; or by tab (Alt g). Each row: its sign, its title, the agent, folder and what it says, since when. Click a section's header (or Alt f) to fold it, Alt u unfolds all; Enter or a click goes to the agent's pane, Ctrl x mutes it. From herdr's sidebar. |
| left | **File tree** (strider, nerdtree-like) | Enter on a file opens it in `$EDITOR` in a floating pane; Enter on a folder opens a floating shell there; the tree stays. |
| bottom | **Scratch terminal** | Any terminal pane docked at the bottom is the same shell in every tab (quake-style). |
| any | **Any pane** | Docking is not only for plugins: any terminal pane can be docked. |

Open the pages from the palette ("Show git changes", "Show inbox"), or bind them:
`MessagePlugin "zellij:command-palette" { name "show_git_changes"; }` (or `"show_inbox"`).

## Doing it

### Keys (default and unlock-first presets)

| Keys | Does |
| --- | --- |
| Pane mode, `Shift h` / `Shift l` / `Shift j` | Dock the focused pane on the left / right / bottom |
| Pane mode, `Shift k` | Undock the focused pane (it floats again) |
| `Alt Shift h` / `Alt Shift l` / `Alt Shift j` | Show or hide the left / right / bottom dock |
| Move focus (`Alt h` / `Alt l` / `Alt j` …) | Goes into a dock from the panes next to it, and back |
| Resize mode (`+` / `-` …) in a docked pane | Makes the dock wider / taller or narrower / shorter |

Actions: `DockPane "left"|"right"|"bottom"` (the focused pane), `UndockPane`,
`ToggleDock "left"|"right"|"bottom"`. From scripts:

```sh
zellij action dock-pane right [--pane-id terminal_3]
zellij action undock-pane [--pane-id plugin_6]
zellij action toggle-dock bottom
```

The command palette lists them all ("Dock pane on the left", "Show or hide the right dock", …).

### Mouse

- Dragging a floating pane by its frame and pushing it against the left, right or bottom side
  of the screen (the pane stops and the pointer goes on two more columns, or a row at the
  bottom, past that edge of the screen's panes, a dock already shown there included), or the
  pointer reaching that edge of the screen, outlines where it would be docked along that side
  (its share of the dock there, or a new dock), and it is docked there when let go; until then
  it goes on following the pointer as a floating pane. Pushed into a dock's border, it isn't
  docked. Pulling a docked pane out of its dock by its title undocks it right away; it goes on
  following the pointer as a floating pane (and can be pushed into another side).
- While a border or a pane is dragged, the motions that pile up are skipped to the latest one,
  so the panes don't go on resizing after the mouse stops.
- Dragging a docked pane by its title: let go outside the dock and it floats there; let go on
  another edge and it is docked there instead. A click on the title just focuses it. (A bottom
  dock's title row is also its border: the middle third of it is the title.)
- Dragging the border between a dock and the tabs resizes the dock.
- The pane's right-click menu has "Dock left", "Dock right", "Dock at the bottom" and "Undock"
  (only the ones that apply to the pane are shown). A docked pane's menu also has "Hide the
  left/right/bottom dock" for its side, and no "Make floating" (Undock does that).

### Meters and dock layouts

Clicking a meter shows or hides its page's pane (the AI meters Agent status, the git meter Git
changes, CPU and memory their pages, the network meter Zellij Remote, the disk meter the file
manager):

- docked: the click shows or hides its dock;
- floating (or tiled) in this tab: it hides it if it is shown, and shows it if it is hidden;
- in another tab: it goes there;
- none open: it opens one, docked where the dock layout puts it, else floating.

A Ctrl click opens another one, floating, whatever is open.

The **Dock layouts** page (palette: "Dock layouts") picks where pages go. Enter makes the selected
one current: what it places is docked there right away (shown, or docked and hidden), and what the
layout before docked that this one doesn't place is closed. A page the layout docks hidden opens
the first time its meter is clicked. The current layout is kept between sessions (in the pages'
plugin cache), and its shown pages are opened when a session starts.

A layout can also set settings when it is applied (saved in the configuration file, like the
settings screen does).

| Layout | Left | Right | Bottom | Settings |
| --- | --- | --- | --- | --- |
| Default | Agent status (hidden) | Git changes (hidden) | | the bottom bar with the keys (`bottom_bar_style "default"`) |
| Minimal | | | | no bottom bar (`bottom_bar_style "hidden"`) |
| Agent status on the left | Agent status | Git changes (hidden) | | |
| Agent status at the bottom | Files (hidden) | Git changes (hidden) | Agent status | |

Code: `default-plugins/pages/src/dock_layouts.rs`; the meters send their message with a `toggle`
(or, Ctrl clicked, `new_pane`) argument (`default-plugins/bars/src/meters.rs`).

### Sizes

A dock appears with the size its first pane had, at most a third of the screen (and never less
than 10 columns / 3 rows, always leaving 20 columns / 5 rows to the tabs). Resizing a dock
changes the size it comes back with, for the session.

### Saving with the session, layouts

A docked pane is saved as a floating pane with a `dock` property, and docked again when the
session is resurrected or the layout is opened. The tabs are saved as they are without the docks.
A layout can dock panes the same way:

```kdl
floating_panes {
    pane dock="left" {
        plugin location="zellij:strider"
    }
}
```

The panes of a hidden dock are not saved.

## Plugins in a dock

`PaneInfo` has `dock: Option<DockSide>`, so a plugin sees in `PaneUpdate` that its own pane is
docked (and on which side).

- **Command palette.** A docked panel is no longer "the palette": the palette key skips docked
  panels and opens a new floating palette. A docked page doesn't close itself (Esc, or running an
  entry such as going to an agent's pane); undocking or closing the pane does.
- **Strider** (Zellij's file browser): the palette's "File tree docked on the left" opens it in
  the focused terminal's folder, docked (its `dock "left"` configuration: it docks itself once
  it starts; "File tree" opens it floating). Docked, it opens files in a floating editor pane next to it (shown and focused)
  instead of replacing itself, and goes back to the file's folder so the tree stays in view.

Plugins have to be built against this version: an older plugin can't read keybindings or menus
that contain the new actions ("Unknown Action").

## How it works in the server

- **Docked panes are tiled panes** marked with their side (`Pane::docked()`), in a strip carved
  out of the tab's area: the other tiled panes are rescaled into what is left, and the docked
  panes are Fixed on their thickness. The docks count as UI (like the bars), so the viewport
  (where the layout, the floating panes and fullscreen go) is the area between them. Frames and
  boundaries are drawn over the viewport with the docks.
- **One tab has them** (`screen/docks.rs`): the real docked panes are in the tab the clients are
  in. The other tabs have placeholder panes of the same size (`DockPlaceholderPane`, blank and not
  selectable), so their layouts are the same. Switching tabs swaps the docked panes with the new
  tab's placeholders (`sync_docks`, on every render). New tabs get placeholders; closing the tab
  that has the docks moves them out first.
- **Carving order.** Docks are carved in the order they were made (`dock_order`): the first takes
  a full edge, the next ones what is left (eg. a right dock first is full height, a bottom dock
  after it is only under the content). Changing a dock takes the later ones out and puts them
  back in order.
- **Hiding a dock** takes its panes out into the tab's suppressed panes: they keep running and
  get their output. Showing it docks them again.
- **Layouts and swap layouts** are applied with the docks taken out, then the docks are put back.
  Docked panes don't count toward swap layout pane counts.
- The bottom dock sits above the bottom bar on screen; the bar and its menus draw over it.

Code: `panes/tiled_panes/docks.rs` (carving), `tab/docks.rs` (per tab),
`screen/docks.rs` (across tabs, actions), `panes/dock_placeholder_pane.rs`.

## Open questions

- Should closing the last pane of a dock hide it? (Now the dock just goes away.)
- Per-client docks (each client its own) instead of per-session: not planned.

A hidden dock's panes keep the side they are docked along (they are suppressed panes), so the
palette key opens a new palette instead of bringing back a hidden palette page, and showing the
dock again (from any tab) brings them back.
