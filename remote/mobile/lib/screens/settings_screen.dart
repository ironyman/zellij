// The Settings tab: the paired computers, Zellij lists, the terminal (its own screen), keeping the
// link up in the background, and the ports forwarded from the bridge's computer.

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../app_settings.dart';
import '../background_service.dart';
import '../system.dart';
import '../terminal/view_settings.dart';
import 'computers.dart';
import 'terminal_settings_screen.dart';

class SettingsScreen extends StatefulWidget {
  const SettingsScreen({super.key, required this.client, required this.computers});
  final RemoteClient client;
  final ComputerActions computers;

  @override
  State<SettingsScreen> createState() => _SettingsScreenState();
}

class _SettingsScreenState extends State<SettingsScreen> with WidgetsBindingObserver {
  bool? _batteryUnrestricted;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _checkBattery();
    ViewSettings.instance.load();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  // (back from Android's battery dialog: asked again)
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) _checkBattery();
  }

  Future<void> _checkBattery() async {
    final unrestricted = await BackgroundService.batteryUnrestricted();
    if (mounted) setState(() => _batteryUnrestricted = unrestricted);
  }

  Widget _heading(BuildContext context, String text) => Padding(
        padding: const EdgeInsets.fromLTRB(16, 20, 16, 4),
        child: Text(text, style: Theme.of(context).textTheme.labelLarge),
      );

  @override
  Widget build(BuildContext context) {
    final settings = AppSettings.instance;
    return ListenableBuilder(
      listenable: Listenable.merge([settings, widget.client, ViewSettings.instance]),
      builder: (context, _) => ListView(padding: const EdgeInsets.only(bottom: 88), children: [
        _heading(context, 'Computers'),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 0, 16, 4),
          child: Text(
            'Connected to one at a time: tap another to switch to it. Notifications come from all of them.',
            style: Theme.of(context).textTheme.bodySmall,
          ),
        ),
        ComputerTiles(client: widget.client, actions: widget.computers),
        _heading(context, 'Zellij'),
        SwitchListTile(
          title: const Text('Hide system panes'),
          subtitle: const Text('List only terminal panes. Plugin panes such as the status bar, '
              'command palette and AI menu are left out.'),
          value: settings.hideSystemPanes,
          onChanged: (on) => settings.update((s) => s.hideSystemPanes = on),
        ),
        _heading(context, 'Terminal'),
        _TerminalTile(),
        if (BackgroundService.supported) ...[
          _heading(context, 'Connection'),
          SwitchListTile(
            title: const Text('Stay connected in the background'),
            subtitle: const Text('Keeps the link and the forwarded ports up when the app is not on '
                'screen, with an ongoing notification. Off: Android pauses the app soon after you '
                'leave it.'),
            value: settings.keepAlive,
            onChanged: (on) => settings.update((s) => s.keepAlive = on),
          ),
          if (settings.keepAlive && _batteryUnrestricted == false)
            ListTile(
              leading: const Icon(Icons.battery_alert_outlined),
              title: const Text('Allow unrestricted battery use'),
              subtitle: const Text('Without it, Android still cuts the network off when the phone has '
                  'been idle for a while (Doze).'),
              trailing: const Icon(Icons.chevron_right),
              onTap: BackgroundService.askBatteryUnrestricted,
            ),
        ],
        _heading(context, 'Port forwarding'),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
          child: Text(
            'Open a server running on ${widget.client.state?.hostName ?? 'the computer'} (eg. a web '
            'app on its localhost:3000) at localhost on this phone, through the end-to-end encrypted '
            'link. Other apps on this phone, such as the browser, can use the forwarded ports.',
            style: Theme.of(context).textTheme.bodySmall,
          ),
        ),
        for (final forward in settings.forwards) _ForwardTile(client: widget.client, forward: forward),
        ListTile(
          leading: const Icon(Icons.add),
          title: const Text('Forward a port'),
          onTap: () => _edit(context, null),
        ),
      ]),
    );
  }

  Future<void> _edit(BuildContext context, PortForward? forward) async {
    final edited = await editForward(context, forward);
    if (edited == null) return;
    AppSettings.instance.update((s) => s.forwards = [...s.forwards, edited]);
  }
}

/// The terminal settings, summed up, opening them.
class _TerminalTile extends StatelessWidget {
  @override
  Widget build(BuildContext context) {
    final s = ViewSettings.instance;
    final keys = s.keyRows == 0
        ? 'extra keys off'
        : '${s.keyGroups.length} key group${s.keyGroups.length == 1 ? '' : 's'} in ${s.keyRows == 1 ? 'one row' : 'two rows'}';
    return ListTile(
      leading: const Icon(Icons.terminal),
      title: const Text('Extra keys, colors and gestures'),
      subtitle: Text('Also text, cursor, volume buttons and the keyboard. Now: $keys, '
          '${s.colors.name}, text ${s.fontSize.round()}.'),
      trailing: const Icon(Icons.chevron_right),
      onTap: () => Navigator.push(context, MaterialPageRoute<void>(builder: (_) => const TerminalSettingsScreen())),
    );
  }
}

class _ForwardTile extends StatelessWidget {
  const _ForwardTile({required this.client, required this.forward});
  final RemoteClient client;
  final PortForward forward;

  void _replace(PortForward? replacement) {
    AppSettings.instance.update((s) => s.forwards = [
          for (final f in s.forwards)
            if (identical(f, forward)) ?replacement else f,
        ]);
  }

  Future<void> _open(BuildContext context) async {
    final messenger = ScaffoldMessenger.of(context);
    if (await System.openUrl(forward.url)) return;
    Clipboard.setData(ClipboardData(text: forward.url));
    messenger.showSnackBar(
      SnackBar(content: Text('No app opens ${forward.url}: copied it instead')),
    );
  }

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final status = forward.enabled ? client.forwardStatus(forward.localPort) : null;
    final listening = status?.listening == true;
    final target = '${forward.host}:${forward.port}';
    final String detail;
    Color? color;
    if (!forward.enabled) {
      detail = 'Off';
    } else if (status == null) {
      detail = 'Starting…';
    } else if (!status.listening) {
      detail = status.error ?? 'Not listening';
      color = colors.error;
    } else if (client.status != LinkStatus.connected || !client.hostOnline) {
      detail = '${forward.url} · waiting for the bridge';
      color = colors.tertiary;
    } else if (status.lastError != null && status.open == 0) {
      detail = '${forward.url} · last connection failed: ${status.lastError}';
      color = colors.error;
    } else {
      detail = '${forward.url}${status.open > 0 ? ' · ${status.open} open' : ''}';
      color = Colors.green;
    }
    return ListTile(
      leading: Icon(Icons.swap_horiz, color: forward.enabled ? color : colors.outline),
      title: Text(
        [
          if (forward.label.isNotEmpty) forward.label,
          forward.localPort == forward.port && forward.host == 'localhost'
              ? 'Port ${forward.port}'
              : ':${forward.localPort} → $target',
        ].join(' · '),
        overflow: TextOverflow.ellipsis,
      ),
      subtitle: Text(detail, style: TextStyle(color: color), maxLines: 3, overflow: TextOverflow.ellipsis),
      onTap: () async {
        final edited = await editForward(context, forward);
        if (edited != null) _replace(edited);
      },
      trailing: Row(mainAxisSize: MainAxisSize.min, children: [
        if (listening && System.canOpenUrls)
          IconButton(
            icon: const Icon(Icons.open_in_browser),
            tooltip: 'Open ${forward.url}',
            onPressed: () => _open(context),
          ),
        Switch(value: forward.enabled, onChanged: (on) => _replace(forward.copyWith(enabled: on))),
        PopupMenuButton<String>(
          onSelected: (action) {
            switch (action) {
              case 'open':
                _open(context);
              case 'copy':
                Clipboard.setData(ClipboardData(text: forward.url));
                ScaffoldMessenger.of(context).showSnackBar(
                  SnackBar(content: Text('Copied ${forward.url}'), duration: const Duration(seconds: 1)),
                );
              case 'delete':
                _replace(null);
            }
          },
          itemBuilder: (_) => [
            if (listening && System.canOpenUrls)
              const PopupMenuItem(value: 'open', child: Text('Open in browser')),
            const PopupMenuItem(value: 'copy', child: Text('Copy URL')),
            const PopupMenuItem(value: 'delete', child: Text('Delete')),
          ],
        ),
      ]),
    );
  }
}

/// Asks for a forwarded port (a new one, or [forward] changed); null when cancelled.
Future<PortForward?> editForward(BuildContext context, PortForward? forward) {
  return showDialog<PortForward>(context: context, builder: (_) => _ForwardDialog(forward: forward));
}

class _ForwardDialog extends StatefulWidget {
  const _ForwardDialog({this.forward});
  final PortForward? forward;

  @override
  State<_ForwardDialog> createState() => _ForwardDialogState();
}

class _ForwardDialogState extends State<_ForwardDialog> {
  final _form = GlobalKey<FormState>();
  late final _port = TextEditingController(text: widget.forward?.port.toString() ?? '');
  late final _localPort = TextEditingController(text: widget.forward?.localPort.toString() ?? '');
  late final _host = TextEditingController(text: widget.forward?.host ?? 'localhost');
  late final _label = TextEditingController(text: widget.forward?.label ?? '');

  /// The local port follows the remote one until it is changed.
  late bool _sameLocal = widget.forward == null || widget.forward!.localPort == widget.forward!.port;

  @override
  void dispose() {
    _port.dispose();
    _localPort.dispose();
    _host.dispose();
    _label.dispose();
    super.dispose();
  }

  static int? _parse(String text) {
    final port = int.tryParse(text.trim());
    return port != null && port >= 1 && port <= 65535 ? port : null;
  }

  String? _checkPort(String? text) => _parse(text ?? '') == null ? '1 to 65535' : null;

  String? _checkLocalPort(String? text) {
    final port = _parse(text ?? '');
    if (port == null) return '1 to 65535';
    // (Android apps cannot listen below 1024)
    if (port < 1024) return '1024 or more on the phone';
    final taken = AppSettings.instance.forwards
        .any((f) => f.localPort == port && !identical(f, widget.forward));
    if (taken) return 'already forwarded';
    return null;
  }

  void _save() {
    if (!_form.currentState!.validate()) return;
    final host = _host.text.trim().isEmpty ? 'localhost' : _host.text.trim();
    Navigator.pop(
      context,
      PortForward(
        localPort: _parse(_localPort.text)!,
        host: host,
        port: _parse(_port.text)!,
        enabled: widget.forward?.enabled ?? true,
        label: _label.text.trim(),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: Text(widget.forward == null ? 'Forward a port' : 'Forwarded port'),
      content: Form(
        key: _form,
        child: SingleChildScrollView(
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            TextFormField(
              controller: _port,
              autofocus: widget.forward == null,
              keyboardType: TextInputType.number,
              decoration: const InputDecoration(labelText: 'Port on the computer', hintText: '3000'),
              validator: _checkPort,
              onChanged: (text) {
                if (_sameLocal) _localPort.text = text;
              },
            ),
            TextFormField(
              controller: _localPort,
              keyboardType: TextInputType.number,
              decoration: const InputDecoration(
                labelText: 'Port on this phone',
                helperText: 'Open it at http://localhost:<port>',
              ),
              validator: _checkLocalPort,
              onChanged: (text) => _sameLocal = text == _port.text,
            ),
            TextFormField(
              controller: _host,
              decoration: const InputDecoration(
                labelText: 'Host, as the computer sees it',
                helperText: 'localhost; others only if the bridge allows it (forward_any_host)',
                helperMaxLines: 2,
              ),
            ),
            TextFormField(
              controller: _label,
              decoration: const InputDecoration(labelText: 'Name (optional)', hintText: 'Web app'),
              onFieldSubmitted: (_) => _save(),
            ),
          ]),
        ),
      ),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
        FilledButton(onPressed: _save, child: const Text('Save')),
      ],
    );
  }
}
