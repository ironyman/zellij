// Keeping the connection up in the background (Android): a foreground service, whose ongoing
// notification says how the link is doing. Without it, Android freezes the app soon after it
// leaves the screen, and the link (and every forwarded port) goes with it. See
// android/.../KeepAliveService.kt.

import 'dart:io';

import 'package:flutter/services.dart';

class BackgroundService {
  static const _channel = MethodChannel('zellij_remote/keep_alive');

  static bool get supported => Platform.isAndroid;

  static String? _shown;

  /// What the notification's Disconnect button does (it closes the link, so it stops retrying).
  static set onDisconnect(void Function()? disconnect) {
    if (!supported) return;
    _channel.setMethodCallHandler(disconnect == null
        ? null
        : (call) async {
            if (call.method == 'disconnect') disconnect();
          });
  }

  /// Starts the service, or changes what its notification says.
  static Future<void> show(String title, String text) async {
    if (!supported) return;
    final key = '$title\n$text';
    if (key == _shown) return;
    _shown = key;
    try {
      await _channel.invokeMethod('show', {'title': title, 'text': text});
    } on PlatformException {
      _shown = null;
    }
  }

  static Future<void> stop() async {
    if (!supported || _shown == null) return;
    _shown = null;
    try {
      await _channel.invokeMethod('stop');
    } on PlatformException {
      // (not running)
    }
  }

  /// Whether Android lets the app use the network in Doze (when the phone has been idle a while):
  /// otherwise the link pauses then, service or not.
  static Future<bool> batteryUnrestricted() async {
    if (!supported) return true;
    try {
      return await _channel.invokeMethod<bool>('batteryUnrestricted') ?? false;
    } on PlatformException {
      return false;
    }
  }

  /// Asks the user to let the app run unrestricted (Android's own dialog).
  static Future<void> askBatteryUnrestricted() async {
    if (!supported) return;
    try {
      await _channel.invokeMethod('askBatteryUnrestricted');
    } on PlatformException {
      // (no such screen on this phone)
    }
  }
}
