// The app's own settings (not how a pane is shown: that is terminal/view_settings.dart), kept
// on the device.

import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';

import 'api/models.dart';

class AppSettings extends ChangeNotifier {
  AppSettings._();

  /// The one copy, loaded once.
  static final instance = AppSettings._();

  static const _storageKey = 'app.settings.v1';
  static const _storage = FlutterSecureStorage();

  /// Leaves Zellij's plugin panes (the bars, the command palette, the AI menu) out of the pane
  /// lists: on the phone only the terminals are worth attaching to.
  bool hideSystemPanes = true;

  bool _loaded = false;

  Future<void> load() async {
    if (_loaded) return;
    _loaded = true;
    try {
      final text = await _storage.read(key: _storageKey);
      if (text == null) return;
      final json = jsonDecode(text) as Map<String, dynamic>;
      hideSystemPanes = json['hideSystemPanes'] as bool? ?? hideSystemPanes;
      notifyListeners();
    } catch (_) {
      // (unreadable settings: the defaults)
    }
  }

  void update(void Function(AppSettings settings) change) {
    change(this);
    notifyListeners();
    _storage.write(
      key: _storageKey,
      value: jsonEncode({'hideSystemPanes': hideSystemPanes}),
    );
  }

  /// The panes to list, in the order given.
  List<ZellijPane> visiblePanes(Iterable<ZellijPane> panes) =>
      [for (final pane in panes) if (!hideSystemPanes || pane.isTerminal) pane];
}
