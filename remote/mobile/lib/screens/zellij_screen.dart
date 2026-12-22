// Zellij sessions on the host, and the panes of one, to attach to.

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../app_settings.dart';
import '../widgets.dart';
import 'folder_picker.dart';
import 'terminal_screen.dart';

class ZellijScreen extends StatefulWidget {
  const ZellijScreen({super.key, required this.client});
  final RemoteClient client;

  @override
  State<ZellijScreen> createState() => _ZellijScreenState();
}

class _ZellijScreenState extends State<ZellijScreen> {
  Future<List<ZellijSession>>? _sessions;

  @override
  void initState() {
    super.initState();
    widget.client.addListener(_loadOnceOnline);
    // (connected already: listed at once, without a rebuild - there is no build yet)
    if (_online) _sessions = _list();
  }

  @override
  void dispose() {
    widget.client.removeListener(_loadOnceOnline);
    super.dispose();
  }

  /// Loads the sessions once the link is up (and again once it is back, after a failure).
  void _loadOnceOnline() {
    if (_online && (_sessions == null || _failed)) _reload();
  }

  bool get _online => widget.client.hostOnline && widget.client.status == LinkStatus.connected;

  bool _failed = false;

  void _reload() {
    final sessions = _list();
    setState(() {
      _sessions = sessions;
    });
  }

  Future<List<ZellijSession>> _list() {
    _failed = false;
    final sessions = widget.client.zellijSessions();
    sessions.catchError((Object _) {
      _failed = true;
      return <ZellijSession>[];
    });
    return sessions;
  }

  @override
  Widget build(BuildContext context) {
    return Stack(children: [
      _sessionList(context),
      Positioned(
        right: 16,
        bottom: 16,
        child: FloatingActionButton.extended(
          heroTag: 'new-zellij-session',
          onPressed: _online ? () => startZellijSession(context, widget.client, onStarted: _reload) : null,
          icon: const Icon(Icons.add),
          label: const Text('New session'),
        ),
      ),
    ]);
  }

  Widget _sessionList(BuildContext context) {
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
          final sessions = snapshot.data!;
          return ListView(children: [
            if (sessions.isEmpty) const EmptyState(icon: Icons.terminal, text: 'No running Zellij sessions.'),
            for (final session in sessions)
              ListTile(
                leading: const Icon(Icons.terminal),
                title: Text(session.name),
                trailing: const Icon(Icons.chevron_right),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute(builder: (_) => PanesScreen(client: widget.client, session: session.name)),
                ),
              ),
            // (room for the button)
            const SizedBox(height: 88),
          ]);
        },
      ),
    );
  }
}

/// Starts a new Zellij session on the computer, in the background (its name asked for), and then
/// opens its panes. [onStarted] is told once it runs (eg. to list the sessions again).
Future<void> startZellijSession(BuildContext context, RemoteClient client, {VoidCallback? onStarted}) async {
  final name = await showDialog<String>(context: context, builder: (_) => const _NewSessionDialog());
  if (name == null || !context.mounted) return;
  final messenger = ScaffoldMessenger.of(context);
  final navigator = Navigator.of(context);
  messenger.showSnackBar(SnackBar(content: Text(name.isEmpty ? 'Starting a session…' : 'Starting $name…')));
  try {
    final started = await client.startSession(name);
    messenger.hideCurrentSnackBar();
    onStarted?.call();
    navigator.push(MaterialPageRoute(builder: (_) => PanesScreen(client: client, session: started)));
  } catch (e) {
    messenger.hideCurrentSnackBar();
    messenger.showSnackBar(SnackBar(content: Text('Could not start it: $e')));
  }
}

/// Asks for a new session's name (empty: the computer makes one up).
class _NewSessionDialog extends StatefulWidget {
  const _NewSessionDialog();

  @override
  State<_NewSessionDialog> createState() => _NewSessionDialogState();
}

class _NewSessionDialogState extends State<_NewSessionDialog> {
  final _name = TextEditingController();

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('New Zellij session'),
      content: TextField(
        controller: _name,
        autofocus: true,
        decoration: const InputDecoration(labelText: 'Name', helperText: 'Optional: one is made up'),
        onSubmitted: (_) => Navigator.pop(context, _name.text.trim()),
      ),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
        FilledButton(onPressed: () => Navigator.pop(context, _name.text.trim()), child: const Text('Start')),
      ],
    );
  }
}

/// Asks for a new tab's name and folder, opens it in [session], and then its first terminal
/// pane. [onCreated] is told once it is open (eg. to list the panes again).
Future<void> openNewTab(
  BuildContext context,
  RemoteClient client,
  String session, {
  String? cwd,
  VoidCallback? onCreated,
}) async {
  final asked = await showDialog<({String name, String cwd})>(
    context: context,
    builder: (_) => _NewTabDialog(client: client, cwd: cwd ?? ''),
  );
  if (asked == null || !context.mounted) return;
  final messenger = ScaffoldMessenger.of(context);
  final navigator = Navigator.of(context);
  try {
    final panes = await client.newTab(session, name: asked.name, cwd: asked.cwd);
    onCreated?.call();
    final pane = panes.where((p) => p.isTerminal).firstOrNull;
    if (pane == null) {
      messenger.showSnackBar(const SnackBar(content: Text('Opened a new tab')));
      return;
    }
    navigator.push(MaterialPageRoute(
      builder: (_) => TerminalScreen(
        client: client,
        session: session,
        paneId: pane.id,
        title: pane.title,
        columns: pane.columns,
        rows: pane.rows,
      ),
    ));
  } catch (e) {
    messenger.showSnackBar(SnackBar(content: Text('Could not open a tab: $e')));
  }
}

class _NewTabDialog extends StatefulWidget {
  const _NewTabDialog({required this.client, required this.cwd});
  final RemoteClient client;
  final String cwd;

  @override
  State<_NewTabDialog> createState() => _NewTabDialogState();
}

class _NewTabDialogState extends State<_NewTabDialog> {
  final _name = TextEditingController();
  late final _cwd = TextEditingController(text: widget.cwd);

  @override
  void dispose() {
    _name.dispose();
    _cwd.dispose();
    super.dispose();
  }

  void _open() => Navigator.pop(context, (name: _name.text.trim(), cwd: _cwd.text.trim()));

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('New tab'),
      content: Column(mainAxisSize: MainAxisSize.min, children: [
        TextField(
          controller: _name,
          autofocus: true,
          decoration: const InputDecoration(labelText: 'Name (optional)'),
          textInputAction: TextInputAction.next,
        ),
        FolderField(
          client: widget.client,
          controller: _cwd,
          helperText: 'On the computer; ~ is the home folder',
          onSubmitted: (_) => _open(),
        ),
      ]),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
        FilledButton(onPressed: _open, child: const Text('Open')),
      ],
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
  late final List<ZellijPane>? _cached = widget.client.lastPanes[widget.session];

  void _reload() => setState(() => _panes = widget.client.panes(widget.session));

  /// The folder a new tab starts in: the focused terminal's, if it is known.
  Future<void> _newTab() async {
    String? cwd;
    try {
      final panes = await _panes;
      final focused = panes.where((p) => p.isTerminal && p.focused).firstOrNull ??
          panes.where((p) => p.isTerminal).firstOrNull;
      cwd = focused?.cwd;
    } catch (_) {}
    if (!mounted) return;
    await openNewTab(context, widget.client, widget.session, cwd: cwd, onCreated: () {
      if (mounted) _reload();
    });
  }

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
      floatingActionButton: FloatingActionButton.extended(
        onPressed: _newTab,
        icon: const Icon(Icons.add),
        label: const Text('New tab'),
      ),
      body: FutureBuilder<List<ZellijPane>>(
        future: _panes,
        initialData: _cached,
        builder: (context, snapshot) {
          if (!snapshot.hasData && !snapshot.hasError) {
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
          return ListView(padding: const EdgeInsets.only(bottom: 88), children: children);
        },
      ),
    );
  }
}

/// The sidebar, on the main screen and on an attached pane alike: the running Zellij sessions,
/// each with its panes and a "New tab". On a pane, [current] is highlighted (its session open),
/// [onOpen] opens another (in place of it), and [actions] go at the bottom.
class ZellijDrawer extends StatefulWidget {
  const ZellijDrawer({super.key, required this.client, this.current, this.onOpen, this.actions = const []});
  final RemoteClient client;

  /// The pane being viewed, if one is.
  final ({String session, String pane})? current;

  /// Opens a pane (the drawer is closed already); by default, on top of the screen it is on.
  final void Function(String session, ZellijPane pane)? onOpen;
  final List<Widget> actions;

  @override
  State<ZellijDrawer> createState() => _ZellijDrawerState();
}

class _ZellijDrawerState extends State<ZellijDrawer> {
  // (the drawer's state lives only while it is open, so every opening lists afresh - showing the
  // last listing meanwhile)
  late Future<List<ZellijSession>> _sessions = widget.client.zellijSessions();
  int _generation = 0;

  void _reload() => setState(() {
        _sessions = widget.client.zellijSessions();
        _generation++;
      });

  void _open(String session, ZellijPane pane) {
    final navigator = Navigator.of(context);
    final client = widget.client;
    final onOpen = widget.onOpen;
    navigator.pop(); // the drawer
    if (onOpen != null) {
      onOpen(session, pane);
      return;
    }
    navigator.push(MaterialPageRoute(
      builder: (_) => TerminalScreen(
        client: client,
        session: session,
        paneId: pane.id,
        title: pane.title,
        columns: pane.columns,
        rows: pane.rows,
      ),
    ));
  }

  void _newTab(String session) {
    final navigator = Navigator.of(context);
    final client = widget.client;
    final current = widget.current;
    // (in the folder of the pane being viewed, when it is in that session)
    final cwd = current != null && current.session == session
        ? client.lastPanes[session]?.where((p) => p.id == current.pane).firstOrNull?.cwd
        : null;
    navigator.pop(); // the drawer
    openNewTab(navigator.context, client, session, cwd: cwd);
  }

  @override
  Widget build(BuildContext context) {
    final current = widget.current;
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
              initialData: widget.client.lastSessions,
              builder: (context, snapshot) {
                if (snapshot.hasError && widget.client.lastSessions == null) {
                  return EmptyState(icon: Icons.error_outline, text: '${snapshot.error}');
                }
                if (!snapshot.hasData && !snapshot.hasError) return const Center(child: CircularProgressIndicator());
                final sessions = (snapshot.data ?? widget.client.lastSessions!).where((s) => !s.exited).toList();
                if (sessions.isEmpty) {
                  return const EmptyState(icon: Icons.terminal, text: 'No running Zellij sessions.');
                }
                return ListView(padding: EdgeInsets.zero, children: [
                  for (final session in sessions)
                    ExpansionTile(
                      leading: const Icon(Icons.terminal),
                      title: Text(session.name, overflow: TextOverflow.ellipsis),
                      initiallyExpanded: current != null
                          ? current.session == session.name
                          : session.current || sessions.length == 1,
                      children: [
                        _DrawerPanes(
                          key: ValueKey('${session.name}/$_generation'),
                          client: widget.client,
                          session: session.name,
                          current: current?.session == session.name ? current!.pane : null,
                          onOpen: (pane) => _open(session.name, pane),
                        ),
                        ListTile(
                          dense: true,
                          contentPadding: const EdgeInsets.only(left: 32, right: 16),
                          leading: const Icon(Icons.add, size: 18),
                          title: const Text('New tab'),
                          onTap: () => _newTab(session.name),
                        ),
                      ],
                    ),
                ]);
              },
            ),
          ),
          if (widget.actions.isNotEmpty) ...[
            const Divider(height: 1),
            Row(children: [for (final action in widget.actions) Expanded(child: action)]),
          ],
        ]),
      ),
    );
  }
}

class _DrawerPanes extends StatefulWidget {
  const _DrawerPanes({super.key, required this.client, required this.session, required this.onOpen, this.current});
  final RemoteClient client;
  final String session;
  final String? current;
  final void Function(ZellijPane pane) onOpen;

  @override
  State<_DrawerPanes> createState() => _DrawerPanesState();
}

class _DrawerPanesState extends State<_DrawerPanes> {
  late final Future<List<ZellijPane>> _panes = widget.client.panes(widget.session);
  late final List<ZellijPane>? _cached = widget.client.lastPanes[widget.session];

  @override
  Widget build(BuildContext context) {
    return FutureBuilder<List<ZellijPane>>(
      future: _panes,
      initialData: _cached,
      builder: (context, snapshot) {
        if (snapshot.hasError && _cached == null) {
          return ListTile(dense: true, title: Text('${snapshot.error}'));
        }
        if (!snapshot.hasData && !snapshot.hasError) {
          return const Padding(
            padding: EdgeInsets.all(12),
            child: Center(child: SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2))),
          );
        }
        return ListenableBuilder(
          listenable: AppSettings.instance,
          builder: (context, _) {
            final panes = AppSettings.instance.visiblePanes(snapshot.data ?? _cached!)
              ..sort((a, b) => a.tabPosition.compareTo(b.tabPosition));
            if (panes.isEmpty) return const ListTile(dense: true, title: Text('No panes.'));
            return Column(children: [
              for (final pane in panes)
                ListTile(
                  dense: true,
                  selected: pane.id == widget.current,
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
                  onTap: pane.id == widget.current ? () => Navigator.pop(context) : () => widget.onOpen(pane),
                ),
            ]);
          },
        );
      },
    );
  }
}
