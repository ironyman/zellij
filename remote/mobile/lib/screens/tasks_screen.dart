// AI tasks: the list, a task (how it runs, messages to its agent, run now), and the form that
// adds or changes one (prompt, folder, schedule).

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../widgets.dart';
import 'sessions_screen.dart';
import 'terminal_screen.dart';

/// The order of the list: what needs a look first.
const _stateOrder = ['running', 'idle', 'missed', 'scheduled', 'waiting_usage', 'not_started', 'ended'];

class TasksScreen extends StatelessWidget {
  const TasksScreen({super.key, required this.client});
  final RemoteClient client;

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      floatingActionButton: FloatingActionButton(
        tooltip: 'New AI task',
        onPressed: () => Navigator.push(
          context,
          MaterialPageRoute(builder: (_) => TaskFormScreen(client: client)),
        ),
        child: const Icon(Icons.add),
      ),
      body: ListenableBuilder(
        listenable: client,
        builder: (context, _) {
          final state = client.state;
          if (state == null) return const Center(child: CircularProgressIndicator());
          if (state.tasks.isEmpty) {
            return const EmptyState(icon: Icons.task_alt, text: 'No AI tasks yet. Add one with +.');
          }
          int rank(AiTask t) {
            final index = _stateOrder.indexOf(t.state);
            return index < 0 ? _stateOrder.length : index;
          }

          final tasks = [...state.tasks]..sort((a, b) {
              final byState = rank(a).compareTo(rank(b));
              if (byState != 0) return byState;
              final at = (a.at ?? a.lastRun ?? DateTime(0)).compareTo(b.at ?? b.lastRun ?? DateTime(0));
              return a.state == 'scheduled' ? at : -at;
            });
          return ListView.separated(
            padding: const EdgeInsets.only(bottom: 88),
            itemCount: tasks.length,
            separatorBuilder: (_, _) => const Divider(height: 1),
            itemBuilder: (context, index) => _TaskTile(client: client, task: tasks[index]),
          );
        },
      ),
    );
  }
}

String _when(AiTask task) {
  final parts = <String>[];
  if (task.state == 'running' || task.state == 'idle' || task.state == 'ended') {
    if (task.lastRun != null) parts.add('ran ${formatTime(task.lastRun!)}');
  } else if (task.at != null) {
    parts.add(task.usageBelow != null ? 'from ${formatTime(task.at!)}' : formatTime(task.at!));
  }
  if (task.usageBelow != null) parts.add('usage < ${task.usageBelow}%');
  return parts.join(' · ');
}

class _TaskTile extends StatelessWidget {
  const _TaskTile({required this.client, required this.task});
  final RemoteClient client;
  final AiTask task;

  @override
  Widget build(BuildContext context) {
    final when = _when(task);
    return ListTile(
      title: Text(task.title, maxLines: 2, overflow: TextOverflow.ellipsis),
      subtitle: Padding(
        padding: const EdgeInsets.only(top: 4),
        child: Row(children: [
          StateChip(task.state),
          if (when.isNotEmpty) ...[
            const SizedBox(width: 8),
            Flexible(child: Text(when, style: const TextStyle(fontSize: 12), overflow: TextOverflow.ellipsis)),
          ],
        ]),
      ),
      onTap: () => Navigator.push(
        context,
        MaterialPageRoute(builder: (_) => TaskScreen(client: client, taskId: task.id)),
      ),
    );
  }
}

class TaskScreen extends StatelessWidget {
  const TaskScreen({super.key, required this.client, required this.taskId});
  final RemoteClient client;
  final String taskId;

  Future<void> _send(BuildContext context, AiTask task) async {
    final text = await askMessage(context, title: 'Message to ${task.title}');
    if (text == null || !context.mounted) return;
    await runRequest(context, () => client.sendToTask(task.id, text), done: 'Sent');
  }

  Future<void> _delete(BuildContext context, AiTask task) async {
    final yes = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Delete this task?'),
        content: Text(task.title, maxLines: 4, overflow: TextOverflow.ellipsis),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(context, true), child: const Text('Delete')),
        ],
      ),
    );
    if (yes != true || !context.mounted) return;
    if (await runRequest(context, () => client.deleteTask(task.id)) && context.mounted) {
      Navigator.pop(context);
    }
  }

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: client,
      builder: (context, _) {
        final task = client.state?.task(taskId);
        if (task == null) {
          return Scaffold(appBar: AppBar(), body: const EmptyState(icon: Icons.help_outline, text: 'This task is gone.'));
        }
        final session = client.state?.session(task.sessionId);
        final theme = Theme.of(context);
        return Scaffold(
          appBar: AppBar(
            title: const Text('AI task'),
            actions: [
              IconButton(
                tooltip: 'Edit',
                icon: const Icon(Icons.edit),
                onPressed: () => Navigator.push(
                  context,
                  MaterialPageRoute(builder: (_) => TaskFormScreen(client: client, task: task)),
                ),
              ),
              IconButton(tooltip: 'Delete', icon: const Icon(Icons.delete_outline), onPressed: () => _delete(context, task)),
            ],
          ),
          body: ListView(padding: const EdgeInsets.all(16), children: [
            StateChip(task.state),
            const SizedBox(height: 12),
            SelectableText(task.prompt, style: theme.textTheme.bodyLarge),
            const SizedBox(height: 16),
            _Fact('Folder', task.cwd),
            _Fact('Agent', task.agent),
            if (task.at != null) _Fact('Scheduled', formatTime(task.at!)),
            if (task.usageBelow != null) _Fact('Runs when usage is below', '${task.usageBelow}%'),
            if (task.lastRun != null) _Fact('Last run', formatTime(task.lastRun!)),
            if (task.lastSession != null)
              _Fact('Runs in', '${task.lastSession}${task.lastPane != null ? ', pane ${task.lastPane}' : ''}'),
            if (task.exitCode != null) _Fact('Exit code', '${task.exitCode}'),
            if (session != null) ...[
              if (session.activity != null) _Fact('Doing', session.activity!),
              if (session.lastPrompt != null) _Fact('Last prompt', session.lastPrompt!),
            ],
            const SizedBox(height: 24),
            Wrap(spacing: 8, runSpacing: 8, children: [
              if (task.canReceiveMessages)
                FilledButton.icon(
                  onPressed: () => _send(context, task),
                  icon: const Icon(Icons.send),
                  label: const Text('Message'),
                ),
              if (task.canReceiveMessages && task.lastSession != null && task.lastPane != null)
                OutlinedButton.icon(
                  onPressed: () => Navigator.push(
                    context,
                    MaterialPageRoute(
                      builder: (_) => TerminalScreen(
                        client: client,
                        session: task.lastSession!,
                        paneId: 'terminal_${task.lastPane}',
                        title: task.title,
                      ),
                    ),
                  ),
                  icon: const Icon(Icons.terminal),
                  label: const Text('Open pane'),
                ),
              if (session != null)
                OutlinedButton.icon(
                  onPressed: () => Navigator.push(
                    context,
                    MaterialPageRoute(builder: (_) => SessionScreen(client: client, sessionId: session.id)),
                  ),
                  icon: const Icon(Icons.smart_toy_outlined),
                  label: const Text('Claude session'),
                ),
              if (task.state != 'running')
                OutlinedButton.icon(
                  onPressed: () => runRequest(
                    context,
                    () => client.runTask(task.id),
                    done: 'It starts within seconds in a running Zellij session',
                  ),
                  icon: const Icon(Icons.play_arrow),
                  label: const Text('Run now'),
                ),
            ]),
          ]),
        );
      },
    );
  }
}

class _Fact extends StatelessWidget {
  const _Fact(this.label, this.value);
  final String label;
  final String value;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.only(bottom: 10),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Text(label, style: theme.textTheme.labelSmall?.copyWith(color: theme.colorScheme.outline)),
        SelectableText(value, minLines: 1, maxLines: 6),
      ]),
    );
  }
}

class TaskFormScreen extends StatefulWidget {
  const TaskFormScreen({super.key, required this.client, this.task});
  final RemoteClient client;
  final AiTask? task;

  @override
  State<TaskFormScreen> createState() => _TaskFormScreenState();
}

enum _When { manual, at, usage }

class _TaskFormScreenState extends State<TaskFormScreen> {
  late final _prompt = TextEditingController(text: widget.task?.prompt ?? '');
  late final _cwd = TextEditingController(text: widget.task?.cwd ?? _lastCwd());
  late final _agent = TextEditingController(text: widget.task?.agent ?? 'claude');
  late _When _when = widget.task?.usageBelow != null
      ? _When.usage
      : widget.task?.at != null
          ? _When.at
          : _When.manual;
  late DateTime _at = widget.task?.at ?? DateTime.now().add(const Duration(hours: 1));
  late double _usage = (widget.task?.usageBelow ?? 50).toDouble();
  late bool _everyTurn = widget.task?.notifyEveryTurn ?? false;
  bool _saving = false;

  /// New tasks start in the folder of the last one.
  String _lastCwd() {
    final tasks = widget.client.state?.tasks ?? [];
    return tasks.isEmpty ? '' : tasks.last.cwd;
  }

  Future<void> _pickTime() async {
    final date = await showDatePicker(
      context: context,
      initialDate: _at,
      firstDate: DateTime.now().subtract(const Duration(days: 1)),
      lastDate: DateTime.now().add(const Duration(days: 365)),
    );
    if (date == null || !mounted) return;
    final time = await showTimePicker(context: context, initialTime: TimeOfDay.fromDateTime(_at));
    if (time == null) return;
    setState(() => _at = DateTime(date.year, date.month, date.day, time.hour, time.minute));
  }

  Future<void> _save() async {
    if (_prompt.text.trim().isEmpty) {
      ScaffoldMessenger.of(context).showSnackBar(const SnackBar(content: Text('The prompt is empty')));
      return;
    }
    setState(() => _saving = true);
    final seconds = _at.millisecondsSinceEpoch ~/ 1000;
    final task = {
      if (widget.task != null) 'id': widget.task!.id,
      'prompt': _prompt.text,
      'cwd': _cwd.text.trim(),
      'agent': _agent.text.trim(),
      // a task waiting for usage counts from when it was saved (as the palette does)
      'at': switch (_when) {
        _When.manual => null,
        _When.at => seconds,
        _When.usage => DateTime.now().millisecondsSinceEpoch ~/ 1000,
      },
      'usage_below': _when == _When.usage ? _usage.round() : null,
      'notify_every_turn': _everyTurn,
    };
    final saved = await runRequest(context, () => widget.client.upsertTask(task));
    if (!mounted) return;
    setState(() => _saving = false);
    if (saved) Navigator.pop(context);
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        title: Text(widget.task == null ? 'New AI task' : 'Edit AI task'),
        actions: [
          TextButton(onPressed: _saving ? null : _save, child: const Text('Save')),
        ],
      ),
      body: ListView(padding: const EdgeInsets.all(16), children: [
        TextField(
          controller: _prompt,
          autofocus: widget.task == null,
          minLines: 3,
          maxLines: 12,
          decoration: const InputDecoration(labelText: 'Prompt', border: OutlineInputBorder(), alignLabelWithHint: true),
        ),
        const SizedBox(height: 12),
        TextField(
          controller: _cwd,
          autocorrect: false,
          decoration: const InputDecoration(
            labelText: 'Folder',
            helperText: 'Where the agent runs (the home folder if empty)',
            border: OutlineInputBorder(),
          ),
        ),
        const SizedBox(height: 12),
        TextField(
          controller: _agent,
          autocorrect: false,
          decoration: const InputDecoration(
            labelText: 'Agent',
            helperText: 'The command the prompt is given to, eg. claude --model opus',
            border: OutlineInputBorder(),
          ),
        ),
        const SizedBox(height: 20),
        Text('When', style: Theme.of(context).textTheme.titleSmall),
        const SizedBox(height: 8),
        SegmentedButton<_When>(
          segments: const [
            ButtonSegment(value: _When.manual, label: Text('By hand'), icon: Icon(Icons.touch_app)),
            ButtonSegment(value: _When.at, label: Text('At a time'), icon: Icon(Icons.schedule)),
            ButtonSegment(value: _When.usage, label: Text('Usage'), icon: Icon(Icons.hourglass_top)),
          ],
          selected: {_when},
          onSelectionChanged: (selected) => setState(() => _when = selected.first),
        ),
        const SizedBox(height: 12),
        if (_when == _When.at)
          ListTile(
            contentPadding: EdgeInsets.zero,
            leading: const Icon(Icons.event),
            title: Text(formatTime(_at)),
            subtitle: const Text('Tap to change'),
            onTap: _pickTime,
          ),
        if (_when == _When.usage) ...[
          Text('Run as soon as the Claude session usage is below ${_usage.round()}%'),
          Slider(value: _usage, min: 5, max: 100, divisions: 19, label: '${_usage.round()}%', onChanged: (v) => setState(() => _usage = v)),
        ],
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          title: const Text('Notify every turn'),
          subtitle: const Text('Not only when it first finishes'),
          value: _everyTurn,
          onChanged: (value) => setState(() => _everyTurn = value),
        ),
      ]),
    );
  }
}
