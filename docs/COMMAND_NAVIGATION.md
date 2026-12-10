# Command navigation

Zellij keeps track of where each command you ran starts in a terminal pane, so you can jump
between commands in the scrollback and pull out the output of the last one.

## How commands are detected

1. **OSC 133 shell integration.** If the shell emits OSC 133 prompt markers (`A`/`P` prompt,
   `B`/`I` input, `C` output, `D` end), those are used. They give exact boundaries.
2. **Enter key fallback.** Most shells on Windows (PowerShell, cmd) don't emit OSC 133 by
   default. For them, Zellij marks the line the cursor is on whenever you press Enter (with no
   modifiers) in a pane outside the alternate screen. A long command that wraps is marked on the
   row it starts on. The mark belongs to the line rather than to a column, so it survives the
   shell or ConPTY repainting that line. Once a pane has seen an OSC 133 marker, it uses only
   OSC 133 markers.

With the Enter fallback, a command's output is everything between its command line and the next
marked line (or the current prompt). A command with no output, eg. `cd`, is skipped, so "last
command output" means the output of the most recent command that printed something.

## Actions

| Action                   | Default key (scroll mode) | Description                                        |
|--------------------------|---------------------------|----------------------------------------------------|
| `ScrollToPreviousPrompt` | `[`                       | Scroll so the previous command is at the top       |
| `ScrollToNextPrompt`     | `]`                       | Scroll so the next command is at the top           |
| `CopyLastCommandOutput`  | `c`                       | Copy the last command's output to the clipboard    |
| `OpenLastCommandOutput`  | `P`                       | Open the last command's output in a pager in place |

All four are also in the command palette ("Scroll to previous command", "Scroll to next command",
"Copy last command output", "Open last command output in pager").

`OpenLastCommandOutput` writes the output to a temporary file and opens it in the pager. Where
the pager opens is set by `command_output_pager_placement` (or "Set command output pager
placement" in the command palette):

- `pane` (default): in place of the focused pane. The pane comes back when the pager closes.
- `fullscreen`: in place of the focused pane, made fullscreen in the tab. The layout comes back
  when the pager closes (a pane that was already fullscreen stays fullscreen).
- `floating`: in a floating pane covering 90% of the tab, centered. The focused pane stays as it is.

The pager pane keeps its bottom row for a hint line ("LAST COMMAND OUTPUT" and the pager's keys:
`Space`/`Enter`/`q` for more, `Space`/`b`/`/`/`q` for less, `Ctrl-d/u`, `/`, `:q` for nvim,
`Ctrl-f`/`Ctrl-q` for edit). The hint line is shown whether or not pane frames are on.

## The right-click menu

Right clicking the text of a terminal pane (with nothing selected) opens the pane menu, which
acts on the command under the pointer: its prompt, command line or output.

| Item                     | What it does                                                    |
|--------------------------|-----------------------------------------------------------------|
| Run again                | Types the command into the command line again and runs it      |
| Copy output              | Copies the command's output to the clipboard                    |
| Select output            | Selects the command's output                                    |
| Open output in editor    | Writes the output to a temporary file, opens it in `path_editor` |
| Open folder in new tab   | Opens a new tab in the folder the command ran in               |
| Previous command         | Scrolls so the command before it is at the top                 |
| Next command             | Scrolls so the command after it is at the top                  |

Items that can't be done there are left out, eg. the output items on a command with no output,
or every command item where no command was detected. "Run again" with the Enter fallback needs
a prompt it recognizes (PowerShell `PS C:\path> `, cmd `C:\path>`, or one ending in `$ `, `# `,
`% `, `> `). "Open folder in new tab" uses the folder the shell reported (OSC 7) when the command
started, else the folder the pane's shell is in now.

The items are `CommandBlock "RunAgain"`, `"CopyOutput"`, `"SelectOutput"`, `"OpenOutput"`,
`"OpenFolder"`, `"Previous"` and `"Next"` in the `context_menu` `pane` section. Bound to a key (or
from the command palette), `CommandBlock` acts on the last command with output in the focused
pane.

Since right clicking without a selection opens the menu by default (`pane_right_click
"copy-menu"`), "Paste" is the first item of the menu. Set `pane_right_click "copy-paste"` to
paste on right click instead.

## Choosing the pager

From the command palette, pick "Set command output pager" and choose `auto`, `more`, `nvim` or
`edit`. The choice applies right away and is saved to the config file. Or set it in the config:

```kdl
// auto (default): the first one installed of more, nvim and edit
command_output_pager "auto"

// or one of them
command_output_pager "nvim"

// or any other pager command
command_output_pager "less -R"
```

- `nvim` (and `vim`/`vi`) are opened read-only (`-R`).
- With `more`, `q` closes the viewer right away. `more` also exits by itself at the end of its
  input, which would make the last page disappear, so the pane then stays open with `q` / `Enter` /
  `Esc` close hints. Those keys close the pane and bring the original back. They don't re-run the
  pager or drop to a shell.
