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
disk. Relative paths are looked up in the folders they may be relative to, the most likely first
(see [Where relative paths are looked up](#where-relative-paths-are-looked-up)). `~/` is the
home folder, and on Windows `/c/Users` (Git Bash style) is `C:/Users`. Text that is an OSC 8
hyperlink to a `file://` URI (`ls --hyperlink`, `eza --hyperlink`, `fd --hyperlink`,
`rg --hyperlink-format`) is the file it links to, whatever the text says.

Punctuation around a path is left out, eg. in `(see src/main.rs).`. A location after it is kept
and used to open the file at that line and column: `src/main.rs:12:5` (compilers, `grep -n`) and
`src\main.cpp(12,5)` (MSVC). URLs, options (`--foo`), numbers and versions are not paths, and
neither are Windows device names like `con` and `nul`.

Paths are underlined. The selected one is highlighted like the current search result.

## Where relative paths are looked up

The working directory of the shell now is often not where a relative path in its output is
relative to: the shell may have `cd`'d elsewhere since, or the command listed another folder
(`ls src`, `ls -R`, `Get-ChildItem C:\src`). So a relative path is looked up in these folders, in
this order, and is the first file or folder of that name that exists:

1. **The folder of the nearest header above it** in the output of its command: `src/foo:`
   (`ls -R`, or `ls` of several folders), `Directory: C:\src` (PowerShell's `Get-ChildItem`) or
   `Directory of C:\src` (cmd's `dir`). A header relative to the command's working directory is
   looked up there, and a "header" that is not a folder that exists is passed over.
2. **The folders in the command line** that printed it: the words of the command that are
   folders that exist (in the command's working directory), eg. `src` of `ls src`, `foo` of
   `cd foo && ls`, `bar` of `gci -Path bar` or `--directory=bar`, and `src/` of `ls src/*.rs`.
   Options (`-la`) are not.
3. **The working directory of the shell when that command ran.**
4. **The working directory of the shell now.**

1 to 3 come from shell integration: the OSC 133 markers that the shell writes around its prompt
(`A`), its command line (`B`) and the output of the command (`C`, then `D` at its end), and the
working directory it reports with OSC 7. Every marker remembers the last working directory
reported before it (or else the working directory of the shell's process), so the output of a
command, which follows its `C` marker, is looked up where that command ran however far the shell
has gone since. Without the markers only headers (1) and the working directory now (4) are used.

`grep -r x src` prints `src/a.rs`, relative to the working directory rather than `src`: it is
not in `src/src`, so it is found in 3. Only when a path exists in more than one of these folders
does the order choose, eg. `ls src` printing `main.rs` while there is a `main.rs` next to `src`
too: the one in `src` is the one found.

Output from a remote shell (`ssh`) is looked up on this computer, so only paths that happen to
exist here are found.

## How it stays fast

Only the lines that are looked at are scanned: the visible ones when the pane renders, and the
ones a jump scrolls past, one line at a time. A line is scanned again only when its text or the
folders it is looked up in change, and each candidate is checked on disk once. Both caches
expire after 10 seconds so that files created or deleted later are noticed.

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
| `DetectedPath "Choose"`   | `Enter`                   | The menu of the selected path, or else back to normal mode  |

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

## Implementation

The detection is in `zellij-server/src/panes/detected_paths.rs`. Its state is a `PathDetector`
in each pane's `Grid`, and its tests are in `zellij-server/src/panes/unit/detected_paths_tests.rs`.

### Finding the paths in a line

`Grid::detected_paths_in_line_of(row)` finds the paths in the logical line (a line and the rows
it wraps into) that viewport row `row` is part of:

1. `Grid::path_bases` works out the folders to look relative paths up in (below).
2. `PathDetector::hits_in(text, bases)` returns the paths in the text of the line. The result is
   cached by the folders, then by the text (`lines: HashMap<Rc<[PathBuf]>, HashMap<String, _>>`),
   so the same text in the output of commands run in different folders is scanned for each.
   `scan_line` splits the text into words and quoted runs, and `find` looks each one up: an
   absolute path as it is, a relative one in each of the folders in turn until it exists.
   Whether a path exists (and is a folder) is cached in `candidates`.
3. OSC 8 hyperlinks are added on top. While the text of the line is put together, the runs of
   characters with the same `LinkAnchor::Start(index)` are noted. `file_link_hit` takes the URI
   of each from the pane's `LinkHandler` (`LinkHandler::uri`) and decodes a `file://` one with
   `parse_osc7_path`. If that file exists, it replaces whatever paths were found in the text of
   the link. Links are not part of the cached text, so they are looked at every time (lines
   without links cost nothing more).

### The working directory of a command

`Osc133Marker` (in `grid.rs`) has a `cwd: Option<Rc<PathBuf>>`. When the shell writes an OSC 133
marker, the grid stores `PathDetector::shell_cwd()` in it: the last working directory reported
with OSC 7 (`PathDetector::reported_cwd`, set by `shell_reported_cwd` when the grid parses OSC 7,
with Git Bash's `/c/...` turned into `C:/...`), or else the working directory of the shell's
process (`PathDetector::cwd`, kept up to date by `TerminalPane::update_path_detection_cwd`).
The markers are stored on the rows they are written on, so they move with the scrollback and
when the pane's rows are rewrapped. The working directory then stays with the output of its
command, and nothing else needs to be kept in step with the scrollback.

### Where a line came from

`Grid::line_origin(first_line, row_count)` goes up from the last row of the line, one row at a
time, for at most `MAX_ORIGIN_ROWS` (2000) rows, and returns a `LineOrigin`:

- `headers`: the folder headers it passes, nearest first (at most `MAX_HEADERS`), until it
  reaches the `C` marker of the command. To keep this cheap, `may_be_directory_header` reads
  only the first and last characters of a row that is not blank (`D...` or `...:`). Only for
  those does `directory_header` look at the text of the whole logical line. The line itself is
  not its own header.
- The markers on each row, last first, decide the rest:
  - `C` (the output starts here): the line is output of the command, and `cwd` is the marker's.
    Going on up, the next marker is the `B` of its command line, and `command` is the text
    between `B` and `C` (`Grid::text_between`). Any other marker means that the command line
    was not marked, and there is no `command`.
  - `B` first: if it is on the line's own rows, the line is a command line, typed in `cwd`
    (no headers apply). If not, the shell marks no `C`: the line is output of the command on
    `B`'s line, and `command` is the rest of that line.
  - `A` or `D` first: the line is neither output nor a command line. It is looked up in that
    marker's `cwd`.

`LineOrigin::bases` turns that into the list of folders: the first header that is a folder
(`existing_folder`, relative to the command's working directory), the folders among the
`command_words` (at most `MAX_COMMAND_FOLDERS` of its first `MAX_COMMAND_WORDS` words), the
command's working directory and the working directory now, without repeats. `command_words`
splits the command line like a shell: at blanks and `; & | ( ) < >`, with quotes taken off. It
keeps the value of `name=value` and the folder part of a glob, and leaves out words that start
with `-`.

### Costs

- Going up is at most 2000 row lookups for each line looked at. Most of the time it stops at
  the line's command, a few rows up. Without OSC 133 markers it stops after `MAX_HEADERS`
  headers.
- The folders for a line are a handful of `stat`s, cached with the rest in `candidates`.
- A word that is not a path is looked up in each of the folders (a few `stat`s instead of
  one), also cached.
