// Claude Code sessions tracked by the palette's hooks: what each does, and messages to it.

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../widgets.dart';
import 'chat_screen.dart';
import 'terminal_screen.dart';

const _stateOrder = ['needs_input', 'working', 'idle', 'ended'];

class SessionsScreen extends StatefulWidget {
  const SessionsScreen({super.key, required this.client});
  final RemoteClient client;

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
                        onTap: () => Navigator.push(
                          context,
                          MaterialPageRoute(builder: (_) => ChatScreen(client: client, sessionId: session.id)),
                        ),
                      );
                    },
                  ),
          ),
        ]);
      },
    );
  }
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
                      () => client.paneKeys(session.zellijSession!, 'terminal_${session.pane}', ['Esc']),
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
