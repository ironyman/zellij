// Zellij sessions on the host, and the panes of one, to attach to.

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../app_settings.dart';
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
    return ListenableBuilder(
      listenable: AppSettings.instance,
      builder: (context, _) => _build(context),
    );
  }

  Widget _build(BuildContext context) {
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
          final panes = AppSettings.instance.visiblePanes(snapshot.data!)
            ..sort((a, b) => a.tabPosition.compareTo(b.tabPosition));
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

/// The main screen's sidebar: the running Zellij sessions, each opening to its panes.
class ZellijDrawer extends StatefulWidget {
  const ZellijDrawer({super.key, required this.client});
  final RemoteClient client;

  @override
  State<ZellijDrawer> createState() => _ZellijDrawerState();
}

class _ZellijDrawerState extends State<ZellijDrawer> {
  // (the drawer's state lives only while it is open, so every opening loads afresh)
  late Future<List<ZellijSession>> _sessions = widget.client.zellijSessions();

  void _reload() => setState(() => _sessions = widget.client.zellijSessions());

  @override
  Widget build(BuildContext context) {
    return Drawer(
      child: SafeArea(
        child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 12, 4, 4),
            child: Row(children: [
              Expanded(child: Text('Zellij sessions', style: Theme.of(context).textTheme.titleMedium)),
              IconButton(tooltip: 'Refresh', onPressed: _reload, icon: const Icon(Icons.refresh)),
            ]),
          ),
          const Divider(height: 1),
          Expanded(
            child: FutureBuilder<List<ZellijSession>>(
              future: _sessions,
              builder: (context, snapshot) {
                if (snapshot.hasError) {
                  return EmptyState(icon: Icons.error_outline, text: '${snapshot.error}');
                }
                if (!snapshot.hasData) return const Center(child: CircularProgressIndicator());
                final sessions = snapshot.data!.where((s) => !s.exited).toList();
                if (sessions.isEmpty) {
                  return const EmptyState(icon: Icons.terminal, text: 'No running Zellij sessions.');
                }
                return ListView(padding: EdgeInsets.zero, children: [
                  for (final session in sessions)
                    ExpansionTile(
                      leading: const Icon(Icons.terminal),
                      title: Text(session.name, overflow: TextOverflow.ellipsis),
                      initiallyExpanded: session.current || sessions.length == 1,
                      children: [_DrawerPanes(client: widget.client, session: session.name)],
                    ),
                ]);
              },
            ),
          ),
        ]),
      ),
    );
  }
}

class _DrawerPanes extends StatefulWidget {
  const _DrawerPanes({required this.client, required this.session});
  final RemoteClient client;
  final String session;

  @override
  State<_DrawerPanes> createState() => _DrawerPanesState();
}

class _DrawerPanesState extends State<_DrawerPanes> {
  late final Future<List<ZellijPane>> _panes = widget.client.panes(widget.session);

  void _open(ZellijPane pane) {
    final navigator = Navigator.of(context);
    navigator.pop(); // the drawer
    navigator.push(MaterialPageRoute(
      builder: (_) => TerminalScreen(
        client: widget.client,
        session: widget.session,
        paneId: pane.id,
        title: pane.title,
        columns: pane.columns,
        rows: pane.rows,
      ),
    ));
  }

  @override
  Widget build(BuildContext context) {
    return FutureBuilder<List<ZellijPane>>(
      future: _panes,
      builder: (context, snapshot) {
        if (snapshot.hasError) {
          return ListTile(dense: true, title: Text('${snapshot.error}'));
        }
        if (!snapshot.hasData) {
          return const Padding(
            padding: EdgeInsets.all(12),
            child: Center(child: SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2))),
          );
        }
        return ListenableBuilder(
          listenable: AppSettings.instance,
          builder: (context, _) {
            final panes = AppSettings.instance.visiblePanes(snapshot.data!)
              ..sort((a, b) => a.tabPosition.compareTo(b.tabPosition));
            if (panes.isEmpty) return const ListTile(dense: true, title: Text('No panes.'));
            return Column(children: [
              for (final pane in panes)
                ListTile(
                  dense: true,
                  contentPadding: const EdgeInsets.only(left: 32, right: 16),
                  leading: Icon(pane.isTerminal ? Icons.chevron_right : Icons.extension_outlined, size: 18),
                  title: Text(pane.title.isEmpty ? pane.id : pane.title, overflow: TextOverflow.ellipsis),
                  subtitle: Text(
                    [
                      pane.tabName,
                      if (pane.focused) 'focused',
                      if (pane.floating) 'floating',
                      if (pane.exited) 'exited',
                    ].where((part) => part.isNotEmpty).join(' · '),
                    overflow: TextOverflow.ellipsis,
                  ),
                  enabled: pane.isTerminal && !pane.exited,
                  onTap: () => _open(pane),
                ),
            ]);
          },
        );
      },
    );
  }
}
