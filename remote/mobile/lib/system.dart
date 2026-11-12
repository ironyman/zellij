// What the app asks of the phone's other apps (see android/.../MainActivity.kt).

import 'dart:io';

import 'package:flutter/services.dart';

class System {
  static const _channel = MethodChannel('zellij_remote/system');

  /// Whether [openUrl] can open links here.
  static bool get canOpenUrls => Platform.isAndroid;

  /// Opens [url] in the app that handles it (eg. a forwarded port in the browser). Returns
  /// whether one did.
  static Future<bool> openUrl(String url) async {
    if (!canOpenUrls) return false;
    try {
      return await _channel.invokeMethod<bool>('openUrl', {'url': url}) ?? false;
    } on PlatformException {
      return false;
    }
  }
}
