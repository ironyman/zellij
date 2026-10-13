# Path detection

Zellij finds the paths of files and folders that exist in the text of a terminal pane, so you can
jump between them in the scrollback and open them, `cd` into them, copy them or type them into the
command line. By default it does so in scroll mode:

```kdl
path_detection "scroll"  // the default, or "buffer", or "off"
path_editor "auto"       // or "nvim", "edit", "code", "zed", "hx", any editor command
```

- `scroll` detects paths while the pane is scrolled back or the client is in scroll mode.
- `buffer` detects them all the time, including while the pane is not scrolled back (except while
  an app uses the alternate screen, eg. an editor).
- `off` never does (and right clicks go to the pane as before).

Both settings are also in the command palette.

## What counts as a path

A word in the text (or a quoted run of text, which can have spaces) is a path if it exists on
disk. Relative paths are looked up in the working directory of the pane's shell: the one it
reports with OSC 7 (see `shell_integration`) or else the working directory of its process. `~/`
is the home folder, and on Windows `/c/Users` (Git Bash style) is `C:/Users`.

Punctuation around a path is left out, eg. in `(see src/main.rs).`. A location after it is kept
and used to open the file at that line and column: `src/main.rs:12:5` (compilers, `grep -n`) and
`src\main.cpp(12,5)` (MSVC). URLs, options (`--foo`), numbers and versions are not paths, and
neither are Windows device names like `con` and `nul`.

Paths are underlined. The selected one is highlighted like the current search result.

## How it stays fast

Only the lines that are looked at are scanned: the visible ones when the pane renders, and the
ones a jump scrolls past, one line at a time. A line is scanned again only when its text or the
working directory changes, and each candidate is checked on disk once. Both caches expire after
10 seconds so that files created or deleted later are noticed.

## Actions

| Action                    | Default key (scroll mode) | Description                                                 |
|---------------------------|---------------------------|-------------------------------------------------------------|
| `DetectedPath "Previous"` | `p`                       | Select the previous path, scrolling up to it if needed      |
| `DetectedPath "Next"`     | `n`                       | Select the next path, scrolling down to it if needed        |
| `DetectedPath "Hint"`     | `f`                       | Tag each path on screen; typing a tag selects its path      |
| `DetectedPath "Open"`     | `o`                       | Open a file in `path_editor`, a folder in yazi              |
| `DetectedPath "Cd"`       | `g`                       | Run `cd` into the folder (or the file's folder) in the pane |
| `DetectedPath "Copy"`     | `y`                       | Copy the path to the clipboard                              |
| `DetectedPath "Insert"`   | `i`                       | Type the path into the pane's command line (without Enter)  |
| `DetectedPath "Menu"`     | `Ctrl k`                  | Show a menu of all that can be done with the path           |

`f` works like the link hints of vim-style browser extensions: each path on screen gets a tag
of letters and digits over its start (`a`, `s`, `d`... - two characters each once there are
more than 36 paths), and typing a tag selects its path, for `o` to open it, `g` to cd into it and so on.
While the tags are shown, every key goes to them: typing narrows them down to the ones that start
with what was typed, `Backspace` takes back a character, `Enter` selects the first one left, and
`Esc` (or any other key that is not a character) removes the tags. A character no tag goes on
with is ignored.

`F1` in scroll mode lists all the keys of scroll mode (in the command palette). `Enter` there
does what the selected key does; `Esc` goes back to scroll mode.

With no path selected, `Previous` starts at the bottom of the screen and `Next` at the top.
`Open`, `Cd`, `Copy`, `Insert` and `Menu` act on the selected path, or else on the last path on
screen above the prompt (the most recent output). `Cd`, `Copy` and `Insert` use the absolute
path, quoted if it has spaces or other characters a shell would act on.

Files open in a floating pane covering most of the tab, at the line and column of the path if it
had them. With `path_editor "auto"` that is the first one installed of nvim, edit and code. GUI
editors (code, zed, cursor, subl, notepad, ...) open in their own window instead. Folders open
in yazi in a floating pane, or in the editor if yazi is not installed.

## The menu of a path

`Ctrl k` in scroll mode, or right clicking a path (in any mode, unless the app in the pane uses
the mouse itself), shows a menu of the path in the command palette:

- Open in the default (`o`, as above), and in the others installed of nvim, edit, VS Code, Zed,
  Helix and yazi (`2`, `3`, ...). yazi shows a file in its folder.
- Cd into it, or into its folder for a file (`g`)
- Copy the path (`y`), or the path with its line and column (`l`) if it had them
- Type it into the command line (`i`)

`Enter` does the selected one, and the key next to an entry does that entry. `Esc` closes the
menu, back to scroll mode if it was opened from there. Right clicking finds paths in the text
where you click whether or not the paths are underlined there (eg. with `path_detection "scroll"`
in normal mode); right clicking anything else does what it did before.

All eight actions are also in the command palette. To use them outside scroll mode (eg. with
`path_detection "buffer"`), bind them in normal mode, eg.:

```kdl
keybinds {
    normal {
        bind "Alt y" { DetectedPath "Previous"; SwitchToMode "Scroll"; }
        bind "Alt u" { DetectedPath "Menu"; }
    }
}
```
