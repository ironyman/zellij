// How panes are shown and typed into, kept on the device for every pane: the terminal settings.

import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:xterm/xterm.dart';

import 'color_schemes.dart';
import 'extra_keys.dart';
import 'terminal_look.dart';

/// How a pane, which keeps the size it has on the host, is fitted to the phone.
enum TerminalFit {
  /// All of it on the screen.
  screen('Fit screen'),

  /// As wide as the screen, scrolling up and down.
  width('Fit width'),

  /// Its text at the chosen size, scrolling both ways.
  original('Original size'),

  /// The pane resized on the host to what fits the screen at the chosen text size, as if Zellij
  /// were attached from a terminal this size (the tab on the computer shrinks to it too).
  resize('Resize pane');

  const TerminalFit(this.label);
  final String label;
}

/// The height of a row of extra keys.
enum KeyHeight {
  compact('Compact', 32),
  normal('Normal', TerminalLook.keyRowHeight),
  tall('Tall', 44);

  const KeyHeight(this.label, this.pixels);
  final String label;
  final double pixels;
}

/// How fast a held key (an arrow, backspace) repeats.
enum KeyRepeat {
  slow('Slow', 130),
  normal('Normal', 80),
  fast('Fast', 45);

  const KeyRepeat(this.label, this.every);
  final String label;

  /// Milliseconds between repeats.
  final int every;
}

enum CursorStyle {
  block('Block', TerminalCursorType.block),
  underline('Underline', TerminalCursorType.underline),
  bar('Bar', TerminalCursorType.verticalBar);

  const CursorStyle(this.label, this.type);
  final String label;
  final TerminalCursorType type;
}

/// What a double tap on the terminal, or a volume button, does: zoom (a double tap only),
/// nothing, or press one of [keyCatalog]'s keys (its id).
class GestureAction {
  const GestureAction._(this.value);
  static const zoom = GestureAction._('zoom');
  static const none = GestureAction._('none');
  GestureAction.key(ExtraKey key) : value = key.id;

  final String value;

  ExtraKey? get key => keyById[value];

  String get label => switch (value) {
        'zoom' => 'Zoom in or back',
        'none' => 'Nothing',
        _ => key?.description ?? 'Nothing',
      };

  static GestureAction parse(Object? json, GestureAction fallback) {
    if (json is! String) return fallback;
    if (json == 'zoom' || json == 'none' || keyById.containsKey(json)) return GestureAction._(json);
    return fallback;
  }

  @override
  bool operator ==(Object other) => other is GestureAction && other.value == value;

  @override
  int get hashCode => value.hashCode;
}

class ViewSettings extends ChangeNotifier {
  ViewSettings._();

  /// The one copy, loaded once.
  static final instance = ViewSettings._();

  static const _storageKey = 'terminal.view.v1';
  static const _storage = FlutterSecureStorage();

  // appearance

  TerminalFit fit = TerminalFit.screen;

  /// The size of the text at [TerminalFit.original] (other fits scale it).
  double fontSize = 14;

  /// The height of a line, in times the text size.
  double lineHeight = 1.2;
  String colorScheme = 'classic';
  CursorStyle cursor = CursorStyle.block;

  /// No title bar, and no system bars.
  bool fullScreen = false;

  // extra keys

  /// Rows of extra keys under the terminal: 0 (none: only the line to type), 1 or 2.
  int keyRows = 2;

  /// Groups side by side in a row.
  int groupsPerRow = 2;
  List<KeyGroup> keyGroups = defaultGroups;
  KeyHeight keyHeight = KeyHeight.normal;
  KeyRepeat keyRepeat = KeyRepeat.normal;
  bool haptics = true;

  // gestures and buttons

  GestureAction doubleTap = GestureAction.zoom;
  GestureAction volumeUp = GestureAction.none;
  GestureAction volumeDown = GestureAction.none;

  // keyboard

  /// The keyboard's autocorrect, suggestions and voice typing, typing into the terminal.
  bool keyboardSuggestions = true;

  TerminalColors get colors => TerminalColors.byId(colorScheme);

  /// The text, as the terminal draws it (and measures its cells).
  TerminalStyle get textStyle => TerminalStyle(
        fontSize: fontSize,
        height: lineHeight,
        fontFamilyFallback: TerminalFonts.fallback,
      );

  KeyBarStyle get keyBarStyle =>
      KeyBarStyle(rowHeight: keyHeight.pixels, repeatEvery: keyRepeat.every, haptics: haptics);

  bool _loaded = false;

  Future<void> load() async {
    if (_loaded) return;
    _loaded = true;
    try {
      final text = await _storage.read(key: _storageKey);
      if (text == null) return;
      final json = jsonDecode(text) as Map<String, dynamic>;
      fit = TerminalFit.values.asNameMap()[json['fit']] ?? fit;
      fontSize = (json['fontSize'] as num?)?.toDouble() ?? fontSize;
      lineHeight = ((json['lineHeight'] as num?)?.toDouble() ?? lineHeight).clamp(1.0, 1.6);
      colorScheme = json['colorScheme'] as String? ?? colorScheme;
      cursor = CursorStyle.values.asNameMap()[json['cursor']] ?? cursor;
      fullScreen = json['fullScreen'] as bool? ?? fullScreen;
      // (before groups: 'keys' was none, one or two rows)
      keyRows = (json['keyRows'] as int? ?? switch (json['keys']) { 'none' => 0, 'one' => 1, _ => keyRows })
          .clamp(0, 2);
      groupsPerRow = (json['groupsPerRow'] as int? ?? groupsPerRow).clamp(1, 3);
      if (json['keyGroups'] is List) {
        keyGroups = [for (final group in json['keyGroups'] as List) ?KeyGroup.fromJson(group)];
      }
      keyHeight = KeyHeight.values.asNameMap()[json['keyHeight']] ?? keyHeight;
      keyRepeat = KeyRepeat.values.asNameMap()[json['keyRepeat']] ?? keyRepeat;
      haptics = json['haptics'] as bool? ?? haptics;
      doubleTap = GestureAction.parse(json['doubleTap'], doubleTap);
      volumeUp = GestureAction.parse(json['volumeUp'], volumeUp);
      volumeDown = GestureAction.parse(json['volumeDown'], volumeDown);
      keyboardSuggestions = json['keyboardSuggestions'] as bool? ?? keyboardSuggestions;
      notifyListeners();
    } catch (_) {
      // (unreadable settings: the defaults)
    }
  }

  void update(void Function(ViewSettings settings) change) {
    change(this);
    notifyListeners();
    _storage.write(
      key: _storageKey,
      value: jsonEncode({
        'fit': fit.name,
        'fontSize': fontSize,
        'lineHeight': lineHeight,
        'colorScheme': colorScheme,
        'cursor': cursor.name,
        'fullScreen': fullScreen,
        'keyRows': keyRows,
        'groupsPerRow': groupsPerRow,
        'keyGroups': [for (final group in keyGroups) group.toJson()],
        'keyHeight': keyHeight.name,
        'keyRepeat': keyRepeat.name,
        'haptics': haptics,
        'doubleTap': doubleTap.value,
        'volumeUp': volumeUp.value,
        'volumeDown': volumeDown.value,
        'keyboardSuggestions': keyboardSuggestions,
      }),
    );
  }
}
