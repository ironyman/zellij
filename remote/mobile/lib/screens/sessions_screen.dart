// Claude Code sessions tracked by the palette's hooks: what each does, and messages to it.

import 'dart:async';

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../widgets.dart';
import 'chat_screen.dart';
import 'folder_picker.dart';
import 'terminal_screen.dart';

const _stateOrder = ['needs_input', 'working', 'idle', 'ended'];

class SessionsScreen extends StatefulWidget {
  const SessionsScreen({super.key, required this.client, this.onOpen});
  final RemoteClient client;

  /// Opens a session's chat (in the home screen's Chat tab); by default, on top of this screen.
  final void Function(ClaudeSession session)? onOpen;

  @override
  State<SessionsScreen> createState() => _SessionsScreenState();
}

class _SessionsScreenState extends State<SessionsScreen> {
  bool _showEnded = false;

  @override
  Widget build(BuildContext context) {
    final client = widget.client;
    return ListenableBuilder(
      listenable: client,
      builder: (context, _) {
        final state = client.state;
        if (state == null) return const Center(child: CircularProgressIndicator());
        final sessions = state.sessions.where((s) => _showEnded || s.isLive).toList()
          ..sort((a, b) {
            final byState = _stateOrder.indexOf(a.state).compareTo(_stateOrder.indexOf(b.state));
            if (byState != 0) return byState;
            return (b.updated ?? DateTime(0)).compareTo(a.updated ?? DateTime(0));
          });
        final ended = state.sessions.where((s) => !s.isLive).length;
        return Stack(children: [
          _list(context, client, sessions, ended),
          Positioned(
            right: 16,
            bottom: 16,
            child: FloatingActionButton.extended(
              heroTag: 'new-agent-session',
              onPressed: () => openNewAgentSession(context, client),
              icon: const Icon(Icons.add),
              label: const Text('New session'),
            ),
          ),
        ]);
      },
    );
  }

  Widget _list(BuildContext context, RemoteClient client, List<ClaudeSession> sessions, int ended) {
    return Column(children: [
          if (ended > 0)
            SwitchListTile(
              dense: true,
              title: Text('Show ended sessions ($ended)'),
              value: _showEnded,
              onChanged: (value) => setState(() => _showEnded = value),
            ),
          Expanded(
            child: sessions.isEmpty
                ? const EmptyState(
                    icon: Icons.smart_toy_outlined,
                    text: 'No Claude sessions. Turn on "Track Claude sessions" in the command palette.',
                  )
                : ListView.separated(
                    // (room for the button)
                    padding: const EdgeInsets.only(bottom: 88),
                    itemCount: sessions.length,
                    separatorBuilder: (_, _) => const Divider(height: 1),
                    itemBuilder: (context, index) {
                      final session = sessions[index];
                      return ListTile(
                        title: Text(session.name, maxLines: 2, overflow: TextOverflow.ellipsis),
                        subtitle: Padding(
                          padding: const EdgeInsets.only(top: 4),
                          child: Row(children: [
                            StateChip(session.state),
                            const SizedBox(width: 8),
                            Flexible(
                              child: Text(
                                [
                                  if (session.activity != null && session.isLive) session.activity!,
                                  if (session.updated != null) formatAgo(session.updated!),
                                ].join(' · '),
                                style: const TextStyle(fontSize: 12),
                                overflow: TextOverflow.ellipsis,
                              ),
                            ),
                          ]),
                        ),
                        onTap: () => widget.onOpen != null
                            ? widget.onOpen!(session)
                            : Navigator.push(
                                context,
                                MaterialPageRoute(builder: (_) => ChatScreen(client: client, sessionId: session.id)),
                              ),
                      );
                    },
                  ),
          ),
        ]);
  }
}

/// The AI agents Zellij can open in a tab, as the bridge names them, and their labels.
const _agents = [
  ('claude', 'Claude'),
  ('codex', 'Codex'),
  ('opencode', 'OpenCode'),
  ('antigravity', 'Antigravity'),
];

/// Asks for a Zellij session, an AI agent and a folder, opens the agent in a new tab there, and
/// then its chat (Claude, once the computer sees its conversation: with [onChat] if given, else
/// as a page of its own) or else its pane.
Future<void> openNewAgentSession(
  BuildContext context,
  RemoteClient client, {
  void Function(String sessionId)? onChat,
}) async {
  // (recent folders first, to pick from)
  final sessions = [...?client.state?.sessions]
    ..sort((a, b) => (b.updated ?? DateTime(0)).compareTo(a.updated ?? DateTime(0)));
  final folders = <String>{
    for (final session in sessions)
      if (session.cwd.isNotEmpty) session.cwd,
  }.take(6).toList();
  final asked = await showDialog<({String session, bool start, String agent, String cwd})>(
    context: context,
    builder: (_) => _NewAgentDialog(client: client, folders: folders),
  );
  if (asked == null || !context.mounted) return;
  final messenger = ScaffoldMessenger.of(context);
  final navigator = Navigator.of(context);
  try {
    // (a new session: started first, in the background)
    var session = asked.session;
    if (asked.start) {
      messenger.showSnackBar(SnackBar(content: Text(session.isEmpty ? 'Starting a session…' : 'Starting $session…')));
      session = await client.startSession(session);
      messenger.hideCurrentSnackBar();
    }
    final panes = await client.newAgentTab(session, asked.agent, cwd: asked.cwd);
    final pane = panes.where((p) => p.isTerminal).firstOrNull;
    if (pane == null) {
      messenger.showSnackBar(const SnackBar(content: Text('Opened a new tab')));
      return;
    }
    if (asked.agent == 'claude') {
      messenger.showSnackBar(const SnackBar(content: Text('Starting Claude…'), duration: _waitForChat));
      final started = await _sessionInPane(client, session, pane.id);
      messenger.hideCurrentSnackBar();
      if (started != null) {
        if (onChat != null) {
          onChat(started.id);
        } else {
          navigator.push(MaterialPageRoute(builder: (_) => ChatScreen(client: client, sessionId: started.id)));
        }
        return;
      }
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
    messenger.showSnackBar(SnackBar(content: Text('Could not start it: $e')));
  }
}

/// How long a new Claude has to show up before its pane is opened instead of its chat.
const _waitForChat = Duration(seconds: 20);

/// The live Claude session in the pane of the Zellij session, once the computer reports it (it
/// starts, writes which conversation it holds, and the computer looks for it every few seconds),
/// or null if it does not within [_waitForChat].
Future<ClaudeSession?> _sessionInPane(RemoteClient client, String session, String paneId) {
  ClaudeSession? find() => client.state?.sessions
      .where((s) => s.isLive && s.zellijSession == session && 'terminal_${s.pane}' == paneId)
      .firstOrNull;
  final found = find();
  if (found != null) return Future.value(found);
  final completer = Completer<ClaudeSession?>();
  void check() {
    final found = find();
    if (found != null && !completer.isCompleted) completer.complete(found);
  }

  client.addListener(check);
  final timer = Timer(_waitForChat, () {
    if (!completer.isCompleted) completer.complete(null);
  });
  return completer.future.whenComplete(() {
    client.removeListener(check);
    timer.cancel();
  });
}

class _NewAgentDialog extends StatefulWidget {
  const _NewAgentDialog({required this.client, required this.folders});
  final RemoteClient client;

  /// Folders recent sessions ran in.
  final List<String> folders;

  @override
  State<_NewAgentDialog> createState() => _NewAgentDialogState();
}

class _NewAgentDialogState extends State<_NewAgentDialog> {
  late final Future<List<ZellijSession>> _sessions = widget.client.zellijSessions();
  final _cwd = TextEditingController();
  final _newName = TextEditingController();

  /// The session picked: a running one, or [_newSession].
  String? _session;
  List<ZellijSession> _known = const [];

  /// Stands for "a new session" among the choices (no session name has a NUL in it).
  static const _newSession = '\u0000new';
  String _agent = 'claude';

  @override
  void initState() {
    super.initState();
    _known = widget.client.lastSessions ?? const [];
    _session = _defaultSession(_known);
    _sessions.then((sessions) {
      if (!mounted) return;
      setState(() {
        _known = sessions;
        if (_session == null || !sessions.any((s) => s.name == _session)) _session = _defaultSession(sessions);
      });
    }, onError: (_) {});
  }

  /// The current session, else the first running one, else a new one.
  static String? _defaultSession(List<ZellijSession>? sessions) {
    final running = sessions ?? const <ZellijSession>[];
    return (running.where((s) => s.current).firstOrNull ?? running.firstOrNull)?.name ?? _newSession;
  }

  @override
  void dispose() {
    _cwd.dispose();
    _newName.dispose();
    super.dispose();
  }

  void _open() {
    final session = _session;
    if (session == null) return;
    final isNew = session == _newSession;
    Navigator.pop(context, (
      session: isNew ? _newName.text.trim() : session,
      start: isNew,
      agent: _agent,
      cwd: _cwd.text.trim(),
    ));
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('New session'),
      content: SingleChildScrollView(
        child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
          FutureBuilder<List<ZellijSession>>(
            future: _sessions,
            initialData: widget.client.lastSessions,
            builder: (context, snapshot) {
              if (snapshot.hasError && _known.isEmpty) return Text('${snapshot.error}');
              final running = _known;
              return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                DropdownButtonFormField<String>(
                  // (rebuilt with the default once the sessions are listed)
                  key: ValueKey(_known.map((s) => s.name).join('/')),
                  initialValue: _session,
                  isExpanded: true,
                  decoration: const InputDecoration(labelText: 'Zellij session'),
                  items: [
                    for (final s in running)
                      DropdownMenuItem(value: s.name, child: Text(s.name, overflow: TextOverflow.ellipsis)),
                    const DropdownMenuItem(value: _newSession, child: Text('New session')),
                  ],
                  onChanged: (value) => setState(() => _session = value),
                ),
                if (_session == _newSession)
                  TextField(
                    controller: _newName,
                    decoration: const InputDecoration(labelText: 'New session\'s name', helperText: 'Optional: one is made up'),
                  ),
              ]);
            },
          ),
          const SizedBox(height: 16),
          Wrap(spacing: 8, runSpacing: 4, children: [
            for (final (name, label) in _agents)
              ChoiceChip(
                label: Text(label),
                selected: _agent == name,
                onSelected: (_) => setState(() => _agent = name),
              ),
          ]),
          const SizedBox(height: 8),
          FolderField(
            client: widget.client,
            controller: _cwd,
            helperText: 'On the computer; ~ is the home folder.\nBy default, the focused pane\'s.',
            onSubmitted: (_) => _open(),
          ),
          if (widget.folders.isNotEmpty) ...[
            const SizedBox(height: 8),
            Wrap(spacing: 6, runSpacing: 4, children: [
              for (final folder in widget.folders)
                ActionChip(
                  label: Text(_shortFolder(folder), overflow: TextOverflow.ellipsis),
                  tooltip: folder,
                  onPressed: () => setState(() => _cwd.text = folder),
                ),
            ]),
          ],
        ]),
      ),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
        FilledButton(onPressed: _session == null ? null : _open, child: const Text('Start')),
      ],
    );
  }
}

/// A folder's last part (`repo` for `C:\src\repo`).
String _shortFolder(String folder) {
  final parts = folder.split(RegExp(r'[\\/]')).where((p) => p.isNotEmpty).toList();
  return parts.isEmpty ? folder : parts.last;
}

class SessionScreen extends StatelessWidget {
  const SessionScreen({super.key, required this.client, required this.sessionId});
  final RemoteClient client;
  final String sessionId;

  Future<void> _send(BuildContext context, ClaudeSession session, String text) =>
      runRequest(context, () => client.sendToSession(session.id, text), done: 'Sent');

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: client,
      builder: (context, _) {
        final session = client.state?.session(sessionId);
        if (session == null) {
          return Scaffold(appBar: AppBar(), body: const EmptyState(icon: Icons.help_outline, text: 'This session is gone.'));
        }
        final theme = Theme.of(context);
        Text label(String text) =>
            Text(text, style: theme.textTheme.labelSmall?.copyWith(color: theme.colorScheme.outline));
        return Scaffold(
          appBar: AppBar(title: const Text('Claude session')),
          body: ListView(padding: const EdgeInsets.all(16), children: [
            Text(session.name, style: theme.textTheme.titleMedium),
            const SizedBox(height: 8),
            StateChip(session.state),
            if (session.activity != null && session.isLive) ...[
              const SizedBox(height: 12),
              label(session.state == 'needs_input' ? 'Waiting for' : 'Doing'),
              SelectableText(session.activity!),
            ],
            const SizedBox(height: 12),
            label('Folder'),
            SelectableText(session.cwd),
            if (session.zellijSession != null) ...[
              const SizedBox(height: 12),
              label('Runs in'),
              Text('${session.zellijSession}${session.pane != null ? ', pane ${session.pane}' : ''}'),
            ],
            if (session.endReason != null) ...[
              const SizedBox(height: 12),
              label('Ended'),
              Text(session.endReason!),
            ],
            if (session.lastPrompt != null) ...[
              const SizedBox(height: 12),
              label('Last prompt'),
              SelectableText(session.lastPrompt!, minLines: 1, maxLines: 12),
            ],
            const SizedBox(height: 24),
            if (session.canReceiveMessages) ...[
              // the usual answers to a permission prompt, one tap away
              if (session.state == 'needs_input')
                Wrap(spacing: 8, runSpacing: 8, children: [
                  ActionChip(
                    avatar: const Icon(Icons.check, size: 18),
                    label: const Text('Yes (1)'),
                    onPressed: () => _send(context, session, '1'),
                  ),
                  ActionChip(
                    avatar: const Icon(Icons.done_all, size: 18),
                    label: const Text('Yes, don\'t ask again (2)'),
                    onPressed: () => _send(context, session, '2'),
                  ),
                  ActionChip(
                    avatar: const Icon(Icons.close, size: 18),
                    label: const Text('No (Esc)'),
                    onPressed: () => runRequest(
                      context,
                      () => client.sessionKey(session.id, 'Esc'),
                      done: 'Sent',
                    ),
                  ),
                ]),
              const SizedBox(height: 12),
              Wrap(spacing: 8, runSpacing: 8, children: [
                FilledButton.icon(
                  onPressed: () async {
                    final text = await askMessage(context, title: 'Message to ${session.name}');
                    if (text != null && context.mounted) await _send(context, session, text);
                  },
                  icon: const Icon(Icons.send),
                  label: const Text('Message'),
                ),
                if (session.inPane)
                  OutlinedButton.icon(
                    onPressed: () => Navigator.push(
                      context,
                      MaterialPageRoute(
                        builder: (_) => TerminalScreen(
                          client: client,
                          session: session.zellijSession!,
                          paneId: 'terminal_${session.pane}',
                          title: session.name,
                        ),
                      ),
                    ),
                    icon: const Icon(Icons.terminal),
                    label: const Text('Open pane'),
                  ),
              ]),
            ],
          ]),
        );
      },
    );
  }
}
