# Handoff: upgrade Zellij while its sessions run

`zellij handoff` moves a running session to a new server, which runs the `zellij` the command was
started from. The programs in the panes keep running: shells, builds, editors and AI agents do not
notice it. Attached terminals come back by themselves.

```sh
zellij handoff            # the session this is run in
zellij handoff my-session
zellij handoff --all      # every running session
```

On Windows only, for now.

After a build:

```powershell
.\scripts\build.ps1 -Handoff
```

It builds even while sessions run from that build, then moves them to the new one. The executable
in use is moved aside, to `zellij.handoff-<time>.exe`, and removed by a later `-Handoff` once
nothing runs it.

## What stays, what does not

| | |
| --- | --- |
| Programs, their output while it happens, pane ids | stay |
| What is typed meanwhile | reaches the panes a moment later |
| Contents and scrollback, full-screen programs, titles, what agents reported | stay |
| Tabs, panes, stacks, floating panes and docks, with their sizes | stay |
| Hidden docks, fullscreen, sync mode, the focused pane of each tab | stay |
| The Zellij Remote bridge | keeps running and connected, as the program it was started from: **Restart** updates it |
| `zellij subscribe` and `zellij events` (eg. panes open on the phone) | go on in the new server |
| Whether the session is shared on the web | stays, browsers connect again |
| Panes hidden behind another one (eg. by an in-place pane) | come back as floating panes |
| Panes whose program ended | come back with what it wrote, waiting to run it again |
| Plugins | start again, without what they had not saved |
| Images in panes, text selections, search | are gone until the program draws them again |

A server that is older than this feature cannot hand its sessions over: `zellij handoff` says so and
leaves it alone. Attached terminals run the new server but keep the code of the old client until
they are attached again.

## If something fails

The old server goes on until the new one runs and has everything. If the new one does not start,
or the layout cannot be saved, the session stays where it was, and `zellij handoff` prints why.
After that, the old server ends; if the new one crashed right then, the programs would end with it.

## How it works

1. The old server starts the new one (`zellij --server`, with the folder of the handoff in
   `ZELLIJ_HANDOFF_FOLDER`) and waits until it is ready.
2. It suspends the console host of each pane, so that nothing is written meanwhile, and handles
   what they wrote before.
3. It writes the layout, each pane's contents and modes as terminal output that brings them back,
   and handles to each terminal, valid in the new server.
   What a layout has no place for (`View`: hidden docks, fullscreen and so on) goes with them, as
   do handles to the processes the session owns, eg. the bridge, and to their pipes.
4. It tells the clients, and ends without closing anything. The console hosts live on, as the new
   server has their handles too.
5. The new server listens in its place, starts the session with that layout, takes the terminals
   over and resumes their console hosts. The clients attach again.

The code is in `zellij-server/src/handoff.rs` and `zellij-utils/src/handoff.rs`.
