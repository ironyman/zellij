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

  /// Keeps the connection (and the forwarded ports) up while the app is in the background, with
  /// a foreground service and its ongoing notification (Android).
  bool keepAlive = true;

  /// The ports forwarded from the bridge's computer to this phone's localhost.
  List<PortForward> forwards = [];

  /// Shows what Claude Code itself hides in a chat: system reminders, meta entries, the
  /// attachments it adds to the context, and thinking it keeps only encrypted.
  bool chatEverything = false;

  /// The home screen's tabs, in the order of the bottom bar and the sidebar (reordered there with
  /// a long press): the names of HomeTab's values, unknown ones skipped and missing ones added.
  List<String> tabOrder = [];

  bool _loaded = false;

  Future<void> load() async {
    if (_loaded) return;
    _loaded = true;
    try {
      final text = await _storage.read(key: _storageKey);
      if (text == null) return;
      final json = jsonDecode(text) as Map<String, dynamic>;
      hideSystemPanes = json['hideSystemPanes'] as bool? ?? hideSystemPanes;
      keepAlive = json['keepAlive'] as bool? ?? keepAlive;
      chatEverything = json['chatEverything'] as bool? ?? chatEverything;
      tabOrder = [for (final tab in json['tabOrder'] as List? ?? const []) '$tab'];
      forwards = [
        for (final f in json['forwards'] as List? ?? const [])
          PortForward.fromJson(Map<String, dynamic>.from(f as Map)),
      ];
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
      value: jsonEncode({
        'hideSystemPanes': hideSystemPanes,
        'keepAlive': keepAlive,
        'chatEverything': chatEverything,
        'tabOrder': tabOrder,
        'forwards': [for (final forward in forwards) forward.toJson()],
      }),
    );
  }

  /// The panes to list, in the order given.
  List<ZellijPane> visiblePanes(Iterable<ZellijPane> panes) =>
      [for (final pane in panes) if (!hideSystemPanes || pane.isTerminal) pane];
}
