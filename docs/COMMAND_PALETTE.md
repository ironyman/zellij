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

Launching a task manager:
The "Launch task manager" command opens the first of btop, htop, bottom (btm) or top that is
installed in a floating pane. Clicking the system meters in the tab, status or compact bar does the
same. To bind it to a key:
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
