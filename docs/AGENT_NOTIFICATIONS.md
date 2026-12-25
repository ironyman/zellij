# Agent notifications

What Zellij does when an AI agent in a pane changes status: a desktop notification, a sound, its
tab blinking, going to it, a command of yours... Each status change (a trigger) has its own
actions, for one pane, for every agent of a kind (eg. every Claude) or for every agent.

## The page

In the **Agent status** page, right-click an agent and pick **Notifications…**. The page is a grid:
a row per trigger, a column per action.

| Key | What it does |
| --- | --- |
| arrows | pick a trigger and an action |
| Space, Enter or a click | turn the action on or off; the next sound (it is played); edit the command |
| Shift Space | the sound before |
| Backspace | turn the action off (no sound, no command) |
| Tab, Shift Tab | whose rules are shown: this pane, every agent of its kind, every agent |
| x or Del | the trigger follows the broader rules again |
| X | all the triggers follow the broader rules again |
| n | nothing at all on this trigger, whatever the broader rules say |
| p | play the trigger's sound |

A dim row has no rules of its own in the scope shown: it follows broader ones, named at its end.
Changing it gives it rules of its own, starting from what it does now. Changes are saved at once.

## Triggers

| Name | When |
| --- | --- |
| `started` | the agent starts working |
| `needs_you` | it is blocked on a permission or a question |
| `done` | it finished its turn |
| `failed` | its turn failed |
| `interrupted` | its turn was interrupted |
| `exited` | it exited |

## Actions

| Name | What |
| --- | --- |
| `desktop` | a desktop notification; clicking it goes to the pane, see below. Only for `needs_you`, `done` and `failed` |
| `sound="<name>"` | a sound Zellij makes itself: `ding`, `chime`, `pop`, `knock`, `bell`, `success`, `error`, `alert`, `tick` or `soft` |
| `blink_tab` | the tab blinks until you look at it |
| `flash_tab` | the tab flashes once, as for a bell |
| `flash_pane` | the pane's frame flashes once |
| `bell` | a bell to the terminal Zellij runs in |
| `terminal` | a notification through the terminal Zellij runs in (works over SSH) |
| `notice` | a notice in the corner of Zellij, naming the pane and its tab |
| `focus` | go to the pane |
| `speak` | say it aloud: "Claude is done" |
| `command="<command>"` | run a command, see below |

The sounds and the speech play on the machine the session runs on.

While you look at the pane (it is focused, and so is the terminal window), only the command runs.
`when_focused true` does the rest too.

## Desktop notifications

The Zellij app (`zellij terminal`) shows them while it runs, for every session.

Without it, on Windows, the client in a terminal (Windows Terminal, a console window...) shows
them. Clicking one:

1. brings the window of that terminal to the front;
2. selects Zellij's tab, in Windows Terminal;
3. goes to the agent's tab and pane.

A notification goes away when you look at the pane, when the agent goes on, and when the client
detaches. A detached session, or one attached only over SSH, shows none. If a tab of Windows
Terminal is split, or has a name you gave it, its tab is not selected.

On Linux and macOS only the app shows them; the `terminal` action works in any terminal.

## Which rules apply

The most specific ones that have the trigger: the pane's, then its kind of agent's, then every
agent's, then Zellij's default (`desktop` for `needs_you`; `desktop` and `blink_tab` for `done` and
`failed`). They are not added up: the first that has the trigger decides all of its actions. A
trigger with no actions does nothing, and hides the broader rules.

By default, `attention.desktop_notifications` in the config decides which desktop notifications are
shown. Once a trigger has rules of your own, `desktop` decides.

## The file

The rules of every agent and of each kind of agent are in `agent_notifications.kdl`, in the config
folder. Sessions read it again when it changes. A pane's rules are kept by its session, until the
pane closes.

```kdl
when_focused false   // act also when you look at the pane
min_turn_secs 0      // "done" only for turns that took at least this long
volume 70            // of the sounds, 0 to 100
all {
    needs_you "desktop" "blink_tab" sound="knock"
    done "desktop" "blink_tab" sound="ding"
}
agent "claude" {
    done "notice" sound="chime"
    interrupted
}
```

## Commands

A `command` runs in the shell (`cmd /C` on Windows, `sh -c` elsewhere), with:

| Variable | What |
| --- | --- |
| `ZELLIJ_AGENT` | the agent, eg. `claude` |
| `ZELLIJ_AGENT_EVENT` | the trigger, eg. `needs_you` |
| `ZELLIJ_AGENT_PANE_ID` | the pane's id |
| `ZELLIJ_AGENT_SESSION` | the session |
| `ZELLIJ_AGENT_TAB` | the tab's name |
| `ZELLIJ_AGENT_TITLE` | the pane's title |
| `ZELLIJ_AGENT_TEXT` | what the agent says, eg. what it asks permission for |

## From the command line

```sh
zellij action set-agent-notifications agent:claude 'done "desktop" sound="chime"' 'needs_you "notice" "speak"'
zellij action set-agent-notifications pane:3 'done "focus"'
zellij action set-agent-notifications all --clear
zellij action play-notification-sound ding
```

The rules given replace all of the target's.
