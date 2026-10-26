// The state the bridge sends (see remote/docs/PROTOCOL.md). Ids that are 64-bit numbers on the host
// are strings; times are seconds since the epoch.

DateTime? _time(Object? seconds) =>
    seconds is num ? DateTime.fromMillisecondsSinceEpoch((seconds * 1000).round()) : null;

String? _string(Object? value) => value is String ? value : null;

int? _int(Object? value) => value is num ? value.toInt() : null;

class AiTask {
  AiTask({
    required this.id,
    required this.prompt,
    required this.cwd,
    required this.agent,
    this.at,
    this.usageBelow,
    this.notifyEveryTurn = false,
    this.lastRun,
    this.lastSession,
    this.lastPane,
    this.runStatus,
    this.exitCode,
    this.runUpdated,
    this.state = 'not_started',
    this.sessionId,
  });

  final String id;
  final String prompt;
  final String cwd;
  final String agent;
  final DateTime? at;
  final int? usageBelow;
  final bool notifyEveryTurn;
  final DateTime? lastRun;
  final String? lastSession;
  final int? lastPane;
  final String? runStatus;
  final int? exitCode;
  final DateTime? runUpdated;

  /// scheduled | missed | waiting_usage | running | idle | ended | not_started
  final String state;
  final String? sessionId;

  factory AiTask.fromJson(Map<String, dynamic> json) => AiTask(
        id: json['id'] as String,
        prompt: _string(json['prompt']) ?? '',
        cwd: _string(json['cwd']) ?? '',
        agent: _string(json['agent']) ?? 'claude',
        at: _time(json['at']),
        usageBelow: _int(json['usage_below']),
        notifyEveryTurn: json['notify_every_turn'] == true,
        lastRun: _time(json['last_run']),
        lastSession: _string(json['last_session']),
        lastPane: _int(json['last_pane']),
        runStatus: _string(json['run_status']),
        exitCode: _int(json['exit_code']),
        runUpdated: _time(json['run_updated']),
        state: _string(json['state']) ?? 'not_started',
        sessionId: _string(json['session_id']),
      );

  /// Whether a message can be typed into its agent (its last run is still open).
  bool get canReceiveMessages => state == 'running' || state == 'idle';

  /// The first line of the prompt, short.
  String get title {
    final line = prompt.split(RegExp(r'\s+')).where((w) => w.isNotEmpty).join(' ');
    return line.isEmpty ? '(no prompt)' : line;
  }
}

class ClaudeSession {
  ClaudeSession({
    required this.id,
    required this.cwd,
    required this.state,
    this.title,
    this.zellijSession,
    this.pane,
    this.endReason,
    this.activity,
    this.firstPrompt,
    this.lastPrompt,
    this.started,
    this.updated,
    this.taskId,
  });

  final String id;
  final String cwd;

  /// working | needs_input | idle | ended
  final String state;
  final String? title;
  final String? zellijSession;
  final int? pane;
  final String? endReason;
  final String? activity;
  final String? firstPrompt;
  final String? lastPrompt;
  final DateTime? started;
  final DateTime? updated;
  final String? taskId;

  factory ClaudeSession.fromJson(Map<String, dynamic> json) => ClaudeSession(
        id: json['id'] as String,
        cwd: _string(json['cwd']) ?? '',
        state: _string(json['state']) ?? 'idle',
        title: _string(json['title']),
        zellijSession: _string(json['zellij_session']),
        pane: _int(json['pane']),
        endReason: _string(json['end_reason']),
        activity: _string(json['activity']),
        firstPrompt: _string(json['first_prompt']),
        lastPrompt: _string(json['last_prompt']),
        started: _time(json['started']),
        updated: _time(json['updated']),
        taskId: _string(json['task_id']),
      );

  bool get isLive => state != 'ended';
  bool get canReceiveMessages => isLive && zellijSession != null && pane != null;

  /// What it is about: its title, else its first prompt, else its folder.
  String get name {
    if (title != null && title!.isNotEmpty) return title!;
    final prompt = firstPrompt?.split(RegExp(r'\s+')).where((w) => w.isNotEmpty).join(' ');
    if (prompt != null && prompt.isNotEmpty) return prompt;
    return cwd;
  }
}

class HostState {
  HostState({required this.hostName, required this.tasks, required this.sessions, this.updated});

  final String hostName;
  final List<AiTask> tasks;
  final List<ClaudeSession> sessions;
  final DateTime? updated;

  factory HostState.fromJson(Map<String, dynamic> json) {
    final host = json['host'];
    return HostState(
      hostName: host is Map ? (_string(host['name']) ?? '') : '',
      tasks: [
        for (final task in (json['tasks'] as List? ?? const []))
          AiTask.fromJson(Map<String, dynamic>.from(task as Map)),
      ],
      sessions: [
        for (final session in (json['sessions'] as List? ?? const []))
          ClaudeSession.fromJson(Map<String, dynamic>.from(session as Map)),
      ],
      updated: _time(json['updated']),
    );
  }

  AiTask? task(String id) {
    for (final task in tasks) {
      if (task.id == id) return task;
    }
    return null;
  }

  ClaudeSession? session(String? id) {
    for (final session in sessions) {
      if (session.id == id) return session;
    }
    return null;
  }
}

class Notice {
  Notice({
    required this.id,
    required this.title,
    required this.body,
    required this.kind,
    this.taskId,
    this.sessionId,
    this.time,
  });

  final String id;
  final String title;
  final String body;

  /// started | done | failed | exited | needs_input | info
  final String kind;
  final String? taskId;
  final String? sessionId;
  final DateTime? time;

  factory Notice.fromJson(Map<String, dynamic> json) => Notice(
        id: _string(json['id']) ?? '',
        title: _string(json['title']) ?? '',
        body: _string(json['body']) ?? '',
        kind: _string(json['kind']) ?? 'info',
        taskId: _string(json['task_id']),
        sessionId: _string(json['session_id']),
        time: _time(json['time']) ?? DateTime.now(),
      );
}

class ZellijSession {
  ZellijSession({required this.name, this.current = false, this.exited = false});

  final String name;
  final bool current;
  final bool exited;

  factory ZellijSession.fromJson(Map<String, dynamic> json) => ZellijSession(
        name: json['name'] as String,
        current: json['current'] == true,
        exited: json['exited'] == true,
      );
}

class ZellijPane {
  ZellijPane({
    required this.id,
    required this.kind,
    required this.title,
    required this.tabName,
    required this.tabPosition,
    this.command,
    this.cwd,
    this.focused = false,
    this.floating = false,
    this.exited = false,
    this.rows = 24,
    this.columns = 80,
  });

  /// `terminal_3`, `plugin_2`
  final String id;
  final String kind;
  final String title;
  final String tabName;
  final int tabPosition;
  final String? command;
  final String? cwd;
  final bool focused;
  final bool floating;
  final bool exited;
  final int rows;
  final int columns;

  bool get isTerminal => kind == 'terminal';

  factory ZellijPane.fromJson(Map<String, dynamic> json) => ZellijPane(
        id: json['id'] as String,
        kind: _string(json['kind']) ?? 'terminal',
        title: _string(json['title']) ?? '',
        tabName: _string(json['tab_name']) ?? '',
        tabPosition: _int(json['tab_position']) ?? 0,
        command: _string(json['command']),
        cwd: _string(json['cwd']),
        focused: json['focused'] == true,
        floating: json['floating'] == true,
        exited: json['exited'] == true,
        rows: _int(json['rows']) ?? 24,
        columns: _int(json['columns']) ?? 80,
      );
}
