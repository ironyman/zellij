import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';

import 'api/client.dart';
import 'api/pairing.dart';
import 'app_settings.dart';
import 'notifications.dart';
import 'screens/home_screen.dart';
import 'screens/pair_screen.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final notifications = Notifications();
  await notifications.init();
  final pairing = await loadPairing();
  await AppSettings.instance.load();
  runApp(ZellijRemoteApp(notifications: notifications, pairing: pairing));
}

class ZellijRemoteApp extends StatefulWidget {
  const ZellijRemoteApp({super.key, required this.notifications, this.pairing});
  final Notifications notifications;
  final Pairing? pairing;

  @override
  State<ZellijRemoteApp> createState() => _ZellijRemoteAppState();
}

class _ZellijRemoteAppState extends State<ZellijRemoteApp> with WidgetsBindingObserver {
  RemoteClient? _client;
  StreamSubscription? _notices;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    if (widget.pairing != null) _connect(widget.pairing!);
  }

  void _connect(Pairing pairing) {
    final client = RemoteClient(pairing);
    client.start();
    // without pushes, the app shows what comes over its connection itself
    _notices = client.newNotices.listen((notice) {
      if (!widget.notifications.pushEnabled) widget.notifications.show(notice);
    });
    client.addListener(_checkUnpaired);
    widget.notifications.registerWith(pairing);
    setState(() => _client = client);
  }

  void _checkUnpaired() {
    if (_client?.unpaired == true) _disconnect(forget: true);
  }

  Future<void> _disconnect({bool forget = false}) async {
    final client = _client;
    if (client == null) return;
    _notices?.cancel();
    client.removeListener(_checkUnpaired);
    client.dispose();
    setState(() => _client = null);
    if (forget) await forgetPairing();
  }

  Future<void> _unpair() async {
    final client = _client;
    if (client == null) return;
    await unpair(client.pairing);
    await _disconnect();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) _client?.reconnect();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _notices?.cancel();
    _client?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final client = _client;
    return MaterialApp(
      title: 'Zellij Remote',
      debugShowCheckedModeBanner: false,
      theme: ThemeData(colorSchemeSeed: const Color(0xFF2E8B57), useMaterial3: true),
      darkTheme: ThemeData(
        colorSchemeSeed: const Color(0xFF2E8B57),
        brightness: Brightness.dark,
        useMaterial3: true,
      ),
      home: client == null
          ? PairScreen(
              platform: Platform.isIOS ? 'ios' : 'android',
              pushToken: widget.notifications.pushToken,
              onPaired: _connect,
            )
          : HomeScreen(
              key: ValueKey(client),
              client: client,
              notifications: widget.notifications,
              onUnpair: _unpair,
            ),
    );
  }
}
