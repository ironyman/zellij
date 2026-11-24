// The last notifications of the host, newest first.

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../notifications.dart';
import '../widgets.dart';

class ActivityScreen extends StatelessWidget {
  const ActivityScreen({super.key, required this.client, required this.onOpen});
  final RemoteClient client;
  final void Function(NoticeTarget target) onOpen;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: client,
      builder: (context, _) {
        if (client.notices.isEmpty) {
          return const EmptyState(icon: Icons.notifications_none, text: 'Nothing happened yet.');
        }
        return ListView.separated(
          itemCount: client.notices.length,
          separatorBuilder: (_, _) => const Divider(height: 1),
          itemBuilder: (context, index) {
            final notice = client.notices[index];
            final state = switch (notice.kind) {
              'done' => 'idle',
              'started' => 'running',
              'exited' => 'ended',
              final kind => kind,
            };
            final look = stateLook(state, Theme.of(context).colorScheme);
            return ListTile(
              leading: Icon(look.icon, color: look.color),
              title: Text(notice.title),
              subtitle: Text(notice.body, maxLines: 2, overflow: TextOverflow.ellipsis),
              trailing: notice.time == null ? null : Text(formatAgo(notice.time!)),
              onTap: notice.taskId == null && notice.sessionId == null
                  ? null
                  : () => onOpen((hostId: null, taskId: notice.taskId, sessionId: notice.sessionId)),
            );
          },
        );
      },
    );
  }
}
