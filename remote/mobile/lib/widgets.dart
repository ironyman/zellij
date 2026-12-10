// Small pieces shared by the screens.

import 'package:flutter/material.dart';
import 'package:intl/intl.dart';

import 'api/client.dart';

/// How a state is shown: a label, an icon and a color.
({String label, IconData icon, Color color}) stateLook(String state, ColorScheme colors) {
  return switch (state) {
    'running' || 'working' => (label: 'Running', icon: Icons.autorenew, color: Colors.blue),
    'needs_input' => (label: 'Needs input', icon: Icons.front_hand, color: Colors.orange),
    'idle' => (label: 'Done', icon: Icons.check_circle, color: Colors.green),
    'scheduled' => (label: 'Scheduled', icon: Icons.schedule, color: colors.primary),
    'waiting_usage' => (label: 'Waiting for usage', icon: Icons.hourglass_top, color: colors.tertiary),
    'missed' => (label: 'Missed', icon: Icons.event_busy, color: Colors.red),
    'ended' => (label: 'Ended', icon: Icons.stop_circle_outlined, color: colors.outline),
    'failed' => (label: 'Failed', icon: Icons.error, color: Colors.red),
    _ => (label: 'Not started', icon: Icons.radio_button_unchecked, color: colors.outline),
  };
}

/// The copy / select all menu of a SelectionArea around a lazy list, hidden while the
/// selection is scrolled out of view.
///
/// Once a selected item scrolls away the list disposes it, and the selection has no start
/// or end point. Flutter's default menu then fails a null check as it rebuilds during the
/// scroll (a red error frame in a debug build). The menu comes back with the item.
Widget lazyListSelectionMenu(BuildContext context, SelectableRegionState region) {
  final TextSelectionToolbarAnchors anchors;
  try {
    anchors = region.contextMenuAnchors;
  } on TypeError {
    return const SizedBox.shrink();
  }
  return AdaptiveTextSelectionToolbar.buttonItems(anchors: anchors, buttonItems: region.contextMenuButtonItems);
}

class StateChip extends StatelessWidget {
  const StateChip(this.state, {super.key});
  final String state;

  @override
  Widget build(BuildContext context) {
    final look = stateLook(state, Theme.of(context).colorScheme);
    return Row(mainAxisSize: MainAxisSize.min, children: [
      Icon(look.icon, size: 16, color: look.color),
      const SizedBox(width: 4),
      Text(look.label, style: TextStyle(color: look.color, fontSize: 12, fontWeight: FontWeight.w600)),
    ]);
  }
}

/// A time, as short as it can be: "14:05" today, "Tue 14:05" this week, "3 Nov 14:05" after.
String formatTime(DateTime time, {DateTime? now}) {
  now ??= DateTime.now();
  final today = DateTime(now.year, now.month, now.day);
  final day = DateTime(time.year, time.month, time.day);
  final clock = DateFormat.Hm().format(time);
  final days = day.difference(today).inDays;
  if (days == 0) return clock;
  if (days == 1) return 'tomorrow $clock';
  if (days == -1) return 'yesterday $clock';
  if (days.abs() < 7) return '${DateFormat.E().format(time)} $clock';
  return '${DateFormat.MMMd().format(time)} $clock';
}

/// How long ago, short: "now", "5m", "3h", "2d".
String formatAgo(DateTime time, {DateTime? now}) {
  final elapsed = (now ?? DateTime.now()).difference(time);
  if (elapsed.inMinutes < 1) return 'now';
  if (elapsed.inHours < 1) return '${elapsed.inMinutes}m';
  if (elapsed.inDays < 1) return '${elapsed.inHours}h';
  return '${elapsed.inDays}d';
}

/// Runs a request, telling how it went in a snack bar. Returns whether it worked.
Future<bool> runRequest(BuildContext context, Future<void> Function() request, {String? done}) async {
  final messenger = ScaffoldMessenger.of(context);
  try {
    await request();
    if (done != null) messenger.showSnackBar(SnackBar(content: Text(done)));
    return true;
  } on RequestError catch (e) {
    messenger.showSnackBar(SnackBar(content: Text('Failed: ${e.message}')));
    return false;
  } catch (e) {
    messenger.showSnackBar(SnackBar(content: Text('Failed: $e')));
    return false;
  }
}

/// A message to type into an agent's prompt (or a terminal), in a bottom sheet.
Future<String?> askMessage(BuildContext context, {required String title, String hint = 'Message'}) {
  final controller = TextEditingController();
  return showModalBottomSheet<String>(
    context: context,
    isScrollControlled: true,
    builder: (context) => Padding(
      padding: EdgeInsets.fromLTRB(16, 16, 16, MediaQuery.of(context).viewInsets.bottom + 16),
      child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Text(title, style: Theme.of(context).textTheme.titleMedium, maxLines: 2, overflow: TextOverflow.ellipsis),
        const SizedBox(height: 12),
        TextField(
          controller: controller,
          autofocus: true,
          minLines: 1,
          maxLines: 6,
          textInputAction: TextInputAction.newline,
          decoration: InputDecoration(hintText: hint, border: const OutlineInputBorder()),
        ),
        const SizedBox(height: 12),
        FilledButton.icon(
          icon: const Icon(Icons.send),
          label: const Text('Send'),
          onPressed: () {
            final text = controller.text.trim();
            if (text.isNotEmpty) Navigator.pop(context, text);
          },
        ),
      ]),
    ),
  );
}

/// Shown instead of a list while there is nothing in it.
class EmptyState extends StatelessWidget {
  const EmptyState({super.key, required this.icon, required this.text});
  final IconData icon;
  final String text;

  @override
  Widget build(BuildContext context) {
    final color = Theme.of(context).colorScheme.outline;
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(32),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          Icon(icon, size: 48, color: color),
          const SizedBox(height: 12),
          Text(text, textAlign: TextAlign.center, style: TextStyle(color: color)),
        ]),
      ),
    );
  }
}
