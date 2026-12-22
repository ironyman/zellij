// The session with the bridge, through the native library's link (end-to-end encrypted; direct
// over a hole punched connection when the networks allow it, through the server's relay when
// they do not): the host's state, its notifications, requests, pane streams, and how the link is
// doing. The native client reconnects on its own.

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';

import '../native.dart';
import 'models.dart';
import 'pairing.dart';

enum LinkStatus { connecting, connected, offline }

/// How the session's data travels.
enum LinkPath {
  /// Peer to peer, over a hole punched TCP connection.
  direct,

  /// Through the server: slower, still end-to-end encrypted.
  relay,
}

class RequestError implements Exception {
  RequestError(this.message);
  final String message;
  @override
  String toString() => message;
}

/// A followed pane: its renders and its end. It outlives the session it was attached in: when
/// the link comes back (or the bridge restarted), it is attached again by itself, and its
/// events say so (`reconnecting`, then `reattached` and a first render). Only `closed` ends it.
class PaneStream {
  PaneStream._(this.sub, this.session, this.pane, this.columns, this.rows);

  /// The bridge's id for it, which changes when it is attached again.
  String sub;
  final String session;
  final String pane;

  /// The size it is viewed at (when attached with one): kept for attaching it again.
  int? columns;
  int? rows;

  /// Its session ended: it waits to be attached again.
  bool _stale = false;
  bool _closed = false;

  final _events = StreamController<Map<String, dynamic>>.broadcast();
  Stream<Map<String, dynamic>> get events => _events.stream;

  void _add(Map<String, dynamic> event) {
    if (!_closed) _events.add(event);
  }

  void _close([String? error]) {
    if (_closed) return;
    _events.add({'kind': 'closed', 'error': ?error});
    _closed = true;
  }
}

/// A followed transcript (`session.follow`): what Claude Code writes to it, as it writes it -
/// `{kind: "transcript", messages, start, end}` events, and `reset` when it must be read afresh.
/// Like a [PaneStream], it is followed again by itself once a lost link is back (from [end]);
/// only `closed` ends it.
class TranscriptFollow {
  TranscriptFollow._(this.sub, this.sessionId, this.agent, this.everything, this.end);

  String sub;
  final String sessionId;
  final String? agent;
  final bool everything;

  /// Where what came so far ends in the transcript.
  int end;

  bool _stale = false;
  bool _closed = false;

  final _events = StreamController<Map<String, dynamic>>.broadcast();
  Stream<Map<String, dynamic>> get events => _events.stream;

  void _add(Map<String, dynamic> event) {
    if (!_closed) _events.add(event);
  }

  void _close([String? error]) {
    if (_closed) return;
    _events.add({'kind': 'closed', 'error': ?error});
    _closed = true;
  }
}

class RemoteClient extends ChangeNotifier {
  RemoteClient(this.pairing, {Future<Link> Function(Map<String, dynamic> pairing)? connect})
      : _connect = connect ?? NativeLink.connect;

  final Pairing pairing;
  final Future<Link> Function(Map<String, dynamic> pairing) _connect;

  LinkStatus status = LinkStatus.connecting;

  /// What the link is doing: connecting, securing (the handshake), punching (trying the direct
  /// connection), direct, relay, offline.
  String stage = 'connecting';
  LinkPath? path;

  /// Why the link is relayed or offline, when it is.
  String? linkDetail;
  bool hostOnline = false;
  HostState? state;
  final List<Notice> notices = [];

  /// Notifications as they arrive (not the ones caught up on when connecting).
  final _notices = StreamController<Notice>.broadcast();
  Stream<Notice> get newNotices => _notices.stream;

  /// Set when the server said this device is no longer paired.
  bool unpaired = false;

  /// How each forwarded port is doing (the native client's listeners).
  List<ForwardStatus> forwards = const [];
  List<PortForward> _forwards = const [];

  Link? _link;
  StreamSubscription? _subscription;
  bool _started = false;
  int _nextId = 0;
  final Map<int, Completer<dynamic>> _pending = {};
  final Map<String, PaneStream> _streams = {};
  final Map<String, TranscriptFollow> _follows = {};

  Future<void> start() async {
    if (_started) return;
    _started = true;
    try {
      final link = await _connect(pairing.native);
      _link = link;
      _subscription = link.events.listen(_handle);
      if (_forwards.isNotEmpty) _applyForwards();
    } catch (e) {
      stage = 'offline';
      status = LinkStatus.offline;
      linkDetail = '$e';
      notifyListeners();
    }
  }

  void stop() {
    _started = false;
    _subscription?.cancel();
    _link?.close();
    _link = null;
    _failPending('disconnected');
    for (final stream in _streams.values) {
      stream._close();
    }
    _streams.clear();
    for (final follow in _follows.values) {
      follow._close();
    }
    _follows.clear();
  }

  /// The ports to forward (the enabled ones listen on the phone's localhost).
  void setForwards(List<PortForward> forwards) {
    _forwards = List.of(forwards);
    _applyForwards();
  }

  void _applyForwards() {
    _link?.setForwards([
      for (final forward in _forwards)
        if (forward.enabled) forward.toNative(),
    ]);
  }

  /// How a forwarded port is doing, if it is forwarded.
  ForwardStatus? forwardStatus(int localPort) =>
      forwards.where((status) => status.localPort == localPort).firstOrNull;

  /// Tries the direct connection again (eg. when the app comes back, or on the user's ask).
  void retryDirect() => _link?.retryDirect();

  /// Set when the user disconnected (see [disconnect]), until they connect again.
  bool disconnected = false;

  /// Closes the link on the user's ask (the background notification's Disconnect button): it
  /// stops retrying too, until [reconnect]. The panes followed wait to be attached again.
  void disconnect() {
    if (disconnected) return;
    _sessionLost('disconnected');
    _started = false;
    _subscription?.cancel();
    _subscription = null;
    _link?.close();
    _link = null;
    disconnected = true;
    path = null;
    stage = 'offline';
    status = LinkStatus.offline;
    linkDetail = 'Disconnected';
    hostOnline = false;
    notifyListeners();
  }

  /// Starts the link over, as restarting the app would: for when it seems stuck. What was asked
  /// of the last session fails, and the panes followed in it are attached again once connected.
  void reconnect() {
    disconnected = false;
    final link = _link;
    if (link == null) {
      // (it never started: eg. the native client failed to)
      _started = false;
      stage = 'connecting';
      status = LinkStatus.connecting;
      linkDetail = null;
      notifyListeners();
      start();
      return;
    }
    path = null;
    stage = 'connecting';
    status = LinkStatus.connecting;
    linkDetail = null;
    _sessionLost('reconnecting');
    notifyListeners();
    link.reconnect();
  }

  void _failPending(String error) {
    for (final completer in _pending.values) {
      completer.completeError(RequestError(error));
    }
    _pending.clear();
  }

  /// The session with the bridge is over (the link went down, or a new session is being set
  /// up): what was asked of it will not be answered, and the panes followed in it are no longer
  /// followed - they wait to be attached again (see [_reattach]).
  void _sessionLost(String why) {
    _failPending(why);
    for (final stream in _streams.values) {
      if (stream._stale) continue;
      stream._stale = true;
      stream._add({'kind': 'reconnecting', 'reason': why});
    }
    for (final follow in _follows.values) {
      if (follow._stale) continue;
      follow._stale = true;
      follow._add({'kind': 'reconnecting', 'reason': why});
    }
  }

  /// Attaches the panes that waited for a session again, now that there is one.
  void _reattach() {
    final stale = _streams.values.where((s) => s._stale).toList();
    // the old subscriptions first, in case the bridge still has them (the link came back without
    // a new session): left attached, their size - eg. with the keyboard open - would hold the tab
    // at that size, as Zellij fits a tab to the smallest of the clients viewing it. (All of them
    // before any attach: a restarted bridge hands out the same names again.)
    for (final stream in stale) {
      request('pane.detach', {'sub': stream.sub}).catchError((_) => null);
    }
    for (final stream in stale) {
      stream._stale = false;
      final old = stream.sub;
      request('pane.attach', _attachParams(stream.session, stream.pane, stream.columns, stream.rows)).then((result) {
        if (stream._closed || _streams[old] != stream) {
          request('pane.detach', {'sub': (result as Map)['sub']}).catchError((_) => null);
          return;
        }
        _streams.remove(old);
        stream.sub = (result as Map)['sub'] as String;
        _streams[stream.sub] = stream;
        stream._add({'kind': 'reattached'});
      }, onError: (Object e) {
        if (_streams[old] != stream) return;
        if (e is RequestError && _transient(e.message)) {
          // (the link went again before it answered: tried once it is back)
          stream._stale = true;
          return;
        }
        _streams.remove(old);
        stream._close('$e');
      });
    }
  }

  /// Follows again the transcripts that waited for a session, from where they were.
  void _refollow() {
    final stale = _follows.values.where((f) => f._stale).toList();
    for (final follow in stale) {
      request('pane.detach', {'sub': follow.sub}).catchError((_) => null);
    }
    for (final follow in stale) {
      follow._stale = false;
      final old = follow.sub;
      request('session.follow', _followParams(follow.sessionId, follow.agent, follow.end, follow.everything)).then(
          (result) {
        if (follow._closed || _follows[old] != follow) {
          request('pane.detach', {'sub': (result as Map)['sub']}).catchError((_) => null);
          return;
        }
        _follows.remove(old);
        follow.sub = (result as Map)['sub'] as String;
        _follows[follow.sub] = follow;
        follow._add({'kind': 'reattached'});
      }, onError: (Object e) {
        if (_follows[old] != follow) return;
        if (e is RequestError && _transient(e.message)) {
          follow._stale = true;
          return;
        }
        _follows.remove(old);
        follow._close('$e');
      });
    }
  }

  static Map<String, dynamic> _followParams(String sessionId, String? agent, int after, bool everything) => {
        'id': sessionId,
        'agent': ?agent,
        'after': after,
        'everything': everything,
      };

  static bool _transient(String error) =>
      error == 'reconnecting' || error == 'not connected' || error == 'no answer' || error.contains('not running');

  static Map<String, dynamic> _attachParams(String session, String pane, int? columns, int? rows) => {
        'session': session,
        'pane': pane,
        if (columns != null && rows != null) ...{'columns': columns, 'rows': rows},
      };

  void _handle(Map<String, dynamic> message) {
    switch (message['t']) {
      case 'link':
        stage = message['status'] as String? ?? 'connecting';
        linkDetail = message['detail'] as String?;
        switch (stage) {
          case 'direct':
            path = LinkPath.direct;
            status = LinkStatus.connected;
            _reattach();
            _refollow();
          case 'relay':
            path = LinkPath.relay;
            status = LinkStatus.connected;
            _reattach();
            _refollow();
          case 'offline':
            path = null;
            status = LinkStatus.offline;
            _sessionLost(linkDetail ?? 'offline');
          case 'connecting':
            path = null;
            status = LinkStatus.connecting;
            _sessionLost('reconnecting');
          case 'securing':
            // a new session (eg. the bridge reconnected to the server): the last one is over,
            // and with it the bridge's subscriptions
            path = null;
            status = LinkStatus.connecting;
            _sessionLost('reconnecting');
          default:
            // (securing, punching: the session is being set up)
            if (path == null) status = LinkStatus.connecting;
        }
      case 'presence':
        hostOnline = message['online'] == true;
        if (!hostOnline) _sessionLost('the bridge is not running');
      case 'unpaired':
        unpaired = true;
      case 'closed':
        status = LinkStatus.offline;
      case 'forwards':
        forwards = [
          for (final f in (message['forwards'] as List? ?? const []))
            ForwardStatus.fromJson(Map<String, dynamic>.from(f as Map)),
        ];
      case 'state':
        state = HostState.fromJson(Map<String, dynamic>.from(message['state'] as Map));
      case 'notifications':
        notices
          ..clear()
          ..addAll([
            for (final n in (message['notifications'] as List? ?? const []))
              Notice.fromJson(Map<String, dynamic>.from(n as Map)),
          ]);
      case 'notify':
        final notice = Notice.fromJson(Map<String, dynamic>.from(message['notification'] as Map));
        notices.insert(0, notice);
        if (notices.length > 100) notices.removeLast();
        _notices.add(notice);
      case 'res':
        final completer = _pending.remove(message['id']);
        if (completer != null) {
          if (message['ok'] == true) {
            completer.complete(message['result']);
          } else {
            completer.completeError(RequestError('${message['error'] ?? 'failed'}'));
          }
        }
        return;
      case 'stream':
        final follow = _follows[message['sub']];
        if (follow != null) {
          if (follow._stale) return;
          if (message['kind'] == 'transcript') {
            final end = message['end'];
            if (end is int && end > follow.end) follow.end = end;
          }
          if (message['kind'] == 'reset' || message['kind'] == 'closed') {
            _follows.remove(message['sub']);
            follow._add(Map<String, dynamic>.from(message));
            follow._close();
          } else {
            follow._add(Map<String, dynamic>.from(message));
          }
          return;
        }
        final stream = _streams[message['sub']];
        if (stream == null || stream._stale) return;
        if (message['kind'] == 'closed') {
          _streams.remove(message['sub']);
          stream._close();
        } else {
          stream._add(message);
        }
        return;
      default:
        return;
    }
    notifyListeners();
  }

  /// Asks the bridge something (see the requests in remote/docs/PROTOCOL.md).
  Future<dynamic> request(String method, [Map<String, dynamic> params = const {}]) {
    final link = _link;
    if (link == null || status != LinkStatus.connected) {
      return Future.error(RequestError('not connected'));
    }
    final id = ++_nextId;
    final completer = Completer<dynamic>();
    _pending[id] = completer;
    link.send({'t': 'req', 'id': id, 'method': method, 'params': params});
    return completer.future.timeout(const Duration(seconds: 30), onTimeout: () {
      _pending.remove(id);
      throw RequestError('no answer');
    });
  }

  // The requests, typed

  Future<String> upsertTask(Map<String, dynamic> task) async {
    final result = await request('task.upsert', {'task': task});
    return (result as Map)['id'] as String;
  }

  Future<void> deleteTask(String id) => request('task.delete', {'id': id});
  Future<void> runTask(String id) => request('task.run', {'id': id});
  Future<void> sendToTask(String id, String text, {bool submit = true}) =>
      request('task.send', {'id': id, 'text': text, 'submit': submit});
  Future<void> sendToSession(String id, String text, {bool submit = true}) =>
      request('session.send', {'id': id, 'text': text, 'submit': submit});

  /// Presses a key (named as for [paneKeys], eg. `Esc`) where the session runs: its pane, or the
  /// terminal it runs in on the computer.
  Future<void> sessionKey(String id, String key) => request('session.key', {'id': id, 'key': key});

  /// The last Zellij sessions, and panes of each, listed: shown at once while they are listed
  /// again (each listing runs a Zellij command on the host, which takes a moment).
  List<ZellijSession>? lastSessions;
  final Map<String, List<ZellijPane>> lastPanes = {};

  /// The running Zellij sessions (exited ones are left out: the phone does not offer them).
  Future<List<ZellijSession>> zellijSessions() async {
    final result = await request('zellij.sessions') as Map;
    final sessions = [
      for (final s in result['sessions'] as List) ZellijSession.fromJson(Map<String, dynamic>.from(s as Map)),
    ].where((s) => !s.exited).toList();
    lastSessions = sessions;
    lastPanes.removeWhere((name, _) => !sessions.any((s) => s.name == name));
    return sessions;
  }

  Future<List<ZellijPane>> panes(String session) async {
    final result = await request('zellij.panes', {'session': session}) as Map;
    final panes = [
      for (final p in result['panes'] as List) ZellijPane.fromJson(Map<String, dynamic>.from(p as Map)),
    ];
    lastPanes[session] = panes;
    return panes;
  }

  /// Follows a pane. With [columns] and [rows], the pane's tab on the host is fitted to that
  /// size, as for a terminal of that size: see [resize].
  Future<PaneStream> attach(String session, String pane, {int? columns, int? rows}) async {
    final result = await request('pane.attach', _attachParams(session, pane, columns, rows)) as Map;
    final stream = PaneStream._(result['sub'] as String, session, pane, columns, rows);
    _streams[stream.sub] = stream;
    return stream;
  }

  /// Views a pane attached with a size at another size. While it waits to be attached again,
  /// the size is kept for then.
  Future<void> resize(PaneStream stream, int columns, int rows) async {
    stream
      ..columns = columns
      ..rows = rows;
    if (stream._stale || stream._closed) return;
    try {
      await request('pane.resize', {'sub': stream.sub, 'columns': columns, 'rows': rows});
    } on RequestError catch (e) {
      // (the bridge no longer knows it - eg. it restarted: attached again, at this size)
      if (e.message != 'no such subscription' || _streams[stream.sub] != stream) rethrow;
      stream._stale = true;
      stream._add({'kind': 'reconnecting', 'reason': e.message});
      _reattach();
    }
  }

  Future<void> detach(PaneStream stream) async {
    if (_streams[stream.sub] == stream) _streams.remove(stream.sub);
    stream._closed = true;
    if (stream._stale) return;
    try {
      await request('pane.detach', {'sub': stream.sub});
    } catch (_) {}
  }

  /// Opens a new tab in a Zellij session, named and in a folder when given (`~` is the home
  /// folder on the host); returns its panes.
  Future<List<ZellijPane>> newTab(String session, {String? name, String? cwd}) async {
    final result = await request('zellij.new_tab', {
      'session': session,
      if (name != null && name.trim().isNotEmpty) 'name': name.trim(),
      if (cwd != null && cwd.trim().isNotEmpty) 'cwd': cwd.trim(),
    }) as Map;
    return [
      for (final p in result['panes'] as List? ?? const []) ZellijPane.fromJson(Map<String, dynamic>.from(p as Map)),
    ];
  }

  /// Opens a new tab running an AI agent ([agent] is `claude`, `codex`, `opencode` or
  /// `antigravity`) in a Zellij session, in [cwd] when given (`~` is the home folder on the
  /// host), else in the folder of the session's focused pane; returns its panes.
  /// Starts a new Zellij session in the background on the computer (no name: the computer makes
  /// one up). Returns its name, once it runs.
  Future<String> startSession([String? name]) async {
    final result = await request('zellij.start_session', {
      if (name != null && name.trim().isNotEmpty) 'session': name.trim(),
    }) as Map;
    final started = result['session'] as String;
    unawaited(zellijSessions().catchError((Object _) => <ZellijSession>[]));
    return started;
  }

  Future<List<ZellijPane>> newAgentTab(String session, String agent, {String? cwd}) async {
    final result = await request('zellij.new_agent_tab', {
      'session': session,
      'agent': agent,
      if (cwd != null && cwd.trim().isNotEmpty) 'cwd': cwd.trim(),
    }) as Map;
    return [
      for (final p in result['panes'] as List? ?? const []) ZellijPane.fromJson(Map<String, dynamic>.from(p as Map)),
    ];
  }

  Future<void> paneInput(String session, String pane, String data) =>
      request('pane.input', {'session': session, 'pane': pane, 'data': data});

  Future<void> paneKeys(String session, String pane, List<String> keys) =>
      request('pane.keys', {'session': session, 'pane': pane, 'keys': keys});

  Future<void> focusPane(String session, String pane) =>
      request('pane.focus', {'session': session, 'pane': pane});

  /// A piece of a Claude session's conversation: its end, what follows [after] (the last
  /// piece's `end`), or what comes before [before] (the first piece's `start`).
  /// With [agent], one of its sub agents'; with [everything], also what Claude Code hides.
  Future<TranscriptPiece> transcript(String sessionId,
      {String? agent, int? after, int? before, bool everything = false}) async {
    final result = await request('session.transcript', {
      'id': sessionId,
      'agent': ?agent,
      'after': ?after,
      'before': ?before,
      'everything': everything,
    }) as Map;
    return TranscriptPiece.fromJson(Map<String, dynamic>.from(result));
  }

  /// The messages of one transcript line (a message's [ChatMessage.offset]), whole: texts that
  /// were cut, and images' data.
  Future<List<ChatMessage>> transcriptEntry(String sessionId, int offset, {String? agent}) async {
    final result = await request('session.entry', {'id': sessionId, 'agent': ?agent, 'offset': offset}) as Map;
    return [
      for (final m in result['messages'] as List? ?? const [])
        if (m is Map)
          if (ChatMessage.fromJson(Map<String, dynamic>.from(m)) case final message?) message,
    ];
  }

  /// Follows what is written to a transcript after [after] (see [TranscriptFollow]).
  Future<TranscriptFollow> follow(String sessionId, {String? agent, required int after, bool everything = false}) async {
    final result = await request('session.follow', _followParams(sessionId, agent, after, everything)) as Map;
    final follow = TranscriptFollow._(result['sub'] as String, sessionId, agent, everything, after);
    _follows[follow.sub] = follow;
    return follow;
  }

  Future<void> unfollow(TranscriptFollow follow) async {
    if (_follows[follow.sub] == follow) _follows.remove(follow.sub);
    follow._closed = true;
    if (follow._stale) return;
    try {
      await request('pane.detach', {'sub': follow.sub});
    } catch (_) {}
  }

  /// What is in a folder on the computer (`~`, or nothing, is the home folder; a relative path
  /// is in it): for picking where a new tab or session starts.
  Future<FolderListing> listFolder(String path) async {
    final result = await request('fs.list', {'path': path}) as Map;
    return FolderListing.fromJson(Map<String, dynamic>.from(result));
  }

  /// The images, videos and text files whose paths a pane shows, nearest to [row] and [column]
  /// (on its screen) first.
  Future<List<RemoteFile>> findFiles(String session, String pane, {int? row, int? column}) async {
    final result = await request('file.find', {
      'session': session,
      'pane': pane,
      'row': ?row,
      'column': ?column,
    }) as Map;
    return [
      for (final f in result['files'] as List? ?? const [])
        if (RemoteFile.fromJson(Map<String, dynamic>.from(f as Map)) case final file?) file,
    ];
  }

  /// Reads a file the bridge offered into [into], a piece at a time - several on the way at once
  /// over a direct link, one at a time through the relay - up to [limit] bytes. When the link
  /// drops meanwhile, it goes on once it is back. [onProgress] is told the bytes read so far;
  /// [cancelled] is asked before each piece. Returns how many bytes were read.
  Future<int> download(
    RemoteFile file,
    File into, {
    int? limit,
    void Function(int done, int total)? onProgress,
    bool Function()? cancelled,
  }) async {
    var total = limit == null ? file.size : (file.size < limit ? file.size : limit);
    final output = into.openSync(mode: FileMode.write);
    try {
      var next = 0;
      var done = 0;
      var failed = false;
      Future<void> read() async {
        while (next < total && !failed) {
          if (cancelled?.call() == true) throw RequestError('cancelled');
          final direct = path == LinkPath.direct;
          final offset = next;
          final length = _min(direct ? _directPiece : _relayPiece, total - offset);
          next += length;
          final piece = await _readPiece(file.token, offset, length);
          final data = base64.decode(piece['data'] as String? ?? '');
          if (data.isNotEmpty) {
            output
              ..setPositionSync(offset)
              ..writeFromSync(data);
          }
          done += data.length;
          // (the file got shorter meanwhile: it ends here)
          if (data.length < length) total = _min(total, offset + data.length);
          onProgress?.call(done, total);
        }
      }

      // (one failed: the others stop too)
      Future<void> worker() => read().catchError((Object e) {
            failed = true;
            throw e;
          });

      final workers = path == LinkPath.direct ? 4 : 1;
      await Future.wait([for (var i = 0; i < workers; i++) worker()]);
      output.truncateSync(total);
      return total;
    } finally {
      output.closeSync();
    }
  }

  static const _directPiece = 256 * 1024;
  static const _relayPiece = 64 * 1024;
  static int _min(int a, int b) => a < b ? a : b;

  /// One `file.read`, asked again once the link is back when it dropped meanwhile.
  Future<Map> _readPiece(String token, int offset, int length) async {
    for (var attempt = 0;; attempt++) {
      try {
        return await request('file.read', {'token': token, 'offset': offset, 'length': length}) as Map;
      } on RequestError catch (e) {
        if (!_transient(e.message) || attempt >= 5) rethrow;
        await _connectedAgain(const Duration(seconds: 60));
      }
    }
  }

  /// Waits until the link is up (or [timeout] passed).
  Future<void> _connectedAgain(Duration timeout) async {
    if (status == LinkStatus.connected) {
      // (it dropped and came back already, or did not drop: a moment, not a busy loop)
      await Future.delayed(const Duration(seconds: 1));
      return;
    }
    final up = Completer<void>();
    void check() {
      if (status == LinkStatus.connected && !up.isCompleted) up.complete();
    }

    addListener(check);
    try {
      await up.future.timeout(timeout, onTimeout: () {});
    } finally {
      removeListener(check);
    }
  }

  @override
  void dispose() {
    stop();
    _notices.close();
    super.dispose();
  }
}
