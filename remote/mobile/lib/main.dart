import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';

import 'api/client.dart';
import 'api/pairing.dart';
import 'app_settings.dart';
import 'background_service.dart';
import 'notifications.dart';
import 'screens/computers.dart';
import 'screens/home_screen.dart';
import 'screens/pair_screen.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final notifications = Notifications();
  await notifications.init();
  await Pairings.instance.load();
  await AppSettings.instance.load();
  runApp(ZellijRemoteApp(notifications: notifications));
}

/// Connected to one of the paired computers at a time (see [Pairings]); switched between in
/// Settings, or from the title bar.
class ZellijRemoteApp extends StatefulWidget {
  const ZellijRemoteApp({super.key, required this.notifications});
  final Notifications notifications;

  @override
  State<ZellijRemoteApp> createState() => _ZellijRemoteAppState();
}

class _ZellijRemoteAppState extends State<ZellijRemoteApp> with WidgetsBindingObserver {
  final _navigator = GlobalKey<NavigatorState>();
  RemoteClient? _client;
  StreamSubscription? _notices;
  StreamSubscription? _taps;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    AppSettings.instance.addListener(_onSettings);
    BackgroundService.onDisconnect = () => _client?.disconnect();
    // (pushes from every paired computer, not only the one connected to)
    for (final pairing in Pairings.instance.all) {
      widget.notifications.registerWith(pairing);
    }
    _taps = widget.notifications.taps.listen(_onTap);
    // a notification from another computer opened the app: connected to that one
    final launchHost = widget.notifications.launchTarget?.hostId;
    final launchPairing = launchHost == null ? null : Pairings.instance.byHost(launchHost);
    if (launchPairing != null) Pairings.instance.setActive(launchPairing);
    final pairing = Pairings.instance.active;
    if (pairing != null) _connect(pairing);
  }

  void _connect(Pairing pairing) {
    final client = RemoteClient(pairing);
    client.start();
    // without pushes, the app shows what comes over its connection itself
    _notices = client.newNotices.listen((notice) {
      if (!widget.notifications.pushEnabled) widget.notifications.show(notice, hostId: pairing.hostId);
    });
    client.addListener(_checkUnpaired);
    client.addListener(_updateKeepAlive);
    client.setForwards(AppSettings.instance.forwards);
    widget.notifications.registerWith(pairing);
    setState(() => _client = client);
    _updateKeepAlive();
  }

  /// Connects to another paired computer, instead of the one connected to.
  Future<void> _switchTo(Pairing pairing) async {
    if (_client?.pairing.id == pairing.id) return;
    // (the screens of the last one - a pane, a task - closed with it)
    _navigator.currentState?.popUntil((route) => route.isFirst);
    await _disconnect();
    await Pairings.instance.setActive(pairing);
    _connect(pairing);
  }

  /// Paired with a computer (another one, or again): connected to it.
  Future<void> _onPaired(Pairing pairing) async {
    await Pairings.instance.add(pairing);
    _navigator.currentState?.popUntil((route) => route.isFirst);
    await _disconnect();
    _connect(pairing);
  }

  void _pairAnother() {
    _navigator.currentState?.push(MaterialPageRoute(
      builder: (_) => PairScreen(
        platform: Platform.isIOS ? 'ios' : 'android',
        pushToken: widget.notifications.pushToken,
        onPaired: _onPaired,
      ),
    ));
  }

  /// A tapped notification from another computer: connected to that one, which then opens it.
  void _onTap(NoticeTarget target) {
    final hostId = target.hostId;
    if (hostId == null || hostId == _client?.pairing.hostId) return;
    final pairing = Pairings.instance.byHost(hostId);
    if (pairing == null) return;
    widget.notifications.launchTarget = target;
    _switchTo(pairing);
  }

  late final _computers = ComputerActions(switchTo: _switchTo, pairAnother: _pairAnother, unpair: _unpair);

  /// The settings changed: the forwarded ports, and whether to keep the link up in the background.
  void _onSettings() {
    _client?.setForwards(AppSettings.instance.forwards);
    _updateKeepAlive();
  }

  /// Runs the foreground service while there is a link (and the setting is on), its
  /// notification saying how the link is doing.
  void _updateKeepAlive() {
    final client = _client;
    // (disconnected by the user: nothing to keep up until they connect again)
    if (client == null || client.disconnected || !AppSettings.instance.keepAlive) {
      BackgroundService.stop();
      return;
    }
    final host = client.state?.hostName ?? client.pairing.hostName;
    final link = switch (client.status) {
      LinkStatus.connected when !client.hostOnline => 'The bridge is not running',
      LinkStatus.connected when client.path == LinkPath.direct => 'Connected, peer to peer',
      LinkStatus.connected => 'Connected, relayed',
      LinkStatus.connecting => 'Connecting…',
      LinkStatus.offline => 'Offline, retrying',
    };
    final ports = [
      for (final status in client.forwards)
        if (status.listening) ':${status.localPort}',
    ];
    BackgroundService.show(
      host.isEmpty ? 'Zellij Remote' : 'Zellij Remote: $host',
      ports.isEmpty ? link : '$link · forwarding ${ports.join(', ')}',
    );
  }

  /// The server said this device is no longer paired with the computer connected to: forgotten,
  /// and the next one connected to.
  Future<void> _checkUnpaired() async {
    final client = _client;
    if (client == null || !client.unpaired) return;
    _navigator.currentState?.popUntil((route) => route.isFirst);
    await _disconnect();
    await Pairings.instance.remove(client.pairing);
    _connectActive();
  }

  void _connectActive() {
    final next = Pairings.instance.active;
    if (next != null && mounted) _connect(next);
  }

  Future<void> _disconnect() async {
    final client = _client;
    if (client == null) return;
    _notices?.cancel();
    client.removeListener(_checkUnpaired);
    client.removeListener(_updateKeepAlive);
    // Its link closes now, but it is disposed only once the screens that were closed with it
    // (the computers sheet, a pane) have finished animating out: they still rebuild with it
    // until then, and listening to a disposed client is an error (a red screen).
    client.stop();
    Future.delayed(const Duration(seconds: 2), client.dispose);
    setState(() => _client = null);
    BackgroundService.stop();
  }

  /// Unpairs a computer; when it is the one connected to, the next one is connected to.
  Future<void> _unpair(Pairing pairing) async {
    final current = _client?.pairing.id == pairing.id;
    if (current) {
      _navigator.currentState?.popUntil((route) => route.isFirst);
      await _disconnect();
    }
    await unpair(pairing);
    if (current) _connectActive();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) _client?.retryDirect();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    AppSettings.instance.removeListener(_onSettings);
    BackgroundService.onDisconnect = null;
    BackgroundService.stop();
    _notices?.cancel();
    _taps?.cancel();
    _client?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final client = _client;
    return MaterialApp(
      navigatorKey: _navigator,
      title: 'Zellij Remote',
      debugShowCheckedModeBanner: false,
      theme: ThemeData(colorSchemeSeed: const Color(0xFF2E8B57), useMaterial3: true),
      darkTheme: ThemeData(
        colorSchemeSeed: const Color(0xFF2E8B57),
        brightness: Brightness.dark,
        useMaterial3: true,
      ),
      // Android draws the app edge to edge (always from Android 15, and
      // after the terminal's full screen mode), so the navigation bar and
      // display cutouts sit on top of it. Keep every screen out from under
      // them, on whichever side they are in portrait or landscape; the
      // status bar is left to the app bars, which already make room for it.
      builder: (context, child) => ColoredBox(
        color: Theme.of(context).colorScheme.surface,
        child: SafeArea(top: false, child: child ?? const SizedBox.shrink()),
      ),
      home: client == null
          ? PairScreen(
              platform: Platform.isIOS ? 'ios' : 'android',
              pushToken: widget.notifications.pushToken,
              onPaired: _onPaired,
            )
          : HomeScreen(
              key: ValueKey(client),
              client: client,
              notifications: widget.notifications,
              computers: _computers,
            ),
    );
  }
}
