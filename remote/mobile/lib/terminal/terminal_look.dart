// The look of the terminal screen: white on pure black, its 16 colors, and the
// colors of the extra keys and the pane drawer.

import 'package:flutter/material.dart';
import 'package:xterm/xterm.dart';

/// The fonts monospace text falls back to, in the terminal and wherever the app shows terminal
/// output, for the characters the system's fonts lack (eg. Claude Code's ⏵ ⏺ ✻, math, Nerd Font
/// icons): bundled with the app (see pubspec.yaml), then the system's emoji and text.
/// Characters meant to fill their cell (box drawing, blocks, braille, Powerline separators) are
/// drawn as shapes by the terminal instead (see packages/xterm).
class TerminalFonts {
  static const fallback = [
    'TerminalSymbols2',
    'TerminalSymbols',
    'TerminalMath',
    'TerminalNerdSymbols',
    'Noto Color Emoji',
    'monospace',
    'sans-serif',
  ];
}

class TerminalLook {
  static const black = Color(0xFF000000);
  static const white = Color(0xFFFFFFFF);

  /// The text of a key while its modifier is on.
  static const keyActiveText = Color(0xFFFF0000);

  /// A key's background while it is held.
  static const keyPressed = Color(0xFF9E9E9E);

  /// The current pane in the drawer.
  static const drawerSelected = Color(0xFF2B2B2B);
  static const dim = Color(0xFF8A8A8A);
  static const divider = Color(0xFF1F1F1F);

  /// One row of extra keys.
  static const keyRowHeight = 37.5;

  /// The 16 colors, white on black.
  static const theme = TerminalTheme(
    // (see-through: the block is painted over the character under it)
    cursor: Color(0x99FFFFFF),
    selection: Color(0x66FFFFFF),
    foreground: Color(0xFFFFFFFF),
    background: Color(0xFF000000),
    black: Color(0xFF000000),
    red: Color(0xFFCD0000),
    green: Color(0xFF00CD00),
    yellow: Color(0xFFCDCD00),
    blue: Color(0xFF6495ED),
    magenta: Color(0xFFCD00CD),
    cyan: Color(0xFF00CDCD),
    white: Color(0xFFE5E5E5),
    brightBlack: Color(0xFF7F7F7F),
    brightRed: Color(0xFFFF0000),
    brightGreen: Color(0xFF00FF00),
    brightYellow: Color(0xFFFFFF00),
    brightBlue: Color(0xFF5C5CFF),
    brightMagenta: Color(0xFFFF00FF),
    brightCyan: Color(0xFF00FFFF),
    brightWhite: Color(0xFFFFFFFF),
    searchHitBackground: Color(0xFFFFFF2B),
    searchHitBackgroundCurrent: Color(0xFF31FF26),
    searchHitForeground: Color(0xFF000000),
  );

  /// The app's dark theme, turned all black, for the terminal screen and its sheets.
  static ThemeData material(ThemeData base) {
    final colors = base.colorScheme.copyWith(
      brightness: Brightness.dark,
      surface: black,
      onSurface: white,
      surfaceContainerLow: const Color(0xFF111111),
      surfaceContainer: const Color(0xFF161616),
      surfaceContainerHigh: const Color(0xFF1C1C1C),
      surfaceContainerHighest: const Color(0xFF242424),
      outlineVariant: const Color(0xFF333333),
    );
    return ThemeData(
      colorScheme: colors,
      brightness: Brightness.dark,
      useMaterial3: true,
      scaffoldBackgroundColor: black,
      canvasColor: black,
      dividerColor: divider,
      drawerTheme: const DrawerThemeData(backgroundColor: black, shape: RoundedRectangleBorder()),
      bottomSheetTheme: const BottomSheetThemeData(backgroundColor: Color(0xFF111111)),
      popupMenuTheme: const PopupMenuThemeData(color: Color(0xFF1C1C1C)),
    );
  }
}
