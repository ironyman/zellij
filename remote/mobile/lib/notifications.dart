// Notifications on the phone (and, through the phone, on a paired watch: Android mirrors them).
//
// With Firebase set up (android/app/google-services.json, ios/Runner/GoogleService-Info.plist) the
// server pushes them through FCM, so they arrive while the app is closed. Without it, the app
// shows them itself as they come over its connection, which only works while it runs.

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:firebase_core/firebase_core.dart';
import 'package:firebase_messaging/firebase_messaging.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_local_notifications/flutter_local_notifications.dart';

import 'api/models.dart';
import 'api/pairing.dart';

// FCM registration tokens (what the server's HTTP v1 sends address) still come from `getToken`;
// `register()` gives installation ids, which the server does not send to.
// ignore_for_file: deprecated_member_use

/// The Android channel the server's pushes name (see `push.ts`).
const _channel = AndroidNotificationChannel(
  'ai_tasks',
  'AI tasks',
  description: 'AI tasks and Claude sessions that finished or need input',
  importance: Importance.high,
);

/// Where a tapped notification leads (on which computer, when it says).
typedef NoticeTarget = ({String? hostId, String? taskId, String? sessionId});

NoticeTarget _targetOf(Map<String, dynamic> data) => (
      hostId: data['host_id'] as String?,
      taskId: data['task_id'] as String?,
      sessionId: data['session_id'] as String?,
    );

class Notifications {
  final _local = FlutterLocalNotificationsPlugin();
  final _taps = StreamController<NoticeTarget>.broadcast();
  bool _firebase = false;
  NoticeTarget? launchTarget;

  /// Taps on notifications while the app runs.
  Stream<NoticeTarget> get taps => _taps.stream;

  /// Whether pushes come through FCM (so that the app does not show them a second time).
  bool get pushEnabled => _firebase;

  Future<void> init() async {
    await _local.initialize(
      settings: const InitializationSettings(
        android: AndroidInitializationSettings('@mipmap/ic_launcher'),
        iOS: DarwinInitializationSettings(),
      ),
      onDidReceiveNotificationResponse: (response) {
        final target = _target(response.payload);
        if (target != null) _taps.add(target);
      },
    );
    final android = _local.resolvePlatformSpecificImplementation<AndroidFlutterLocalNotificationsPlugin>();
    await android?.createNotificationChannel(_channel);
    await android?.requestNotificationsPermission();
    final launch = await _local.getNotificationAppLaunchDetails();
    if (launch?.didNotificationLaunchApp == true) {
      launchTarget = _target(launch!.notificationResponse?.payload);
    }
    try {
      await Firebase.initializeApp();
      _firebase = true;
    } catch (e) {
      debugPrint('Firebase is not set up, notifications only while the app runs: $e');
      return;
    }
    final messaging = FirebaseMessaging.instance;
    await messaging.requestPermission();
    // (in the foreground FCM does not show them: the app does)
    FirebaseMessaging.onMessage.listen((message) {
      final data = message.data;
      show(Notice.fromJson(Map<String, dynamic>.from(data)), hostId: data['host_id'] as String?);
    });
    FirebaseMessaging.onMessageOpenedApp.listen((message) {
      _taps.add(_targetOf(message.data));
    });
    final initial = await messaging.getInitialMessage();
    if (initial != null) {
      launchTarget = _targetOf(initial.data);
    }
  }

  /// The pairings pushes are registered for (each computer's server pushes on its own).
  final _registered = <String>{};

  /// Tells the server where to push to (once paired), now and when the token changes.
  Future<void> registerWith(Pairing pairing) async {
    if (!_firebase || !_registered.add(pairing.id)) return;
    try {
      if (Platform.isIOS) await FirebaseMessaging.instance.getAPNSToken();
      final token = await FirebaseMessaging.instance.getToken();
      if (token != null) await registerPush(pairing, {'kind': 'fcm', 'token': token});
      FirebaseMessaging.instance.onTokenRefresh.listen((token) {
        // (not for a pairing forgotten since)
        if (Pairings.instance.all.any((p) => p.id == pairing.id)) {
          registerPush(pairing, {'kind': 'fcm', 'token': token}).ignore();
        }
      });
    } catch (e) {
      debugPrint('Could not register for pushes: $e');
    }
  }

  /// The FCM token to pair with, if there is one.
  Future<Map<String, String>?> pushToken() async {
    if (!_firebase) return null;
    try {
      final token = await FirebaseMessaging.instance.getToken();
      return token == null ? null : {'kind': 'fcm', 'token': token};
    } catch (_) {
      return null;
    }
  }

  Future<void> show(Notice notice, {String? hostId}) async {
    // one per task or session, replaced by the next one
    final key = notice.taskId ?? notice.sessionId ?? notice.id;
    await _local.show(
      id: key.hashCode & 0x7fffffff,
      title: notice.title,
      body: notice.body,
      notificationDetails: NotificationDetails(
        android: AndroidNotificationDetails(
          _channel.id,
          _channel.name,
          channelDescription: _channel.description,
          importance: Importance.high,
          priority: Priority.high,
          category: AndroidNotificationCategory.status,
        ),
        iOS: const DarwinNotificationDetails(),
      ),
      payload: jsonEncode({'host_id': hostId, 'task_id': notice.taskId, 'session_id': notice.sessionId}),
    );
  }

  NoticeTarget? _target(String? payload) {
    if (payload == null) return null;
    try {
      return _targetOf(jsonDecode(payload) as Map<String, dynamic>);
    } catch (_) {
      return null;
    }
  }
}
