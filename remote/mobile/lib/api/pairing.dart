// Pairing with a bridge: the code it shows (`Zellij Remote: Pair a device` in the command palette),
// typed or scanned from its QR code (`zellij-remote://pair?server=...&code=...`). The native
// library generates this device's key, proves it with the code's secret part (which never goes to
// the server) and checks the bridge's proof; what it returns is kept in the platform's secure
// storage, including the device's secret key.

import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:http/http.dart' as http;

import '../native.dart';

class Pairing {
  Pairing(this.native);

  /// As the native library returns it (`DevicePairing`): server, token, device and host ids,
  /// the bridge's public key, this device's secret key.
  final Map<String, dynamic> native;

  String get server => native['server'] as String;
  String get token => native['token'] as String;
  String get deviceId => native['device_id'] as String? ?? '';
  String get hostName => native['host_name'] as String? ?? '';
  String get hostId => native['host_id'] as String? ?? '';

  /// Which pairing this is: this device's id with that computer (each pairing has its own).
  String get id => deviceId.isNotEmpty ? deviceId : token;

  /// The same computer, through the same server (paired again: the new pairing replaces it).
  bool sameHost(Pairing other) => hostId.isNotEmpty && hostId == other.hostId && server == other.server;
}

class PairingError implements Exception {
  PairingError(this.message);
  final String message;
  @override
  String toString() => message;
}

/// The server and code in a pairing link, if it is one.
({String server, String code})? parsePairingLink(String text) {
  final uri = Uri.tryParse(text.trim());
  if (uri == null || uri.scheme != 'zellij-remote') return null;
  final server = uri.queryParameters['server'];
  final code = uri.queryParameters['code'];
  if (server == null || code == null) return null;
  return (server: server, code: code);
}

/// A server address as typed: `https://` is assumed, and a trailing slash dropped.
String normalizeServer(String server) {
  var s = server.trim();
  if (!s.contains('://')) s = 'https://$s';
  while (s.endsWith('/')) {
    s = s.substring(0, s.length - 1);
  }
  return s;
}

/// The computers this device is paired with, and the one it is connected to (one at a time),
/// kept in the platform's secure storage.
class Pairings extends ChangeNotifier {
  Pairings._();

  /// The one copy, loaded once.
  static final instance = Pairings._();

  static const _storageKey = 'pairings.v1';

  /// (from when there was only one)
  static const _oldStorageKey = 'pairing.v2';
  static const _storage = FlutterSecureStorage();

  List<Pairing> _all = [];
  String? _activeId;

  List<Pairing> get all => List.unmodifiable(_all);

  /// The computer connected to, if any is paired.
  Pairing? get active => _all.where((p) => p.id == _activeId).firstOrNull ?? _all.firstOrNull;

  Pairing? byHost(String hostId) => _all.where((p) => p.hostId == hostId).firstOrNull;

  static Pairing? _parse(Object? json) {
    if (json is! Map) return null;
    final native = Map<String, dynamic>.from(json);
    return native['token'] is String && native['device_secret'] is String ? Pairing(native) : null;
  }

  Future<void> load() async {
    _all = [];
    _activeId = null;
    try {
      final text = await _storage.read(key: _storageKey);
      if (text != null) {
        final json = jsonDecode(text) as Map<String, dynamic>;
        _all = [for (final p in json['pairings'] as List? ?? const []) ?_parse(p)];
        _activeId = json['active'] as String?;
      } else {
        final old = await _storage.read(key: _oldStorageKey);
        final pairing = old == null ? null : _parse(jsonDecode(old));
        if (pairing != null) {
          _all = [pairing];
          _activeId = pairing.id;
          await _save();
          await _storage.delete(key: _oldStorageKey);
        }
      }
    } catch (_) {
      // (unreadable: nothing paired)
    }
    notifyListeners();
  }

  Future<void> _save() => _storage.write(
        key: _storageKey,
        value: jsonEncode({
          'active': _activeId,
          'pairings': [for (final p in _all) p.native],
        }),
      );

  /// A new pairing, connected to from now on (replacing an older one with the same computer).
  Future<void> add(Pairing pairing) async {
    final at = _all.indexWhere((p) => p.sameHost(pairing) || p.id == pairing.id);
    if (at >= 0) {
      _all[at] = pairing;
    } else {
      _all.add(pairing);
    }
    _activeId = pairing.id;
    notifyListeners();
    await _save();
  }

  Future<void> setActive(Pairing pairing) async {
    if (_activeId == pairing.id) return;
    _activeId = pairing.id;
    notifyListeners();
    await _save();
  }

  /// Forgets a pairing (the next one is connected to, if it was this one).
  Future<void> remove(Pairing pairing) async {
    _all.removeWhere((p) => p.id == pairing.id);
    if (_activeId == pairing.id) _activeId = _all.firstOrNull?.id;
    notifyListeners();
    await _save();
  }
}

Future<Pairing> pair({
  required String server,
  required String code,
  required String deviceName,
  required String platform,
  Map<String, String>? push,
}) async {
  final Map<String, dynamic> native;
  try {
    native = await nativePair({
      'server': normalizeServer(server),
      'code': code,
      'name': deviceName,
      'platform': platform,
      'push': push,
    });
  } catch (e) {
    throw PairingError('$e'.replaceFirst('Exception: ', ''));
  }
  return Pairing(native);
}

/// Tells the server where to push notifications (an FCM token), or to stop.
Future<void> registerPush(Pairing pairing, Map<String, String>? push) async {
  final response = await http.put(
    Uri.parse('${pairing.server}/v1/devices/me/push'),
    headers: {'content-type': 'application/json', 'authorization': 'Bearer ${pairing.token}'},
    body: jsonEncode({'push': push}),
  );
  if (response.statusCode != 200) {
    throw PairingError('Could not register for notifications (${response.statusCode})');
  }
}

/// Unpairs on the server (best effort: the pairing is forgotten here either way).
Future<void> unpair(Pairing pairing) async {
  try {
    await http.delete(
      Uri.parse('${pairing.server}/v1/devices/me'),
      headers: {'authorization': 'Bearer ${pairing.token}'},
    ).timeout(const Duration(seconds: 10));
  } catch (_) {}
  await Pairings.instance.remove(pairing);
}
