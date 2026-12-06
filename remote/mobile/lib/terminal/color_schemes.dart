// The terminal's color schemes: its 16 colors, and the text and background of a pane that sets
// none. (Zellij draws in its own theme's colors where it picks them: these are the rest.)

import 'package:flutter/painting.dart';
import 'package:xterm/xterm.dart';

import 'terminal_look.dart';

class TerminalColors {
  const TerminalColors(this.id, this.name, this.theme);
  final String id;
  final String name;
  final TerminalTheme theme;

  Color get background => theme.background;
  Color get foreground => theme.foreground;

  /// The 16 colors, in order (black to bright white).
  List<Color> get palette => [
        theme.black, theme.red, theme.green, theme.yellow,
        theme.blue, theme.magenta, theme.cyan, theme.white,
        theme.brightBlack, theme.brightRed, theme.brightGreen, theme.brightYellow,
        theme.brightBlue, theme.brightMagenta, theme.brightCyan, theme.brightWhite,
      ];

  static TerminalColors byId(String id) => colorSchemes.firstWhere((s) => s.id == id, orElse: () => colorSchemes.first);
}

/// A theme from its background, text and 16 colors (black to bright white).
TerminalTheme _theme(int background, int foreground, List<int> colors) {
  final fg = Color(0xFF000000 | foreground);
  Color c(int i) => Color(0xFF000000 | colors[i]);
  return TerminalTheme(
    // (see-through: the block is painted over the character under it)
    cursor: fg.withAlpha(0x99),
    selection: fg.withAlpha(0x55),
    foreground: fg,
    background: Color(0xFF000000 | background),
    black: c(0),
    red: c(1),
    green: c(2),
    yellow: c(3),
    blue: c(4),
    magenta: c(5),
    cyan: c(6),
    white: c(7),
    brightBlack: c(8),
    brightRed: c(9),
    brightGreen: c(10),
    brightYellow: c(11),
    brightBlue: c(12),
    brightMagenta: c(13),
    brightCyan: c(14),
    brightWhite: c(15),
    searchHitBackground: const Color(0xFFFFFF2B),
    searchHitBackgroundCurrent: const Color(0xFF31FF26),
    searchHitForeground: const Color(0xFF000000),
  );
}

final colorSchemes = <TerminalColors>[
  const TerminalColors('classic', 'Classic', TerminalLook.theme),
  TerminalColors('tango', 'Tango', _theme(0x000000, 0xD3D7CF, [
    0x2E3436, 0xCC0000, 0x4E9A06, 0xC4A000, 0x3465A4, 0x75507B, 0x06989A, 0xD3D7CF,
    0x555753, 0xEF2929, 0x8AE234, 0xFCE94F, 0x729FCF, 0xAD7FA8, 0x34E2E2, 0xEEEEEC,
  ])),
  TerminalColors('solarized_dark', 'Solarized Dark', _theme(0x002B36, 0x839496, [
    0x073642, 0xDC322F, 0x859900, 0xB58900, 0x268BD2, 0xD33682, 0x2AA198, 0xEEE8D5,
    0x002B36, 0xCB4B16, 0x586E75, 0x657B83, 0x839496, 0x6C71C4, 0x93A1A1, 0xFDF6E3,
  ])),
  TerminalColors('gruvbox_dark', 'Gruvbox Dark', _theme(0x282828, 0xEBDBB2, [
    0x282828, 0xCC241D, 0x98971A, 0xD79921, 0x458588, 0xB16286, 0x689D6A, 0xA89984,
    0x928374, 0xFB4934, 0xB8BB26, 0xFABD2F, 0x83A598, 0xD3869B, 0x8EC07C, 0xEBDBB2,
  ])),
  TerminalColors('nord', 'Nord', _theme(0x2E3440, 0xD8DEE9, [
    0x3B4252, 0xBF616A, 0xA3BE8C, 0xEBCB8B, 0x81A1C1, 0xB48EAD, 0x88C0D0, 0xE5E9F0,
    0x4C566A, 0xBF616A, 0xA3BE8C, 0xEBCB8B, 0x81A1C1, 0xB48EAD, 0x8FBCBB, 0xECEFF4,
  ])),
  TerminalColors('one_dark', 'One Dark', _theme(0x282C34, 0xABB2BF, [
    0x282C34, 0xE06C75, 0x98C379, 0xE5C07B, 0x61AFEF, 0xC678DD, 0x56B6C2, 0xABB2BF,
    0x5C6370, 0xE06C75, 0x98C379, 0xE5C07B, 0x61AFEF, 0xC678DD, 0x56B6C2, 0xFFFFFF,
  ])),
  TerminalColors('tomorrow_night', 'Tomorrow Night', _theme(0x1D1F21, 0xC5C8C6, [
    0x1D1F21, 0xCC6666, 0xB5BD68, 0xF0C674, 0x81A2BE, 0xB294BB, 0x8ABEB7, 0xC5C8C6,
    0x969896, 0xCC6666, 0xB5BD68, 0xF0C674, 0x81A2BE, 0xB294BB, 0x8ABEB7, 0xFFFFFF,
  ])),
  TerminalColors('dracula', 'Dracula', _theme(0x282A36, 0xF8F8F2, [
    0x21222C, 0xFF5555, 0x50FA7B, 0xF1FA8C, 0xBD93F9, 0xFF79C6, 0x8BE9FD, 0xF8F8F2,
    0x6272A4, 0xFF6E6E, 0x69FF94, 0xFFFFA5, 0xD6ACFF, 0xFF92DF, 0xA4FFFF, 0xFFFFFF,
  ])),
  TerminalColors('monokai', 'Monokai', _theme(0x272822, 0xF8F8F2, [
    0x272822, 0xF92672, 0xA6E22E, 0xF4BF75, 0x66D9EF, 0xAE81FF, 0xA1EFE4, 0xF8F8F2,
    0x75715E, 0xF92672, 0xA6E22E, 0xF4BF75, 0x66D9EF, 0xAE81FF, 0xA1EFE4, 0xF9F8F5,
  ])),
];
