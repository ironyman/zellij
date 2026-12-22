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
    this.console = false,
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

  /// Not in a Zellij pane, but in a terminal on the computer whose console what is sent is typed
  /// into (Windows)
  final bool console;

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
        console: json['console'] == true,
      );

  bool get isLive => state != 'ended';

  /// Whether it runs in a Zellij pane (which can be opened, and keys sent to).
  bool get inPane => isLive && zellijSession != null && pane != null;

  /// Whether messages (and keys, eg. Esc) can be sent to it: in its pane, or typed into the
  /// terminal it runs in on the computer.
  bool get canReceiveMessages => inPane || (isLive && console);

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

enum ChatRole { user, assistant, thinking, tool, result, note }

/// An image in a chat message: its data comes with `session.entry` (see [ChatMessage.offset]).
class ChatImage {
  ChatImage({required this.mediaType, required this.size, this.data});

  final String mediaType;

  /// Its size in base64 (about 4/3 of its bytes).
  final int size;
  final String? data;

  int get bytes => size * 3 ~/ 4;
}

/// A message of a Claude session's conversation, as the bridge reads it from the transcript
/// (`session.transcript`; see remote/docs/PROTOCOL.md).
class ChatMessage {
  ChatMessage({
    required this.id,
    required this.role,
    required this.text,
    this.kind,
    this.offset = 0,
    this.cut,
    this.time,
    this.tool,
    this.toolId,
    this.detail,
    this.diff,
    this.error = false,
    this.agent,
    this.images = const [],
    this.files = const [],
  });

  final String id;
  final ChatRole role;
  final String text;

  /// What kind of note (`output`, `interrupted`, `compacted`, `hook`, `edited`, `task`,
  /// `reminder`, `meta`, `attachment`), of user message (`command`, `queued`) or of thinking
  /// (`redacted`).
  final String? kind;

  /// Where its line starts in the transcript: what `session.entry` reads it whole by.
  final int offset;

  /// How long its text is, when what came was cut.
  final int? cut;
  final DateTime? time;

  /// For a tool call (and its result): the tool's name (`Bash`, `Edit`...) and the call's id.
  final String? tool;
  final String? toolId;

  /// A tool call's input (JSON), or a note's details.
  final String? detail;

  /// A tool result's diff (for edits), unified.
  final String? diff;

  /// A tool result: whether the call failed.
  final bool error;

  /// A tool result: the sub agent it ran, whose conversation can be read (`agent`).
  final String? agent;
  final List<ChatImage> images;

  /// The files it mentions, which the phone can open.
  final List<RemoteFile> files;

  static ChatMessage? fromJson(Map<String, dynamic> json) {
    final role = switch (json['role']) {
      'user' => ChatRole.user,
      'assistant' => ChatRole.assistant,
      'thinking' => ChatRole.thinking,
      'tool' => ChatRole.tool,
      'result' => ChatRole.result,
      'note' => ChatRole.note,
      _ => null,
    };
    if (role == null) return null;
    final time = _string(json['time']);
    return ChatMessage(
      id: _string(json['id']) ?? '',
      role: role,
      text: _string(json['text']) ?? '',
      kind: _string(json['kind']),
      offset: _int(json['offset']) ?? 0,
      cut: _int(json['cut']),
      time: time == null ? null : DateTime.tryParse(time)?.toLocal(),
      tool: _string(json['tool']),
      toolId: _string(json['tool_id']),
      detail: _string(json['detail']),
      diff: _string(json['diff']),
      error: json['error'] == true,
      agent: _string(json['agent']),
      images: [
        for (final i in json['images'] as List? ?? const [])
          if (i is Map)
            ChatImage(
              mediaType: _string(i['media_type']) ?? 'image/png',
              size: _int(i['size']) ?? 0,
              data: _string(i['data']),
            ),
      ],
      files: [
        for (final f in json['files'] as List? ?? const [])
          if (f is Map)
            if (RemoteFile.fromJson(Map<String, dynamic>.from(f)) case final file?) file,
      ],
    );
  }
}

/// A piece of a transcript: its messages, the bytes they come from (`start` to `end`), the
/// transcript's size, and whether more follows `end`.
class TranscriptPiece {
  TranscriptPiece({required this.messages, required this.start, required this.end, required this.size, this.more = false});

  final List<ChatMessage> messages;
  final int start;
  final int end;
  final int size;
  final bool more;

  factory TranscriptPiece.fromJson(Map<String, dynamic> json) => TranscriptPiece(
        messages: [
          for (final m in json['messages'] as List? ?? const [])
            if (m is Map)
              if (ChatMessage.fromJson(Map<String, dynamic>.from(m)) case final message?) message,
        ],
        start: _int(json['start']) ?? 0,
        end: _int(json['end']) ?? 0,
        size: _int(json['size']) ?? 0,
        more: json['more'] == true,
      );
}

/// A folder on the computer, as `fs.list` tells it.
class FolderListing {
  FolderListing({
    required this.path,
    required this.parent,
    required this.separator,
    required this.home,
    required this.entries,
    required this.more,
  });

  final String path;

  /// The folder it is in (none at the root of a drive).
  final String? parent;

  /// The computer's (`\` on Windows).
  final String separator;
  final String home;

  /// The folders first, then by name.
  final List<FolderEntry> entries;

  /// Whether there were more entries than listed.
  final bool more;

  Iterable<FolderEntry> get folders => entries.where((e) => e.dir);

  /// The path of an entry in it.
  String pathOf(String name) => path.endsWith(separator) ? '$path$name' : '$path$separator$name';

  factory FolderListing.fromJson(Map<String, dynamic> json) => FolderListing(
        path: json['path'] as String? ?? '',
        parent: json['parent'] as String?,
        separator: json['separator'] as String? ?? '/',
        home: json['home'] as String? ?? '',
        entries: [
          for (final e in json['entries'] as List? ?? const [])
            FolderEntry.fromJson(Map<String, dynamic>.from(e as Map)),
        ],
        more: json['more'] == true,
      );
}

class FolderEntry {
  FolderEntry({required this.name, required this.dir, this.size, this.modified});

  final String name;
  final bool dir;
  final int? size;
  final DateTime? modified;

  factory FolderEntry.fromJson(Map<String, dynamic> json) => FolderEntry(
        name: json['name'] as String? ?? '',
        dir: json['dir'] == true,
        size: (json['size'] as num?)?.toInt(),
        modified: json['modified'] is num
            ? DateTime.fromMillisecondsSinceEpoch((json['modified'] as num).toInt() * 1000)
            : null,
      );
}
