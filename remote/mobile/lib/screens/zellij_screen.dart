// Zellij sessions on the host, and the panes of one, to attach to.

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../widgets.dart';
import 'terminal_screen.dart';

class ZellijScreen extends StatefulWidget {
  const ZellijScreen({super.key, required this.client});
  final RemoteClient client;

  @override
  State<ZellijScreen> createState() => _ZellijScreenState();
}

class _ZellijScreenState extends State<ZellijScreen> {
  Future<List<ZellijSession>>? _sessions;
  bool _showExited = false;

  @override
  void initState() {
    super.initState();
    widget.client.addListener(_loadOnceOnline);
    _loadOnceOnline();
  }

  @override
  void dispose() {
    widget.client.removeListener(_loadOnceOnline);
    super.dispose();
  }

  /// Loads the sessions once the link is up (and again once it is back, after a failure).
  void _loadOnceOnline() {
    final client = widget.client;
    if (!client.hostOnline || client.status != LinkStatus.connected) return;
    if (_sessions == null || _failed) _reload();
  }

  bool _failed = false;

  void _reload() {
    _failed = false;
    final sessions = widget.client.zellijSessions();
    sessions.catchError((Object _) {
      _failed = true;
      return <ZellijSession>[];
    });
    setState(() => _sessions = sessions);
  }

  @override
  Widget build(BuildContext context) {
    return RefreshIndicator(
      onRefresh: () async {
        _reload();
        await _sessions?.catchError((_) => <ZellijSession>[]);
      },
      child: FutureBuilder<List<ZellijSession>>(
        future: _sessions,
        builder: (context, snapshot) {
          if (_sessions == null) {
            return ListView(children: const [
              SizedBox(height: 120),
              EmptyState(icon: Icons.cloud_off, text: 'Waiting for the bridge…'),
            ]);
          }
          if (snapshot.connectionState != ConnectionState.done) {
            return const Center(child: CircularProgressIndicator());
          }
          if (snapshot.hasError) {
            return ListView(children: [
              const SizedBox(height: 120),
              EmptyState(icon: Icons.error_outline, text: '${snapshot.error}\nPull to retry.'),
            ]);
          }
          final all = snapshot.data!;
          final sessions = all.where((s) => _showExited || !s.exited).toList();
          final exited = all.where((s) => s.exited).length;
          return ListView(children: [
            if (exited > 0)
              SwitchListTile(
                dense: true,
                title: Text('Show exited sessions ($exited)'),
                value: _showExited,
                onChanged: (value) => setState(() => _showExited = value),
              ),
            if (sessions.isEmpty) const EmptyState(icon: Icons.terminal, text: 'No running Zellij sessions.'),
            for (final session in sessions)
              ListTile(
                leading: Icon(session.exited ? Icons.history : Icons.terminal),
                title: Text(session.name),
                subtitle: session.exited ? const Text('Exited') : null,
                enabled: !session.exited,
                trailing: const Icon(Icons.chevron_right),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute(builder: (_) => PanesScreen(client: widget.client, session: session.name)),
                ),
              ),
          ]);
        },
      ),
    );
  }
}

class PanesScreen extends StatefulWidget {
  const PanesScreen({super.key, required this.client, required this.session});
  final RemoteClient client;
  final String session;

  @override
  State<PanesScreen> createState() => _PanesScreenState();
}

class _PanesScreenState extends State<PanesScreen> {
  late Future<List<ZellijPane>> _panes = widget.client.panes(widget.session);

  void _reload() => setState(() => _panes = widget.client.panes(widget.session));

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        title: Text(widget.session),
        actions: [IconButton(onPressed: _reload, icon: const Icon(Icons.refresh))],
      ),
      body: FutureBuilder<List<ZellijPane>>(
        future: _panes,
        builder: (context, snapshot) {
          if (snapshot.connectionState != ConnectionState.done) {
            return const Center(child: CircularProgressIndicator());
          }
          if (snapshot.hasError) return EmptyState(icon: Icons.error_outline, text: '${snapshot.error}');
          final panes = snapshot.data!..sort((a, b) => a.tabPosition.compareTo(b.tabPosition));
          if (panes.isEmpty) return const EmptyState(icon: Icons.terminal, text: 'No panes.');
          // grouped by tab
          final children = <Widget>[];
          String? tab;
          for (final pane in panes) {
            if (pane.tabName != tab) {
              tab = pane.tabName;
              children.add(Padding(
                padding: const EdgeInsets.fromLTRB(16, 16, 16, 4),
                child: Text(tab, style: Theme.of(context).textTheme.labelLarge),
              ));
            }
            children.add(ListTile(
              leading: Icon(pane.isTerminal ? Icons.terminal : Icons.extension_outlined),
              title: Text(pane.title.isEmpty ? pane.id : pane.title, overflow: TextOverflow.ellipsis),
              subtitle: Text(
                [
                  if (pane.command != null) pane.command!,
                  if (pane.cwd != null) pane.cwd!,
                  '${pane.columns}×${pane.rows}',
                  if (pane.focused) 'focused',
                  if (pane.floating) 'floating',
                  if (pane.exited) 'exited',
                ].join(' · '),
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
              ),
              onTap: () => Navigator.push(
                context,
                MaterialPageRoute(
                  builder: (_) => TerminalScreen(
                    client: widget.client,
                    session: widget.session,
                    paneId: pane.id,
                    title: pane.title,
                    columns: pane.columns,
                    rows: pane.rows,
                  ),
                ),
              ),
            ));
          }
          return ListView(children: children);
        },
      ),
    );
  }
}
