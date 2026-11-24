// How panes are shown, kept on the device for every pane.

import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';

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

/// The extra keys under the terminal.
enum ExtraKeyRows {
  none('Off'),
  one('One row'),
  two('Two rows');

  const ExtraKeyRows(this.label);
  final String label;
}

class ViewSettings extends ChangeNotifier {
  ViewSettings._();

  /// The one copy, loaded once.
  static final instance = ViewSettings._();

  static const _storageKey = 'terminal.view.v1';
  static const _storage = FlutterSecureStorage();

  TerminalFit fit = TerminalFit.screen;

  /// The size of the text at [TerminalFit.original] (other fits scale it).
  double fontSize = 14;
  ExtraKeyRows keys = ExtraKeyRows.two;

  /// No title bar, and no system bars.
  bool fullScreen = false;
  bool haptics = true;

  /// The keyboard's autocorrect, suggestions and voice typing, typing into the terminal.
  bool keyboardSuggestions = true;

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
      keys = ExtraKeyRows.values.asNameMap()[json['keys']] ?? keys;
      fullScreen = json['fullScreen'] as bool? ?? fullScreen;
      haptics = json['haptics'] as bool? ?? haptics;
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
        'keys': keys.name,
        'fullScreen': fullScreen,
        'haptics': haptics,
        'keyboardSuggestions': keyboardSuggestions,
      }),
    );
  }
}
