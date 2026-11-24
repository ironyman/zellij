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

/// A forwarded port: connections to `localhost:localPort` on the phone go to `host:port` as the
/// bridge's computer sees it (eg. a web server on its `localhost:3000`).
class PortForward {
  PortForward({required this.localPort, this.host = 'localhost', required this.port, this.enabled = true, this.label = ''});

  final int localPort;
  final String host;
  final int port;
  final bool enabled;

  /// What it is for (eg. "Vite"), shown in the list.
  final String label;

  /// What the phone opens.
  String get url => 'http://localhost:$localPort';

  /// As the native client takes it.
  Map<String, dynamic> toNative() => {'local_port': localPort, 'host': host, 'port': port};

  Map<String, dynamic> toJson() =>
      {'localPort': localPort, 'host': host, 'port': port, 'enabled': enabled, 'label': label};

  factory PortForward.fromJson(Map<String, dynamic> json) => PortForward(
        localPort: _int(json['localPort']) ?? 0,
        host: _string(json['host']) ?? 'localhost',
        port: _int(json['port']) ?? 0,
        enabled: json['enabled'] != false,
        label: _string(json['label']) ?? '',
      );

  PortForward copyWith({int? localPort, String? host, int? port, bool? enabled, String? label}) => PortForward(
        localPort: localPort ?? this.localPort,
        host: host ?? this.host,
        port: port ?? this.port,
        enabled: enabled ?? this.enabled,
        label: label ?? this.label,
      );
}

/// How a forwarded port is doing, as the native client says (its `forwards` event).
class ForwardStatus {
  ForwardStatus({required this.localPort, required this.listening, this.error, this.lastError, this.open = 0});

  final int localPort;
  final bool listening;
  final String? error;

  /// Why its last connection failed (eg. nothing listens on the computer's port), until one works.
  final String? lastError;

  /// Connections open through it now.
  final int open;

  factory ForwardStatus.fromJson(Map<String, dynamic> json) => ForwardStatus(
        localPort: _int(json['local_port']) ?? 0,
        listening: json['listening'] == true,
        error: _string(json['error']),
        lastError: _string(json['last_error']),
        open: _int(json['open']) ?? 0,
      );
}

enum RemoteFileKind { image, video, text }

/// A file a pane shows the path of, as the bridge offers it (`file.find`): the phone can read
/// it by its token.
class RemoteFile {
  RemoteFile({
    required this.token,
    required this.name,
    required this.path,
    required this.kind,
    required this.size,
    this.text = '',
    this.mime = '',
    this.under = false,
  });

  final String token;
  final String name;

  /// Where it is on the computer, and how the screen says it.
  final String path;
  final String text;
  final RemoteFileKind kind;
  final String mime;
  final int size;

  /// Whether it is where the screen was pressed.
  final bool under;

  /// The file's extension, with its dot (`.png`), or nothing.
  String get extension {
    final dot = name.lastIndexOf('.');
    return dot > 0 ? name.substring(dot).toLowerCase() : '';
  }

  static RemoteFile? fromJson(Map<String, dynamic> json) {
    final kind = switch (json['kind']) {
      'image' => RemoteFileKind.image,
      'video' => RemoteFileKind.video,
      'text' => RemoteFileKind.text,
      _ => null,
    };
    final token = _string(json['token']);
    if (kind == null || token == null) return null;
    return RemoteFile(
      token: token,
      name: _string(json['name']) ?? '',
      path: _string(json['path']) ?? '',
      text: _string(json['text']) ?? '',
      kind: kind,
      mime: _string(json['mime']) ?? '',
      size: _int(json['size']) ?? 0,
      under: json['under'] == true,
    );
  }
}

/// A size in bytes, short: "512 B", "3.4 KB", "12 MB".
String formatBytes(int bytes) {
  if (bytes < 1000) return '$bytes B';
  const units = ['KB', 'MB', 'GB', 'TB'];
  var value = bytes / 1000;
  var unit = 0;
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit++;
  }
  return '${value < 10 ? value.toStringAsFixed(1) : value.round()} ${units[unit]}';
}
