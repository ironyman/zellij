import 'dart:async';

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../notifications.dart';
import 'activity_screen.dart';
import 'chat_screen.dart';
import 'computers.dart';
import 'sessions_screen.dart';
import 'settings_screen.dart';
import 'tasks_screen.dart';
import 'zellij_screen.dart';

class HomeScreen extends StatefulWidget {
  const HomeScreen({super.key, required this.client, required this.notifications, required this.computers});

  final RemoteClient client;
  final Notifications notifications;
  final ComputerActions computers;

  @override
  State<HomeScreen> createState() => _HomeScreenState();
}

class _HomeScreenState extends State<HomeScreen> {
  int _tab = 0;
  StreamSubscription? _taps;

  @override
  void initState() {
    super.initState();
    _taps = widget.notifications.taps.listen(_open);
    final launch = widget.notifications.launchTarget;
    if (launch != null) {
      widget.notifications.launchTarget = null;
      WidgetsBinding.instance.addPostFrameCallback((_) => _open(launch));
    }
  }

  @override
  void dispose() {
    _taps?.cancel();
    super.dispose();
  }

  /// Opens what a notification is about, once the state is known.
  Future<void> _open(NoticeTarget target) async {
    final client = widget.client;
    // (another computer's: opened once connected to it, see main.dart)
    if (target.hostId != null && target.hostId != client.pairing.hostId) return;
    for (var i = 0; i < 50 && client.state == null; i++) {
      await Future.delayed(const Duration(milliseconds: 100));
    }
    if (!mounted) return;
    if (target.taskId != null && client.state?.task(target.taskId!) != null) {
      Navigator.push(context, MaterialPageRoute(builder: (_) => TaskScreen(client: client, taskId: target.taskId!)));
    } else if (target.sessionId != null && client.state?.session(target.sessionId) != null) {
      Navigator.push(
        context,
        MaterialPageRoute(builder: (_) => ChatScreen(client: client, sessionId: target.sessionId!)),
      );
    }
  }

  Future<void> _confirmUnpair() async {
    final pairing = widget.client.pairing;
    if (await confirmUnpair(context, computerName(pairing, widget.client))) await widget.computers.unpair(pairing);
  }

  @override
  Widget build(BuildContext context) {
    final client = widget.client;
    return ListenableBuilder(
      listenable: client,
      builder: (context, _) {
        final hostName = client.state?.hostName ?? client.pairing.hostName;
        return Scaffold(
          drawer: ZellijDrawer(client: client),
          appBar: AppBar(
            // (tapped: the paired computers, to switch to another)
            title: InkWell(
              borderRadius: BorderRadius.circular(8),
              onTap: () => showComputers(context, client, widget.computers),
              child: Padding(
                padding: const EdgeInsets.symmetric(vertical: 6),
                child: Row(children: [
                  _LinkDot(client: client),
                  const SizedBox(width: 8),
                  Flexible(child: Text(hostName.isEmpty ? 'Zellij' : hostName, overflow: TextOverflow.ellipsis)),
                  const Icon(Icons.arrow_drop_down),
                  if (client.path != null) ...[
                    const SizedBox(width: 4),
                    _PathChip(path: client.path!),
                  ],
                ]),
              ),
            ),
            actions: [
              PopupMenuButton<String>(
                onSelected: (value) {
                  if (value == 'unpair') _confirmUnpair();
                  if (value == 'computers') showComputers(context, client, widget.computers);
                  if (value == 'direct') client.retryDirect();
                  if (value == 'reconnect') client.reconnect();
                },
                itemBuilder: (_) => [
                  const PopupMenuItem(value: 'reconnect', child: Text('Reconnect')),
                  if (client.path != LinkPath.direct)
                    const PopupMenuItem(value: 'direct', child: Text('Try a direct connection')),
                  PopupMenuItem(
                    enabled: false,
                    child: Text(widget.notifications.pushEnabled
                        ? 'Push notifications on'
                        : 'Notifications while the app runs'),
                  ),
                  const PopupMenuItem(value: 'computers', child: Text('Switch computer')),
                  const PopupMenuItem(value: 'unpair', child: Text('Unpair')),
                ],
              ),
            ],
            bottom: _banner(client),
          ),
          body: IndexedStack(index: _tab, children: [
            TasksScreen(client: client),
            SessionsScreen(client: client),
            ZellijScreen(client: client),
            ActivityScreen(client: client, onOpen: _open),
            SettingsScreen(client: client, computers: widget.computers),
          ]),
          bottomNavigationBar: NavigationBar(
            selectedIndex: _tab,
            onDestinationSelected: (tab) => setState(() => _tab = tab),
            destinations: [
              const NavigationDestination(icon: Icon(Icons.task_alt), label: 'Tasks'),
              NavigationDestination(
                icon: Badge(
                  isLabelVisible: (client.state?.sessions ?? []).any((s) => s.state == 'needs_input'),
                  child: const Icon(Icons.smart_toy_outlined),
                ),
                label: 'Claude',
              ),
              const NavigationDestination(icon: Icon(Icons.terminal), label: 'Zellij'),
              const NavigationDestination(icon: Icon(Icons.notifications_outlined), label: 'Activity'),
              const NavigationDestination(icon: Icon(Icons.settings_outlined), label: 'Settings'),
            ],
          ),
        );
      },
    );
  }

  PreferredSizeWidget? _banner(RemoteClient client) {
    final colors = Theme.of(context).colorScheme;
    String? text;
    var warning = true;
    VoidCallback? action;
    if (client.status == LinkStatus.offline) {
      text = '${client.linkDetail ?? 'Cannot reach the server, retrying…'} Tap to reconnect now.';
      action = client.reconnect;
    } else if (!client.hostOnline && client.status == LinkStatus.connected) {
      text = 'The bridge is not running: showing the last known state. Tap to reconnect.';
      action = client.reconnect;
    } else if (client.stage == 'securing') {
      text = 'Securing the connection (end-to-end encryption)…';
      warning = false;
    } else if (client.stage == 'punching' && client.path == null) {
      text = 'Trying a direct (peer to peer) connection…';
      warning = false;
    } else if (client.path == LinkPath.relay) {
      // the quality downgrade, said plainly - and that the privacy is the same
      final reason = client.linkDetail;
      text = 'Relayed through the server: slower than a direct connection, still end-to-end '
          'encrypted.${reason != null ? ' Why: $reason.' : ''} Tap to try direct again.';
      action = client.retryDirect;
    }
    if (text == null) return null;
    final background = warning ? colors.errorContainer : colors.surfaceContainerHighest;
    final foreground = warning ? colors.onErrorContainer : colors.onSurfaceVariant;
    return PreferredSize(
      preferredSize: Size.fromHeight(client.path == LinkPath.relay ? 52 : 28),
      child: InkWell(
        onTap: action,
        child: Container(
          width: double.infinity,
          color: background,
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 6),
          child: Text(text, maxLines: 3, overflow: TextOverflow.ellipsis, style: TextStyle(color: foreground, fontSize: 12)),
        ),
      ),
    );
  }
}

/// How the data travels: peer to peer, or relayed (both end-to-end encrypted).
class _PathChip extends StatelessWidget {
  const _PathChip({required this.path});
  final LinkPath path;

  @override
  Widget build(BuildContext context) {
    final direct = path == LinkPath.direct;
    final color = direct ? Colors.green : Colors.orange;
    return Tooltip(
      message: direct
          ? 'Direct peer to peer connection, end-to-end encrypted'
          : 'Relayed through the server, end-to-end encrypted',
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
        decoration: BoxDecoration(border: Border.all(color: color), borderRadius: BorderRadius.circular(8)),
        child: Row(mainAxisSize: MainAxisSize.min, children: [
          Icon(Icons.lock, size: 12, color: color),
          const SizedBox(width: 3),
          Text(direct ? 'P2P' : 'Relay', style: TextStyle(fontSize: 11, color: color, fontWeight: FontWeight.w600)),
        ]),
      ),
    );
  }
}

class _LinkDot extends StatelessWidget {
  const _LinkDot({required this.client});
  final RemoteClient client;

  @override
  Widget build(BuildContext context) {
    final color = switch (client.status) {
      LinkStatus.connected when client.hostOnline && client.path == LinkPath.direct => Colors.green,
      LinkStatus.connected when client.hostOnline => Colors.orange,
      LinkStatus.connected => Colors.grey,
      LinkStatus.connecting => Colors.grey,
      LinkStatus.offline => Colors.red,
    };
    return Container(width: 10, height: 10, decoration: BoxDecoration(color: color, shape: BoxShape.circle));
  }
}
