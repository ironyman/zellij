// The session with the bridge, through the native library's link (end-to-end encrypted; direct
// over a hole punched connection when the networks allow it, through the server's relay when
// they do not): the host's state, its notifications, requests, pane streams, and how the link is
// doing. The native client reconnects on its own.

import 'dart:async';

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

/// A followed pane: its renders and its end.
class PaneStream {
  PaneStream(this.sub);
  final String sub;
  final _events = StreamController<Map<String, dynamic>>.broadcast();
  Stream<Map<String, dynamic>> get events => _events.stream;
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

  Link? _link;
  StreamSubscription? _subscription;
  bool _started = false;
  int _nextId = 0;
  final Map<int, Completer<dynamic>> _pending = {};
  final Map<String, PaneStream> _streams = {};

  Future<void> start() async {
    if (_started) return;
    _started = true;
    try {
      final link = await _connect(pairing.native);
      _link = link;
      _subscription = link.events.listen(_handle);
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
  }

  /// Tries the direct connection again (eg. when the app comes back, or on the user's ask).
  void reconnect() => _link?.retryDirect();

  void _failPending(String error) {
    for (final completer in _pending.values) {
      completer.completeError(RequestError(error));
    }
    _pending.clear();
    for (final stream in _streams.values) {
      stream._events.add({'kind': 'closed'});
    }
    _streams.clear();
  }

  void _handle(Map<String, dynamic> message) {
    switch (message['t']) {
      case 'link':
        stage = message['status'] as String? ?? 'connecting';
        linkDetail = message['detail'] as String?;
        switch (stage) {
          case 'direct':
            path = LinkPath.direct;
            status = LinkStatus.connected;
          case 'relay':
            path = LinkPath.relay;
            status = LinkStatus.connected;
          case 'offline':
            path = null;
            status = LinkStatus.offline;
            _failPending(linkDetail ?? 'offline');
          case 'connecting':
            path = null;
            status = LinkStatus.connecting;
            _failPending('reconnecting');
          default:
            // (securing, punching: the session is being set up)
            if (path == null) status = LinkStatus.connecting;
        }
      case 'presence':
        hostOnline = message['online'] == true;
        if (!hostOnline) _failPending('the bridge is not running');
      case 'unpaired':
        unpaired = true;
      case 'closed':
        status = LinkStatus.offline;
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
        _streams[message['sub']]?._events.add(message);
        if (message['kind'] == 'closed') _streams.remove(message['sub']);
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

  Future<List<ZellijSession>> zellijSessions() async {
    final result = await request('zellij.sessions') as Map;
    return [
      for (final s in result['sessions'] as List) ZellijSession.fromJson(Map<String, dynamic>.from(s as Map)),
    ];
  }

  Future<List<ZellijPane>> panes(String session) async {
    final result = await request('zellij.panes', {'session': session}) as Map;
    return [
      for (final p in result['panes'] as List) ZellijPane.fromJson(Map<String, dynamic>.from(p as Map)),
    ];
  }

  /// Follows a pane. With [columns] and [rows], the pane's tab on the host is fitted to that
  /// size, as for a terminal of that size: see [resize].
  Future<PaneStream> attach(String session, String pane, {int? columns, int? rows}) async {
    final result = await request('pane.attach', {
      'session': session,
      'pane': pane,
      if (columns != null && rows != null) ...{'columns': columns, 'rows': rows},
    }) as Map;
    final stream = PaneStream(result['sub'] as String);
    _streams[stream.sub] = stream;
    return stream;
  }

  /// Views a pane attached with a size at another size.
  Future<void> resize(PaneStream stream, int columns, int rows) =>
      request('pane.resize', {'sub': stream.sub, 'columns': columns, 'rows': rows});

  Future<void> detach(PaneStream stream) async {
    _streams.remove(stream.sub);
    try {
      await request('pane.detach', {'sub': stream.sub});
    } catch (_) {}
  }

  Future<void> paneInput(String session, String pane, String data) =>
      request('pane.input', {'session': session, 'pane': pane, 'data': data});

  Future<void> paneKeys(String session, String pane, List<String> keys) =>
      request('pane.keys', {'session': session, 'pane': pane, 'keys': keys});

  Future<void> focusPane(String session, String pane) =>
      request('pane.focus', {'session': session, 'pane': pane});

  @override
  void dispose() {
    stop();
    _notices.close();
    super.dispose();
  }
}
