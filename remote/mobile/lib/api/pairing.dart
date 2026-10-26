// Pairing with a bridge: the code it shows (`Zellij Remote: Pair a device` in the command palette),
// typed or scanned from its QR code (`zellij-remote://pair?server=...&code=...`). The native
// library generates this device's key, proves it with the code's secret part (which never goes to
// the server) and checks the bridge's proof; what it returns is kept in the platform's secure
// storage, including the device's secret key.

import 'dart:convert';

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

const _storageKey = 'pairing.v2';
const _storage = FlutterSecureStorage();

Future<Pairing?> loadPairing() async {
  final text = await _storage.read(key: _storageKey);
  if (text == null) return null;
  try {
    final native = jsonDecode(text) as Map<String, dynamic>;
    return native['token'] is String && native['device_secret'] is String ? Pairing(native) : null;
  } catch (_) {
    return null;
  }
}

Future<void> forgetPairing() => _storage.delete(key: _storageKey);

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
  await _storage.write(key: _storageKey, value: jsonEncode(native));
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
  await forgetPairing();
}
