// A Claude session as a chat: its whole conversation, read from the session's transcript on
// the computer - prompts, answers, thinking, each tool call with its input, result and diff, sub
// agents' own conversations, and (with "Show everything") what Claude Code itself hides - and a
// message box that types into the session's pane (`session.send`), as typing into Claude Code
// would. The files a message mentions are buttons at its end, which open them in the viewer.
//
// What Claude Code writes comes as it writes it (`session.follow`: the bridge watches the
// transcript); with a bridge from before that, the transcript is read again every few seconds.

import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../app_settings.dart';
import '../chat/markdown.dart';
import '../chat/voice_input.dart';
import '../chrome.dart';
import '../terminal/terminal_look.dart';
import '../widgets.dart';
import 'file_viewer_screen.dart';
import 'sessions_screen.dart';
import 'terminal_screen.dart';

class ChatScreen extends StatefulWidget {
  const ChatScreen({
    super.key,
    required this.client,
    required this.sessionId,
    this.agent,
    this.title,
    this.onMenu,
    this.menuDot = false,
  });

  final RemoteClient client;
  final String sessionId;

  /// A sub agent of the session: its conversation, read only.
  final String? agent;
  final String? title;

  /// In the home screen's Chat tab: opens the sidebar, from the button at the top left (instead
  /// of going back), which has a dot when [menuDot] (another session waits for an answer).
  final VoidCallback? onMenu;
  final bool menuDot;

  @override
  State<ChatScreen> createState() => _ChatScreenState();
}

/// A message sent from here, until the transcript has it.
class _Pending {
  _Pending(this.text);
  final String text;
  bool failed = false;
  String? error;

  /// When the pane took it.
  DateTime? sent;
}

/// How long a sent message waits for the transcript to have it (as typed: Claude Code may keep
/// some differently, eg. a long paste) before it is taken as there.
const _pendingFor = Duration(seconds: 20);

/// What the messages of a screen share: opening files, images, whole texts, sub agents.
class _Actions {
  _Actions({
    required this.openFile,
    required this.openImage,
    required this.loadWhole,
    required this.openAgent,
    required this.loading,
  });

  final void Function(RemoteFile file) openFile;
  final void Function(ChatMessage message, int index) openImage;
  final void Function(ChatMessage message) loadWhole;
  final void Function(String agent, String title) openAgent;

  /// The ids of the messages whose whole text or image is being read.
  final Set<String> loading;
}

class _ChatScreenState extends State<ChatScreen> with WidgetsBindingObserver {
  final _messages = <ChatMessage>[];
  final _ids = <String>{};
  final _pending = <_Pending>[];
  final _input = TextEditingController();
  final _inputFocus = FocusNode();
  final _scroll = ScrollController();
  final _settings = AppSettings.instance;
  final _loadingWhole = <String>{};
  late final _voice = VoiceInput(_input, onProblem: _onVoiceProblem)..addListener(() => setState(() {}));

  /// Scrolled away from the end: the button back to it shows.
  bool _awayFromEnd = false;

  /// How much of the bottom the status line and the chat bar cover, floating over the conversation.
  double _barHeight = 0;
  late final _actions = _Actions(
    openFile: (file) => openRemoteFile(context, client, file),
    openImage: _openImage,
    loadWhole: _loadWhole,
    openAgent: (agent, title) => Navigator.push(
      context,
      MaterialPageRoute(
        builder: (_) => ChatScreen(client: client, sessionId: widget.sessionId, agent: agent, title: title),
      ),
    ),
    loading: _loadingWhole,
  );

  /// The bytes of the transcript read: `_start` to `_end`.
  int _start = 0;
  int _end = 0;
  bool _loaded = false;
  String? _problem;
  bool _loadingEarlier = false;
  late bool _everything = _settings.chatEverything;

  // following what is written (or, without `session.follow`, reading it again now and then)
  TranscriptFollow? _follow;
  StreamSubscription? _followEvents;
  bool _canFollow = true;
  bool _refreshing = false;
  bool _refreshAgain = false;
  DateTime _lastRefresh = DateTime.now();
  DateTime? _lastUpdated;
  String? _lastState;
  Timer? _ticker;
  bool _foreground = true;

  RemoteClient get client => widget.client;
  ClaudeSession? get session => client.state?.session(widget.sessionId);
  bool get _isAgent => widget.agent != null;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    client.addListener(_onClient);
    _scroll.addListener(_onScroll);
    _input.addListener(() => setState(() {}));
    _ticker = Timer.periodic(const Duration(seconds: 1), (_) => _tick());
    _load();
  }

  @override
  void dispose() {
    _ticker?.cancel();
    _stopFollowing();
    client.removeListener(_onClient);
    WidgetsBinding.instance.removeObserver(this);
    _voice.dispose();
    _input.dispose();
    _inputFocus.dispose();
    _scroll.dispose();
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    _foreground = state == AppLifecycleState.resumed;
    // (the keyboard is closed on the way out: Android hides it in the background without always
    // telling Flutter, which then keeps its room at the bottom when back)
    if (state == AppLifecycleState.hidden || state == AppLifecycleState.paused) _inputFocus.unfocus();
    if (_foreground && _follow == null) _refresh();
  }

  // reading the transcript

  void _add(Iterable<ChatMessage> messages, {bool atStart = false}) {
    final fresh = [for (final m in messages) if (_ids.add(m.id)) m];
    if (atStart) {
      _messages.insertAll(0, fresh);
    } else {
      _messages.addAll(fresh);
      _settlePending(fresh);
    }
  }

  /// The end of the conversation (and before it, until there is a screenful), then follows it.
  Future<void> _load() async {
    _stopFollowing();
    try {
      final piece = await client.transcript(widget.sessionId, agent: widget.agent, everything: _everything);
      if (!mounted) return;
      setState(() {
        _messages.clear();
        _ids.clear();
        _add(piece.messages);
        _start = piece.start;
        _end = piece.end;
        _loaded = true;
        _problem = null;
      });
      _lastRefresh = DateTime.now();
      if (piece.more) await _refresh();
      _startFollowing();
      // (long tool results take room in the transcript: a few pieces back for enough messages)
      for (var i = 0; i < 3 && _messages.length < 30 && _start > 0; i++) {
        await _loadEarlier();
      }
    } catch (e) {
      if (!mounted) return;
      setState(() => _problem = '$e');
    }
  }

  Future<void> _loadEarlier() async {
    if (_loadingEarlier || _start <= 0) return;
    setState(() => _loadingEarlier = true);
    try {
      final piece = await client.transcript(widget.sessionId, agent: widget.agent, before: _start, everything: _everything);
      if (!mounted) return;
      setState(() {
        _add(piece.messages, atStart: true);
        _start = piece.start;
      });
    } catch (_) {
      // (tried again when scrolled up again)
    } finally {
      if (mounted) setState(() => _loadingEarlier = false);
    }
  }

  Future<void> _startFollowing() async {
    if (!_canFollow || _follow != null || !mounted) return;
    try {
      final follow = await client.follow(widget.sessionId, agent: widget.agent, after: _end, everything: _everything);
      if (!mounted) {
        client.unfollow(follow);
        return;
      }
      _follow = follow;
      _followEvents = follow.events.listen(_onFollow);
    } on RequestError catch (e) {
      // (a bridge from before following: the transcript is read again now and then instead)
      if (e.message.contains('unknown method')) _canFollow = false;
    } catch (_) {}
  }

  void _stopFollowing() {
    _followEvents?.cancel();
    _followEvents = null;
    final follow = _follow;
    _follow = null;
    if (follow != null) client.unfollow(follow);
  }

  void _onFollow(Map<String, dynamic> event) {
    switch (event['kind']) {
      case 'transcript':
        final piece = TranscriptPiece.fromJson(event);
        setState(() {
          _add(piece.messages);
          if (piece.end > _end) _end = piece.end;
        });
      case 'reset':
        _follow = null;
        _loaded = false;
        _load();
      case 'closed':
        // (eg. too many followed: read again now and then, and followed again when it can be)
        _followEvents?.cancel();
        _followEvents = null;
        _follow = null;
    }
  }

  /// Reads what was written since the last time (without following, or to catch up).
  Future<void> _refresh() async {
    if (!_loaded) {
      if (_problem != null && client.status == LinkStatus.connected) _load();
      return;
    }
    if (_refreshing) {
      _refreshAgain = true;
      return;
    }
    _refreshing = true;
    try {
      do {
        _refreshAgain = false;
        _lastRefresh = DateTime.now();
        final piece =
            await client.transcript(widget.sessionId, agent: widget.agent, after: _end, everything: _everything);
        if (!mounted) return;
        if (piece.size < _end) {
          // (the transcript is not what it was: read afresh)
          _loaded = false;
          await _load();
          return;
        }
        if (piece.messages.isNotEmpty || piece.end != _end || _pending.isNotEmpty) {
          setState(() {
            _add(piece.messages);
            if (piece.end > _end) _end = piece.end;
            _settlePending(const []);
          });
        }
        if (piece.more) _refreshAgain = true;
      } while (_refreshAgain && mounted);
    } catch (_) {
      // (the link is down, or the bridge busy: tried again soon)
    } finally {
      _refreshing = false;
    }
  }

  /// The messages sent from here that the transcript now has are not pending any more.
  void _settlePending(List<ChatMessage> arrived) {
    for (final message in arrived) {
      if (message.role != ChatRole.user) continue;
      final index = _pending.indexWhere((p) => !p.failed && p.text.trim() == message.text.trim());
      if (index >= 0) _pending.removeAt(index);
    }
    final now = DateTime.now();
    _pending.removeWhere((p) => p.sent != null && now.difference(p.sent!) > _pendingFor);
  }

  void _onClient() {
    final session = this.session;
    if (session != null && (session.updated != _lastUpdated || session.state != _lastState)) {
      _lastUpdated = session.updated;
      _lastState = session.state;
      if (_follow == null) _refresh();
    }
    setState(() {});
  }

  /// How often the transcript is read when it is not followed.
  Duration get _interval {
    final busy = session?.state == 'working' || session?.state == 'needs_input' || _pending.isNotEmpty;
    final seconds = busy ? 3 : 15;
    return Duration(seconds: client.path == LinkPath.relay ? seconds * 2 : seconds);
  }

  void _tick() {
    if (!_foreground || client.status != LinkStatus.connected || !_loaded) return;
    if (_follow != null) {
      if (_pending.isNotEmpty) setState(() => _settlePending(const []));
      return;
    }
    if (DateTime.now().difference(_lastRefresh) >= _interval) {
      _refresh();
      // (following ended, or never started: tried again now and then)
      _startFollowing();
    }
  }

  void _onScroll() {
    // (the list is upside down: its end is the conversation's beginning)
    if (_scroll.position.pixels > _scroll.position.maxScrollExtent - 400) _loadEarlier();
    final away = _scroll.position.pixels > 300;
    if (away != _awayFromEnd) setState(() => _awayFromEnd = away);
  }

  void _onVoiceProblem(String problem) {
    if (!mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(content: Text(problem)));
  }

  void _setEverything(bool everything) {
    _settings.update((s) => s.chatEverything = everything);
    setState(() {
      _everything = everything;
      _loaded = false;
    });
    _load();
  }

  // whole texts and images, read when asked for

  Future<ChatMessage?> _whole(ChatMessage message) async {
    setState(() => _loadingWhole.add(message.id));
    try {
      final messages = await client.transcriptEntry(widget.sessionId, message.offset, agent: widget.agent);
      return messages.where((m) => m.id == message.id).firstOrNull;
    } catch (e) {
      if (mounted) ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text('Could not read it: $e')));
      return null;
    } finally {
      if (mounted) setState(() => _loadingWhole.remove(message.id));
    }
  }

  Future<void> _loadWhole(ChatMessage message) async {
    final whole = await _whole(message);
    if (whole == null || !mounted) return;
    final index = _messages.indexWhere((m) => m.id == message.id);
    if (index < 0) return;
    // (the files found the first time stay)
    setState(() => _messages[index] = whole.files.isEmpty && message.files.isNotEmpty ? _withFiles(whole, message.files) : whole);
  }

  static ChatMessage _withFiles(ChatMessage m, List<RemoteFile> files) => ChatMessage(
        id: m.id,
        role: m.role,
        text: m.text,
        kind: m.kind,
        offset: m.offset,
        time: m.time,
        tool: m.tool,
        toolId: m.toolId,
        detail: m.detail,
        diff: m.diff,
        error: m.error,
        agent: m.agent,
        images: m.images,
        files: files,
      );

  Future<void> _openImage(ChatMessage message, int index) async {
    var image = index < message.images.length ? message.images[index] : null;
    if (image?.data == null) {
      final whole = await _whole(message);
      image = whole != null && index < whole.images.length ? whole.images[index] : null;
    }
    final data = image?.data;
    if (data == null || !mounted) return;
    final Uint8List bytes;
    try {
      bytes = base64.decode(data);
    } catch (_) {
      return;
    }
    Navigator.push(
      context,
      MaterialPageRoute(builder: (_) => ImageBytesScreen(bytes: bytes, title: 'Image ${index + 1}')),
    );
  }

  // sending

  Future<void> _send([String? text]) async {
    final message = (text ?? _input.text).trim();
    if (message.isEmpty) return;
    final pending = _Pending(message);
    setState(() {
      _pending.add(pending);
      if (text == null) _input.clear();
    });
    _scrollToEnd();
    try {
      await client.sendToSession(widget.sessionId, message);
      pending.sent = DateTime.now();
      // (Claude Code writes it down in a moment; following, it comes by itself)
      if (_follow == null) Future.delayed(const Duration(milliseconds: 800), _refresh);
    } catch (e) {
      if (!mounted) return;
      setState(() {
        pending.failed = true;
        pending.error = '$e';
      });
    }
  }

  void _retry(_Pending pending) {
    setState(() => _pending.remove(pending));
    _send(pending.text);
  }

  /// Presses a key where the session runs (Esc stops Claude, as in the terminal).
  Future<void> _key(String key) async {
    final session = this.session;
    if (session == null || !session.canReceiveMessages) return;
    HapticFeedback.lightImpact();
    await runRequest(context, () => client.sessionKey(session.id, key));
  }

  Future<void> _answer(String text) async {
    HapticFeedback.lightImpact();
    await runRequest(context, () => client.sendToSession(widget.sessionId, text));
  }

  /// The question Claude asks (AskUserQuestion) that is not answered yet.
  ChatMessage? get _question {
    final session = this.session;
    if (session == null || session.state != 'needs_input' || session.activity != 'question') return null;
    final answered = {for (final m in _messages) if (m.role == ChatRole.result && m.toolId != null) m.toolId!};
    for (final m in _messages.reversed) {
      if (m.role == ChatRole.tool && m.tool == 'AskUserQuestion') {
        return answered.contains(m.toolId) ? null : m;
      }
    }
    return null;
  }

  void _scrollToEnd() {
    if (_scroll.hasClients) {
      _scroll.animateTo(0, duration: const Duration(milliseconds: 250), curve: Curves.easeOut);
    }
  }

  void _openPane(ClaudeSession session) {
    Navigator.push(
      context,
      MaterialPageRoute(
        builder: (_) => TerminalScreen(
          client: client,
          session: session.zellijSession!,
          paneId: 'terminal_${session.pane}',
          title: session.name,
        ),
      ),
    );
  }

  // the screen

  /// "wise-cactus · pane 3", or where it runs when not in a Zellij pane.
  static String _whereItRuns(ClaudeSession session) {
    final zellij = session.zellijSession;
    if (zellij == null || zellij.isEmpty) return session.console ? 'In a terminal, not in Zellij' : 'Not in Zellij';
    return session.pane == null ? zellij : '$zellij · pane ${session.pane}';
  }

  void _about(ClaudeSession session) => Navigator.push(
        context,
        MaterialPageRoute(builder: (_) => SessionScreen(client: client, sessionId: session.id)),
      );

  /// The conversation fills the screen, under the buttons floating at its top; what Claude is
  /// doing and the chat bar float at its bottom.
  @override
  Widget build(BuildContext context) {
    final session = this.session;
    final embedded = widget.onMenu != null;
    final leading = embedded
        ? RoundButton(tooltip: 'Menu', icon: Icons.menu, dot: widget.menuDot, onPressed: widget.onMenu)
        : RoundButton(tooltip: 'Back', icon: Icons.arrow_back, onPressed: () => Navigator.maybePop(context));
    if (session == null) {
      return Scaffold(
        body: SafeArea(
          child: Column(children: [
            FloatingHeader(leading: leading),
            const Expanded(child: EmptyState(icon: Icons.help_outline, text: 'This session is gone.')),
          ]),
        ),
      );
    }
    return Scaffold(
      // (in the home screen, whose own scaffold already makes room for the keyboard)
      resizeToAvoidBottomInset: !embedded,
      body: SafeArea(
        bottom: false,
        // (the bars float over the conversation, with nothing behind them but it)
        child: Stack(children: [
          Positioned.fill(child: FadeEdges(top: FloatingHeader.height, bottom: _barHeight, child: _conversation(session))),
          Positioned(top: 0, left: 0, right: 0, child: _header(session, leading)),
          if (_awayFromEnd)
            Positioned(
              bottom: _barHeight + 8,
              left: 0,
              right: 0,
              child: Center(
                child: RoundButton(tooltip: 'To the end', icon: Icons.arrow_downward, onPressed: _scrollToEnd),
              ),
            ),
          if (!_isAgent)
            Positioned(
              left: 0,
              right: 0,
              bottom: 0,
              child: MeasureHeight(
                onHeight: (height) {
                  if (height != _barHeight) setState(() => _barHeight = height);
                },
                child: _composer(session),
              ),
            ),
        ]),
      ),
    );
  }

  Widget _header(ClaudeSession session, Widget leading) {
    final look = stateLook(session.state, Theme.of(context).colorScheme);
    return FloatingHeader(
      leading: leading,
      title: Row(mainAxisSize: MainAxisSize.min, children: [
        Icon(_isAgent ? Icons.account_tree_outlined : look.icon, size: 16, color: _isAgent ? null : look.color),
        const SizedBox(width: 6),
        Flexible(
          child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(_isAgent ? (widget.title ?? 'Sub agent of ${session.name}') : session.name,
                overflow: TextOverflow.ellipsis, style: const TextStyle(height: 1.15)),
            // where it runs: the Zellij session and pane, as the terminal's title bar says it
            Text(_whereItRuns(session),
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                    height: 1.1,
                    fontSize: 11,
                    fontWeight: FontWeight.normal,
                    color: Theme.of(context).colorScheme.onSurfaceVariant)),
          ]),
        ),
      ]),
      onTitle: () => _about(session),
      actions: [
        if (session.inPane && !_isAgent)
          IconButton(tooltip: 'Open the pane', icon: const Icon(Icons.terminal), onPressed: () => _openPane(session)),
        PopupMenuButton<String>(
          onSelected: (choice) {
            switch (choice) {
              case 'everything':
                _setEverything(!_everything);
              case 'about':
                _about(session);
            }
          },
          itemBuilder: (context) => [
            CheckedPopupMenuItem(value: 'everything', checked: _everything, child: const Text('Show everything')),
            const PopupMenuItem(value: 'about', child: Text('About this session')),
          ],
        ),
      ],
    );
  }

  /// What Claude waits for an answer to, at the end of the conversation: its question's options,
  /// or the usual answers to a permission prompt.
  Widget? _waitingFor(ClaudeSession session) {
    if (_isAgent || !session.canReceiveMessages || session.state != 'needs_input') return null;
    final question = _question;
    if (question != null) {
      return _QuestionCard(
        key: ValueKey(question.id),
        message: question,
        client: client,
        sessionId: widget.sessionId,
        onKey: _key,
        // (typed into the field of the question's "Type something" row)
        onType: _inputFocus.requestFocus,
      );
    }
    if (session.activity == 'question') return null;
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.only(top: 14, bottom: 4),
      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        if (session.activity != null)
          Padding(
            padding: const EdgeInsets.only(bottom: 10),
            child: Text(session.activity!, style: theme.textTheme.bodyMedium),
          ),
        for (final (label, icon, answer) in [
          ('Yes', Icons.check, () => _answer('1')),
          ('Yes, and don\'t ask again', Icons.done_all, () => _answer('2')),
          ('No (Esc)', Icons.close, () => _key('Esc')),
        ])
          Padding(
            padding: const EdgeInsets.only(bottom: 8),
            child: DashedBox(
              onTap: answer,
              child: Row(children: [
                Icon(icon, size: 18, color: theme.colorScheme.onSurfaceVariant),
                const SizedBox(width: 10),
                Expanded(child: Text(label, style: theme.textTheme.bodyMedium)),
              ]),
            ),
          ),
      ]),
    );
  }

  Widget _conversation(ClaudeSession session) {
    // (at the end of the conversation: what Claude waits for, or what it is doing)
    final last = [?_waitingFor(session), ?_status(session)];
    final list = _messageList(last);
    if (list != null) return list;
    // (even before its conversation is read)
    return Column(children: [
      Expanded(child: _noMessages()),
      for (final item in last) Padding(padding: const EdgeInsets.symmetric(horizontal: 12), child: item),
      SizedBox(height: _barHeight),
    ]);
  }

  /// Instead of the messages: reading them, why they could not be read, or that there are none.
  Widget _noMessages() {
    if (!_loaded) {
      if (_problem != null) {
        return Center(
          child: Padding(
            padding: const EdgeInsets.all(24),
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              Text('Could not read the conversation: $_problem', textAlign: TextAlign.center),
              const SizedBox(height: 12),
              FilledButton.tonal(onPressed: _load, child: const Text('Try again')),
            ]),
          ),
        );
      }
      return const Center(child: CircularProgressIndicator());
    }
    return const EmptyState(icon: Icons.forum_outlined, text: 'Nothing said yet.');
  }

  /// The messages, newest at the bottom, and after them [last]; null while there are none.
  Widget? _messageList(List<Widget> last) {
    if (!_loaded || (_messages.isEmpty && _pending.isEmpty)) return null;
    // tool results go with their call (when it is here), and the rest in order
    final results = <String, ChatMessage>{};
    final calls = <String>{};
    for (final m in _messages) {
      if (m.role == ChatRole.result && m.toolId != null) results[m.toolId!] = m;
      if (m.role == ChatRole.tool && m.toolId != null) calls.add(m.toolId!);
    }
    final shown = [
      for (final m in _messages)
        if (m.role != ChatRole.result || m.toolId == null || !calls.contains(m.toolId)) m,
    ];
    // newest first, as the list is upside down (so that it starts, and stays, at the end)
    final items = <Widget>[
      ...last.reversed,
      for (final pending in _pending.reversed) _PendingBubble(pending: pending, onRetry: () => _retry(pending)),
      for (var i = shown.length - 1; i >= 0; i--)
        _MessageView(
          key: ValueKey(shown[i].id),
          message: shown[i],
          result: shown[i].role == ChatRole.tool && shown[i].toolId != null ? results[shown[i].toolId!] : null,
          // (a gap before a new speaker, not between a turn's steps)
          gap: i > 0 && _speaker(shown[i - 1]) != _speaker(shown[i]),
          actions: _actions,
        ),
      if (_start > 0)
        const Padding(
          padding: EdgeInsets.all(16),
          child: Center(child: SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2))),
        ),
    ];
    return SelectionArea(
      contextMenuBuilder: lazyListSelectionMenu,
      child: ListView.builder(
        controller: _scroll,
        reverse: true,
        // (the first messages clear the buttons at the top)
        padding: EdgeInsets.fromLTRB(12, FloatingHeader.height + FadeEdges.fade, 12, _barHeight + 8),
        itemCount: items.length,
        itemBuilder: (context, index) => items[index],
      ),
    );
  }

  static ChatRole _speaker(ChatMessage message) => message.role == ChatRole.user ? ChatRole.user : ChatRole.assistant;

  /// What Claude is doing, with Stop, in a line at the end of the conversation while it works.
  /// (When it waits, what it waits for is there instead.)
  Widget? _status(ClaudeSession session) {
    if (_isAgent || session.state != 'working') return null;
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.fromLTRB(6, 10, 0, 0),
      child: Row(children: [
        const Padding(
          padding: EdgeInsets.only(right: 8),
          child: SizedBox(width: 12, height: 12, child: CircularProgressIndicator(strokeWidth: 1.5)),
        ),
        Expanded(
          child: Text(
            session.activity ?? 'Working',
            style: theme.textTheme.bodySmall?.copyWith(color: theme.colorScheme.onSurfaceVariant),
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
          ),
        ),
        if (session.canReceiveMessages)
          TextButton.icon(
            style: TextButton.styleFrom(visualDensity: VisualDensity.compact),
            icon: const Icon(Icons.stop_rounded, size: 18),
            label: const Text('Stop'),
            onPressed: () => _key('Esc'),
          )
        else
          const SizedBox(height: 40),
      ]),
    );
  }

  /// The chat bar, floating at the bottom: more (keys, the pane), a field that grows with what is
  /// typed, and the microphone (send, once something is typed).
  Widget _composer(ClaudeSession session) {
    final colors = Theme.of(context).colorScheme;
    final enabled = session.canReceiveMessages;
    final typed = _input.text.trim().isNotEmpty;
    final listening = _voice.listening;
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 4, 12, 10),
      child: Material(
        color: colors.surfaceContainerHigh,
        elevation: 3,
        shadowColor: Colors.black54,
        borderRadius: BorderRadius.circular(28),
        child: Padding(
          padding: const EdgeInsets.all(4),
          child: Row(crossAxisAlignment: CrossAxisAlignment.end, children: [
            IconButton(
              tooltip: 'More',
              icon: const Icon(Icons.add),
              onPressed: enabled ? () => _more(session) : null,
            ),
            Expanded(
              child: TextField(
                controller: _input,
                focusNode: _inputFocus,
                enabled: enabled,
                minLines: 1,
                maxLines: 6,
                keyboardType: TextInputType.multiline,
                textInputAction: TextInputAction.newline,
                textCapitalization: TextCapitalization.sentences,
                decoration: InputDecoration(
                  hintText: !enabled
                      ? 'Not running in Zellij'
                      : listening
                          ? 'Listening…'
                          : 'Message',
                  border: InputBorder.none,
                  contentPadding: const EdgeInsets.symmetric(horizontal: 4, vertical: 12),
                ),
              ),
            ),
            if (listening)
              IconButton.filled(
                tooltip: 'Stop listening',
                style: IconButton.styleFrom(backgroundColor: colors.error, foregroundColor: colors.onError),
                icon: const Icon(Icons.mic),
                onPressed: _voice.stop,
              )
            else if (typed)
              IconButton.filled(
                tooltip: 'Send',
                icon: const Icon(Icons.arrow_upward_rounded),
                onPressed: enabled ? _send : null,
              )
            else
              IconButton(
                tooltip: 'Speak',
                icon: const Icon(Icons.mic_none),
                onPressed: enabled ? _voice.start : null,
              ),
          ]),
        ),
      ),
    );
  }

  /// The chat bar's "+": the keys a prompt needs, and the pane.
  void _more(ClaudeSession session) {
    showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      builder: (sheet) {
        void then(VoidCallback action) {
          Navigator.pop(sheet);
          action();
        }

        return SafeArea(
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            ListTile(
              leading: const Icon(Icons.stop_circle_outlined),
              title: const Text('Esc'),
              subtitle: const Text('Stops Claude, or dismisses what it asks'),
              onTap: () => then(() => _key('Esc')),
            ),
            ListTile(
              leading: const Icon(Icons.keyboard_return),
              title: const Text('Enter'),
              onTap: () => then(() => _key('Enter')),
            ),
            ListTile(
              leading: const Icon(Icons.keyboard_tab),
              title: const Text('Tab'),
              onTap: () => then(() => _key('Tab')),
            ),
            if (session.inPane)
              ListTile(
                leading: const Icon(Icons.terminal),
                title: const Text('Open the pane'),
                onTap: () => then(() => _openPane(session)),
              ),
            ListTile(
              leading: const Icon(Icons.edit_square),
              title: const Text('New session'),
              onTap: () => then(() => openNewAgentSession(context, client)),
            ),
          ]),
        );
      },
    );
  }
}

/// A message of the conversation: the user's on the right, Claude's on the left, thinking and
/// tool calls as a line each (a tap shows the rest), notes in the middle; the files it mentions
/// as buttons at its end.
class _MessageView extends StatefulWidget {
  const _MessageView({super.key, required this.message, required this.gap, required this.actions, this.result});

  final ChatMessage message;

  /// A tool call's result, when it is here.
  final ChatMessage? result;
  final bool gap;
  final _Actions actions;

  @override
  State<_MessageView> createState() => _MessageViewState();
}

class _MessageViewState extends State<_MessageView> {
  bool _expanded = false;

  ChatMessage get message => widget.message;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    final width = MediaQuery.sizeOf(context).width;
    final Widget body = switch (message.role) {
      ChatRole.user => _user(theme, width),
      ChatRole.assistant => Container(
          width: double.infinity,
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
          decoration: BoxDecoration(
            color: colors.surfaceContainerLow,
            borderRadius: const BorderRadius.only(
              topLeft: Radius.circular(6),
              topRight: Radius.circular(20),
              bottomLeft: Radius.circular(20),
              bottomRight: Radius.circular(20),
            ),
          ),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            MarkdownText(message.text),
            _wholeButton(message),
          ]),
        ),
      ChatRole.thinking => _thinking(theme),
      ChatRole.tool || ChatRole.result => _tool(theme),
      ChatRole.note => _note(theme),
    };
    final files = [...message.files, ...?widget.result?.files];
    return Padding(
      padding: EdgeInsets.only(top: widget.gap ? 14 : 4),
      child: Column(
        crossAxisAlignment: message.role == ChatRole.user ? CrossAxisAlignment.end : CrossAxisAlignment.start,
        children: [
          body,
          if (files.isNotEmpty)
            Padding(
              padding: EdgeInsets.only(top: 6, left: message.role == ChatRole.tool ? 26 : 0),
              child: Wrap(
                spacing: 6,
                runSpacing: 6,
                alignment: message.role == ChatRole.user ? WrapAlignment.end : WrapAlignment.start,
                children: [
                  for (final file in files) _FileButton(file: file, onTap: () => widget.actions.openFile(file)),
                ],
              ),
            ),
        ],
      ),
    );
  }

  Widget _user(ThemeData theme, double width) {
    final colors = theme.colorScheme;
    final label = switch (message.kind) {
      'queued' => 'Typed while Claude worked',
      _ => null,
    };
    return Align(
      alignment: Alignment.centerRight,
      child: ConstrainedBox(
        constraints: BoxConstraints(maxWidth: width * 0.82),
        child: Column(crossAxisAlignment: CrossAxisAlignment.end, children: [
          if (message.text.isNotEmpty)
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
              decoration: BoxDecoration(
                color: colors.primaryContainer,
                borderRadius: const BorderRadius.only(
                  topLeft: Radius.circular(20),
                  topRight: Radius.circular(20),
                  bottomLeft: Radius.circular(20),
                  bottomRight: Radius.circular(6),
                ),
              ),
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(
                  message.text,
                  style: theme.textTheme.bodyMedium?.copyWith(
                    color: colors.onPrimaryContainer,
                    fontFamily: message.kind == 'command' ? 'monospace' : null,
                    fontFamilyFallback: TerminalFonts.fallback,
                  ),
                ),
                _wholeButton(message),
              ]),
            ),
          if (message.images.isNotEmpty) ...[
            const SizedBox(height: 4),
            _images(message),
          ],
          if (label != null)
            Padding(
              padding: const EdgeInsets.only(top: 2),
              child: Text(label, style: theme.textTheme.labelSmall?.copyWith(color: colors.outline)),
            ),
        ]),
      ),
    );
  }

  Widget _thinking(ThemeData theme) {
    final colors = theme.colorScheme;
    final empty = message.text.isEmpty;
    final style = theme.textTheme.bodySmall?.copyWith(color: colors.outline, fontStyle: FontStyle.italic);
    return InkWell(
      borderRadius: BorderRadius.circular(8),
      onTap: empty ? null : () => setState(() => _expanded = !_expanded),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 3),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(children: [
            Padding(
              padding: const EdgeInsets.only(right: 8),
              child: Icon(Icons.psychology_outlined, size: 15, color: colors.outline),
            ),
            Expanded(
              child: Text(
                empty
                    ? 'Thought (kept only encrypted)'
                    : _expanded
                        ? 'Thinking'
                        : message.text.split('\n').first,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: style,
              ),
            ),
            if (!empty) Icon(_expanded ? Icons.expand_less : Icons.expand_more, size: 16, color: colors.outline),
          ]),
          if (_expanded)
            Padding(
              padding: const EdgeInsets.only(left: 23, top: 4),
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                MarkdownText(message.text, style: style),
                _wholeButton(message),
              ]),
            ),
        ]),
      ),
    );
  }

  /// A tool call: a line (its status, what it did), and once tapped its input, its diff, its
  /// result and images, and its sub agent. (Or a result whose call is not here.)
  Widget _tool(ThemeData theme) {
    final colors = theme.colorScheme;
    final call = message.role == ChatRole.tool ? message : null;
    final result = call == null ? message : widget.result;
    final mono = theme.textTheme.bodySmall?.copyWith(fontFamily: 'monospace', fontFamilyFallback: TerminalFonts.fallback, color: colors.onSurfaceVariant);
    final status = result == null
        ? Icon(Icons.more_horiz, size: 15, color: colors.outline)
        : result.error
            ? Icon(Icons.error_outline, size: 15, color: colors.error)
            : Icon(_toolIcon(call?.tool), size: 15, color: colors.outline);
    final agent = result?.agent;
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: () => setState(() => _expanded = !_expanded),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 3),
          child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Padding(padding: const EdgeInsets.only(top: 1, right: 8), child: status),
            Expanded(
              child: Text(
                call?.text ?? 'Result',
                maxLines: _expanded ? null : 1,
                overflow: _expanded ? TextOverflow.visible : TextOverflow.ellipsis,
                style: mono,
              ),
            ),
            if (result != null && result.images.isNotEmpty && !_expanded)
              Padding(
                padding: const EdgeInsets.only(left: 4),
                child: Icon(Icons.image_outlined, size: 15, color: colors.outline),
              ),
          ]),
        ),
      ),
      if (agent != null && !_expanded)
        Padding(
          padding: const EdgeInsets.only(left: 26),
          child: TextButton.icon(
            style: TextButton.styleFrom(visualDensity: VisualDensity.compact),
            onPressed: () => widget.actions.openAgent(agent, call?.text ?? 'Sub agent'),
            icon: const Icon(Icons.account_tree_outlined, size: 16),
            label: const Text('Sub agent conversation'),
          ),
        ),
      if (_expanded)
        Padding(
          padding: const EdgeInsets.only(left: 26, top: 4, bottom: 4),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            if (call?.detail case final detail? when detail.trim() != '{}') ...[
              _label(theme, 'Input'),
              _CodeBox(text: detail),
            ],
            if (result?.diff case final diff?) ...[
              _label(theme, 'Changes'),
              _DiffBox(diff: diff),
            ],
            if (result != null && (result.text.isNotEmpty || result.cut != null)) ...[
              _label(theme, result.error ? 'Error' : 'Result'),
              _CodeBox(text: result.text, error: result.error),
              _wholeButton(result),
            ],
            if (result != null && result.images.isNotEmpty) ...[
              const SizedBox(height: 6),
              _images(result),
            ],
            if (result == null)
              Padding(
                padding: const EdgeInsets.only(top: 4),
                child: Text('No result yet', style: theme.textTheme.bodySmall?.copyWith(color: colors.outline)),
              ),
            if (agent != null)
              TextButton.icon(
                onPressed: () => widget.actions.openAgent(agent, call?.text ?? 'Sub agent'),
                icon: const Icon(Icons.account_tree_outlined, size: 16),
                label: const Text('Sub agent conversation'),
              ),
          ]),
        ),
    ]);
  }

  Widget _note(ThemeData theme) {
    final colors = theme.colorScheme;
    final detail = message.detail;
    // what Claude Code shows aside, what it hides dimmer (and folded)
    final hidden = const {'reminder', 'meta', 'attachment'}.contains(message.kind);
    final icon = switch (message.kind) {
      'interrupted' => Icons.block,
      'compacted' => Icons.compress,
      'hook' => Icons.webhook,
      'edited' => Icons.edit_note,
      'task' => Icons.notifications_none,
      'output' => Icons.subdirectory_arrow_right,
      'reminder' => Icons.alarm,
      _ => Icons.info_outline,
    };
    final style = theme.textTheme.bodySmall?.copyWith(
      color: hidden ? colors.outline.withValues(alpha: 0.7) : colors.outline,
      fontStyle: message.kind == 'output' ? null : FontStyle.italic,
      fontFamily: message.kind == 'output' ? 'monospace' : null,
      fontFamilyFallback: TerminalFonts.fallback,
    );
    final expandable = detail != null || message.text.length > 160 || message.text.contains('\n');
    return InkWell(
      borderRadius: BorderRadius.circular(8),
      onTap: expandable ? () => setState(() => _expanded = !_expanded) : null,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 3),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Padding(
              padding: const EdgeInsets.only(top: 1, right: 8),
              child: Icon(icon, size: 15, color: style?.color),
            ),
            Expanded(
              child: Text(
                message.text,
                maxLines: _expanded ? null : (message.kind == 'output' ? 4 : 1),
                overflow: _expanded ? TextOverflow.visible : TextOverflow.ellipsis,
                style: style,
              ),
            ),
            if (expandable) Icon(_expanded ? Icons.expand_less : Icons.expand_more, size: 16, color: style?.color),
          ]),
          if (_expanded && detail != null)
            Padding(
              padding: const EdgeInsets.only(left: 23, top: 4),
              child: _CodeBox(text: detail),
            ),
          if (_expanded)
            Padding(padding: const EdgeInsets.only(left: 23), child: _wholeButton(message)),
        ]),
      ),
    );
  }

  Widget _label(ThemeData theme, String text) => Padding(
        padding: const EdgeInsets.only(top: 6, bottom: 2),
        child: Text(text, style: theme.textTheme.labelSmall?.copyWith(color: theme.colorScheme.outline)),
      );

  /// "Show all" for a text that came cut.
  Widget _wholeButton(ChatMessage message) {
    final cut = message.cut;
    if (cut == null) return const SizedBox.shrink();
    if (widget.actions.loading.contains(message.id)) {
      return const Padding(
        padding: EdgeInsets.all(8),
        child: SizedBox(width: 16, height: 16, child: CircularProgressIndicator(strokeWidth: 1.5)),
      );
    }
    return TextButton(
      style: TextButton.styleFrom(visualDensity: VisualDensity.compact, padding: EdgeInsets.zero),
      onPressed: () => widget.actions.loadWhole(message),
      child: Text('Show all (${formatBytes(cut)})'),
    );
  }

  Widget _images(ChatMessage message) {
    final loading = widget.actions.loading.contains(message.id);
    return Wrap(spacing: 6, runSpacing: 6, children: [
      for (var i = 0; i < message.images.length; i++)
        ActionChip(
          avatar: loading
              ? const SizedBox(width: 16, height: 16, child: CircularProgressIndicator(strokeWidth: 1.5))
              : const Icon(Icons.image_outlined, size: 18),
          label: Text('Image ${i + 1} · ${formatBytes(message.images[i].bytes)}'),
          visualDensity: VisualDensity.compact,
          onPressed: loading ? null : () => widget.actions.openImage(message, i),
        ),
    ]);
  }

  static IconData _toolIcon(String? tool) => switch (tool) {
        'Bash' => Icons.terminal,
        'Read' => Icons.visibility_outlined,
        'Write' => Icons.note_add_outlined,
        'Edit' || 'MultiEdit' || 'NotebookEdit' => Icons.edit_outlined,
        'Grep' || 'Glob' => Icons.search,
        'WebFetch' || 'WebSearch' => Icons.public,
        'Agent' || 'Task' => Icons.account_tree_outlined,
        'TodoWrite' => Icons.checklist,
        _ => Icons.build_outlined,
      };
}

/// Monospace text in a box, scrolled sideways rather than wrapped.
class _CodeBox extends StatelessWidget {
  const _CodeBox({required this.text, this.error = false});

  final String text;
  final bool error;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.all(8),
      decoration: BoxDecoration(
        color: error ? colors.errorContainer.withValues(alpha: 0.4) : colors.surfaceContainerHighest,
        borderRadius: BorderRadius.circular(8),
      ),
      child: SingleChildScrollView(
        scrollDirection: Axis.horizontal,
        child: Text(
          text.isEmpty ? '(nothing)' : text,
          style: theme.textTheme.bodySmall?.copyWith(fontFamily: 'monospace', fontFamilyFallback: TerminalFonts.fallback, height: 1.35),
        ),
      ),
    );
  }
}

/// A unified diff: what was taken out in red, what was put in in green.
class _DiffBox extends StatelessWidget {
  const _DiffBox({required this.diff});

  final String diff;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    final dark = theme.brightness == Brightness.dark;
    final base = theme.textTheme.bodySmall?.copyWith(fontFamily: 'monospace', fontFamilyFallback: TerminalFonts.fallback, height: 1.35);
    final added = dark ? const Color(0xFF1E3A24) : const Color(0xFFDDF4E0);
    final removed = dark ? const Color(0xFF45201F) : const Color(0xFFFBE0DE);
    final lines = diff.endsWith('\n') ? diff.substring(0, diff.length - 1).split('\n') : diff.split('\n');
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.symmetric(vertical: 6),
      decoration: BoxDecoration(color: colors.surfaceContainerHighest, borderRadius: BorderRadius.circular(8)),
      child: SingleChildScrollView(
        scrollDirection: Axis.horizontal,
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          for (final line in lines)
            Container(
              color: line.startsWith('+')
                  ? added
                  : line.startsWith('-')
                      ? removed
                      : null,
              padding: const EdgeInsets.symmetric(horizontal: 8),
              child: Text(
                line,
                style: line.startsWith('@@') ? base?.copyWith(color: colors.primary) : base,
              ),
            ),
        ]),
      ),
    );
  }
}

/// A file a message mentions, to open.
class _FileButton extends StatelessWidget {
  const _FileButton({required this.file, required this.onTap});

  final RemoteFile file;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    // (no Tooltip with the path: it popped up by itself while the transcript streamed,
    // as chips moved under a resting pointer or finger; the file viewer shows the path)
    return ActionChip(
      avatar: Icon(remoteFileIcon(file.kind), size: 18),
      label: Text('${file.name} · ${formatBytes(file.size)}', overflow: TextOverflow.ellipsis),
      visualDensity: VisualDensity.compact,
      onPressed: onTap,
    );
  }
}

/// A message sent from here that the transcript does not have yet (or that failed to send).
class _PendingBubble extends StatelessWidget {
  const _PendingBubble({required this.pending, required this.onRetry});

  final _Pending pending;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    return Padding(
      padding: const EdgeInsets.only(top: 14),
      child: Column(crossAxisAlignment: CrossAxisAlignment.end, children: [
        ConstrainedBox(
          constraints: BoxConstraints(maxWidth: MediaQuery.sizeOf(context).width * 0.82),
          child: Opacity(
            opacity: 0.6,
            child: Container(
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
              decoration: BoxDecoration(
                color: pending.failed ? colors.errorContainer : colors.primaryContainer,
                borderRadius: BorderRadius.circular(20),
              ),
              child: Text(pending.text, style: theme.textTheme.bodyMedium),
            ),
          ),
        ),
        const SizedBox(height: 2),
        if (pending.failed)
          TextButton.icon(
            onPressed: onRetry,
            icon: const Icon(Icons.refresh, size: 16),
            label: Text('Not sent (${pending.error}): try again', overflow: TextOverflow.ellipsis),
          )
        else
          Text('Sending…', style: theme.textTheme.labelSmall?.copyWith(color: colors.outline)),
      ]),
    );
  }
}

/// A question Claude asks (AskUserQuestion), to answer from here: its options as buttons, which
/// press their numbers in the pane, as picking them there does. With several questions, one at a
/// time (Tab goes to the next one, as in the pane), and then the answers are submitted.
class _QuestionCard extends StatefulWidget {
  const _QuestionCard({
    super.key,
    required this.message,
    required this.client,
    required this.sessionId,
    required this.onKey,
    required this.onType,
  });

  final ChatMessage message;
  final RemoteClient client;
  final String sessionId;
  final Future<void> Function(String key) onKey;
  final VoidCallback onType;

  @override
  State<_QuestionCard> createState() => _QuestionCardState();
}

class _Question {
  _Question(this.header, this.text, this.options, this.multiple);
  final String header;
  final String text;
  final List<({String label, String description})> options;
  final bool multiple;

  /// The questions of an AskUserQuestion call's input; null if it is not whole.
  static List<_Question>? parse(String? detail) {
    if (detail == null) return null;
    try {
      final input = jsonDecode(detail);
      return [
        for (final q in (input['questions'] as List))
          _Question(
            '${q['header'] ?? ''}',
            '${q['question'] ?? ''}',
            [
              for (final o in (q['options'] as List? ?? const []))
                (label: '${o['label'] ?? ''}', description: '${o['description'] ?? ''}'),
            ],
            q['multiSelect'] == true,
          ),
      ];
    } catch (_) {
      return null;
    }
  }
}

class _QuestionCardState extends State<_QuestionCard> {
  List<_Question>? _questions;
  bool _reading = false;

  /// Which question the pane is on (as far as is known here), and the options picked in each.
  int _at = 0;
  final _picked = <int, Set<int>>{};

  @override
  void initState() {
    super.initState();
    _questions = _Question.parse(widget.message.detail);
    if (_questions == null) _readWhole();
  }

  /// The input was cut (by a bridge from before questions came whole): read it whole.
  Future<void> _readWhole() async {
    setState(() => _reading = true);
    try {
      final messages = await widget.client.transcriptEntry(widget.sessionId, widget.message.offset);
      final whole = messages.where((m) => m.id == widget.message.id).firstOrNull;
      if (mounted) setState(() => _questions = _Question.parse(whole?.detail));
    } catch (_) {
      // (answered in the pane, or with the keys)
    } finally {
      if (mounted) setState(() => _reading = false);
    }
  }

  /// Whether the answers are submitted at the end (one question picked from one option goes at once).
  bool get _submits => (_questions?.length ?? 0) > 1 || (_questions?.any((q) => q.multiple) ?? false);

  void _pick(int option) {
    final question = _questions![_at];
    widget.onKey('${option + 1}');
    setState(() {
      final picked = _picked.putIfAbsent(_at, () => {});
      if (question.multiple) {
        if (!picked.remove(option)) picked.add(option);
      } else {
        picked
          ..clear()
          ..add(option);
        _at++;
      }
    });
  }

  void _next() {
    widget.onKey('Tab');
    setState(() => _at++);
  }

  void _back() {
    widget.onKey('Left');
    setState(() => _at = _at > 0 ? _at - 1 : 0);
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    final questions = _questions;
    final Widget body;
    if (questions == null || questions.isEmpty) {
      body = _reading
          ? const Center(child: SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2)))
          : Text('Claude asks a question: answer it in the pane, or with the keys below.',
              style: theme.textTheme.bodyMedium);
    } else if (_at >= questions.length) {
      body = Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        for (var i = 0; i < questions.length; i++)
          Text(
            '${questions[i].header.isEmpty ? 'Answer ${i + 1}' : questions[i].header}: '
            '${(_picked[i] ?? {}).map((o) => questions[i].options[o].label).join(', ')}',
            style: theme.textTheme.bodySmall,
          ),
        const SizedBox(height: 8),
        if (_submits)
          Row(children: [
            FilledButton.icon(
              icon: const Icon(Icons.send, size: 18),
              label: const Text('Submit answers'),
              onPressed: () => widget.onKey('Enter'),
            ),
            const SizedBox(width: 8),
            TextButton(onPressed: _back, child: const Text('Back')),
          ])
        else
          Text('Answered', style: theme.textTheme.labelMedium?.copyWith(color: colors.outline)),
      ]);
    } else {
      final question = questions[_at];
      final picked = _picked[_at] ?? const <int>{};
      body = Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          if (question.header.isNotEmpty)
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
              decoration: BoxDecoration(color: colors.secondaryContainer, borderRadius: BorderRadius.circular(8)),
              child: Text(question.header, style: theme.textTheme.labelSmall),
            ),
          const Spacer(),
          if (questions.length > 1)
            Text('${_at + 1} of ${questions.length}', style: theme.textTheme.labelSmall?.copyWith(color: colors.outline)),
        ]),
        const SizedBox(height: 6),
        Text(question.text, style: theme.textTheme.titleSmall),
        if (question.multiple)
          Text('Pick all that apply', style: theme.textTheme.labelSmall?.copyWith(color: colors.outline)),
        const SizedBox(height: 6),
        for (var i = 0; i < question.options.length; i++)
          Padding(
            padding: const EdgeInsets.only(bottom: 6),
            child: _OptionButton(
              number: i + 1,
              label: question.options[i].label,
              description: question.options[i].description,
              picked: picked.contains(i),
              multiple: question.multiple,
              onTap: () => _pick(i),
            ),
          ),
        Row(children: [
          TextButton.icon(
            icon: const Icon(Icons.edit, size: 16),
            label: const Text('Type an answer'),
            onPressed: () {
              // (the row after the options takes typing)
              widget.onKey('${question.options.length + 1}');
              widget.onType();
            },
          ),
          const Spacer(),
          if (_at > 0) TextButton(onPressed: _back, child: const Text('Back')),
          if (question.multiple || questions.length > 1) FilledButton.tonal(onPressed: _next, child: const Text('Next')),
        ]),
      ]);
    }
    // (at the end of the conversation, as Claude's last word)
    return Padding(
      padding: const EdgeInsets.only(top: 14, bottom: 4),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        body,
        // the pane's own keys, for whatever the buttons do not get right
        Wrap(crossAxisAlignment: WrapCrossAlignment.center, children: [
          for (final (key, icon) in const [
            ('Up', Icons.keyboard_arrow_up),
            ('Down', Icons.keyboard_arrow_down),
            ('Tab', Icons.keyboard_tab),
            ('Enter', Icons.keyboard_return),
          ])
            IconButton(
              tooltip: key,
              visualDensity: VisualDensity.compact,
              color: colors.outline,
              icon: Icon(icon, size: 20),
              onPressed: () => widget.onKey(key),
            ),
          TextButton(onPressed: () => widget.onKey('Esc'), child: const Text('Dismiss (Esc)')),
        ]),
      ]),
    );
  }
}

/// An option of a question: its number (or, picking several, a box), label and description.
class _OptionButton extends StatelessWidget {
  const _OptionButton({
    required this.number,
    required this.label,
    required this.description,
    required this.picked,
    required this.multiple,
    required this.onTap,
  });

  final int number;
  final String label;
  final String description;
  final bool picked;
  final bool multiple;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    return DashedBox(
      selected: picked,
      onTap: onTap,
      child: Row(children: [
        if (multiple)
          Icon(picked ? Icons.check_box : Icons.check_box_outline_blank, size: 20, color: colors.primary)
        else
          Text('$number.', style: theme.textTheme.labelLarge?.copyWith(color: colors.outline)),
        const SizedBox(width: 10),
        Expanded(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(label, style: theme.textTheme.bodyMedium),
            if (description.isNotEmpty)
              Text(description, style: theme.textTheme.bodySmall?.copyWith(color: colors.onSurfaceVariant)),
          ]),
        ),
      ]),
    );
  }
}
