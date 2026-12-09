import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:async/async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:zellij_remote/api/client.dart';
import 'package:zellij_remote/api/models.dart';
import 'package:zellij_remote/api/pairing.dart';
import 'package:zellij_remote/native.dart';

/// The native link, faked: what the app sent, and a way to send it events.
class FakeLink implements Link {
  final _events = StreamController<Map<String, dynamic>>.broadcast();
  final sent = <Map<String, dynamic>>[];
  final _sent = StreamController<Map<String, dynamic>>.broadcast();
  int retries = 0;
  int reconnects = 0;
  bool closed = false;

  void emit(Map<String, dynamic> event) => _events.add(event);
  Future<Map<String, dynamic>> nextSent() => _sent.stream.first;
  Future<List<Map<String, dynamic>>> nextSentMany(int count) => _sent.stream.take(count).toList();

  @override
  Stream<Map<String, dynamic>> get events => _events.stream;
  @override
  void send(Map<String, dynamic> message) {
    sent.add(message);
    _sent.add(message);
  }

  @override
  void retryDirect() => retries++;
  @override
  void reconnect() => reconnects++;
  List<Map<String, dynamic>>? forwards;
  @override
  void setForwards(List<Map<String, dynamic>> forwards) => this.forwards = forwards;
  @override
  void close() => closed = true;
}

Future<void> settle() => Future.delayed(Duration.zero);

final pairing = Pairing({
  'server': 'https://example.com',
  'token': 'd.abc.secret',
  'device_id': 'abc',
  'host_id': 'h',
  'host_name': 'desk',
  'host_public': 'AA==',
  'device_secret': 'AA==',
});

Future<(RemoteClient, FakeLink)> connected() async {
  final link = FakeLink();
  Map<String, dynamic>? given;
  final client = RemoteClient(pairing, connect: (native) async {
    given = native;
    return link;
  });
  await client.start();
  expect(given?['token'], 'd.abc.secret');
  return (client, link);
}

void main() {
  test('the link says how the data travels, and why it is relayed', () async {
    final (client, link) = await connected();
    expect(client.status, LinkStatus.connecting);
    link.emit({'t': 'presence', 'online': true});
    link.emit({'t': 'link', 'status': 'securing'});
    link.emit({'t': 'link', 'status': 'punching'});
    await settle();
    expect(client.status, LinkStatus.connecting);
    expect(client.path, isNull);
    link.emit({'t': 'link', 'status': 'direct'});
    await settle();
    expect(client.status, LinkStatus.connected);
    expect(client.path, LinkPath.direct);
    link.emit({'t': 'link', 'status': 'relay', 'detail': 'hole punching failed'});
    await settle();
    expect(client.path, LinkPath.relay);
    expect(client.linkDetail, 'hole punching failed');
    // still usable, and the user can ask for a direct connection again
    client.retryDirect();
    expect(link.retries, 1);
    // or start over, when it seems stuck
    client.reconnect();
    expect(link.reconnects, 1);
    expect(client.status, LinkStatus.connecting);
    expect(client.path, isNull);
    link.emit({'t': 'link', 'status': 'relay'});
    await settle();
    expect(client.status, LinkStatus.connected);
    link.emit({'t': 'unpaired'});
    await settle();
    expect(client.unpaired, isTrue);
    client.dispose();
    expect(link.closed, isTrue);
  });

  test('state, notifications and requests go through the link', () async {
    final (client, link) = await connected();
    final notices = <Notice>[];
    client.newNotices.listen(notices.add);
    link.emit({'t': 'presence', 'online': true});
    link.emit({'t': 'link', 'status': 'direct'});
    link.emit({
      't': 'state',
      'state': {
        'host': {'name': 'desk'},
        'tasks': [
          {'id': '1791795934932343100', 'prompt': 'Fix  the\nbug', 'cwd': '/src', 'agent': 'claude', 'at': 1791969300, 'state': 'scheduled'},
        ],
        'sessions': [
          {'id': 's1', 'cwd': '/src', 'state': 'needs_input', 'zellij_session': 'main', 'pane': 3, 'first_prompt': 'hello'},
        ],
      },
    });
    link.emit({'t': 'notifications', 'notifications': [{'id': 'old', 'title': 'Old', 'body': '', 'kind': 'done'}]});
    await settle();
    final task = client.state!.task('1791795934932343100')!;
    expect(task.title, 'Fix the bug');
    expect(task.at, DateTime.fromMillisecondsSinceEpoch(1791969300 * 1000));
    expect(client.state!.session('s1')!.canReceiveMessages, isTrue);
    expect(client.notices.single.id, 'old');
    expect(notices, isEmpty);

    link.emit({'t': 'notify', 'notification': {'id': 'n1', 'title': 'AI task done', 'body': 'Fix the bug', 'kind': 'done', 'task_id': '1791795934932343100'}});
    await settle();
    expect(notices.single.taskId, '1791795934932343100');

    final sent = link.nextSent();
    final run = client.runTask('1791795934932343100');
    final request = await sent;
    expect(request['method'], 'task.run');
    link.emit({'t': 'res', 'id': request['id'], 'ok': true, 'result': {}});
    await run;

    final sentAgain = link.nextSent();
    final send = client.sendToSession('s1', 'yes');
    final failing = await sentAgain;
    expect(failing['params'], {'id': 's1', 'text': 'yes', 'submit': true});
    link.emit({'t': 'res', 'id': failing['id'], 'ok': false, 'error': 'not allowed'});
    await expectLater(send, throwsA(isA<RequestError>().having((e) => e.message, 'message', 'not allowed')));

    // a pane stream gets its renders, and ends when the bridge goes away
    final attachSent = link.nextSent();
    final attaching = client.attach('main', 'terminal_3');
    final attach = await attachSent;
    link.emit({'t': 'res', 'id': attach['id'], 'ok': true, 'result': {'sub': 's1'}});
    final stream = await attaching;
    final events = StreamQueue(stream.events);
    link.emit({'t': 'stream', 'sub': 's1', 'kind': 'render', 'viewport': ['\$ ls'], 'initial': true});
    expect((await events.next)['viewport'], ['\$ ls']);
    link.emit({'t': 'presence', 'online': false});
    expect((await events.next)['kind'], 'reconnecting');
    client.dispose();
    expect((await events.next)['kind'], 'closed');
  });

  test('a pane stream is attached again in the next session, at its last size', () async {
    final (client, link) = await connected();
    link.emit({'t': 'presence', 'online': true});
    link.emit({'t': 'link', 'status': 'direct'});
    await settle();
    final attachSent = link.nextSent();
    final attaching = client.attach('main', 'terminal_3', columns: 80, rows: 24);
    final attach = await attachSent;
    link.emit({'t': 'res', 'id': attach['id'], 'ok': true, 'result': {'sub': 's1'}});
    final stream = await attaching;
    final events = StreamQueue(stream.events);

    // the bridge reconnected to the server: a new session, without the old subscriptions
    link.emit({'t': 'presence', 'online': true});
    link.emit({'t': 'link', 'status': 'securing'});
    expect((await events.next)['kind'], 'reconnecting');
    // resized meanwhile: kept for the new attach
    await client.resize(stream, 100, 30);
    // (renders for the old subscription are not passed on any more)
    link.emit({'t': 'stream', 'sub': 's1', 'kind': 'render', 'viewport': ['old']});
    final reattachSent = link.nextSentMany(2);
    link.emit({'t': 'link', 'status': 'relay'});
    // (the old subscription detached first, in case the bridge still has it)
    final [detach, reattach] = await reattachSent;
    expect(detach['method'], 'pane.detach');
    expect(detach['params'], {'sub': 's1'});
    expect(reattach['method'], 'pane.attach');
    expect(reattach['params'], {'session': 'main', 'pane': 'terminal_3', 'columns': 100, 'rows': 30});
    link.emit({'t': 'res', 'id': reattach['id'], 'ok': true, 'result': {'sub': 's9'}});
    expect((await events.next)['kind'], 'reattached');
    expect(stream.sub, 's9');
    link.emit({'t': 'stream', 'sub': 's9', 'kind': 'render', 'viewport': ['new'], 'initial': true});
    expect((await events.next)['viewport'], ['new']);

    // a bridge that forgot it (eg. restarted while the link stayed up): attached again too
    final resizeSent = link.nextSent();
    final resizing = client.resize(stream, 90, 30);
    final resize = await resizeSent;
    expect(resize['params']['sub'], 's9');
    final againSent = link.nextSentMany(2);
    link.emit({'t': 'res', 'id': resize['id'], 'ok': false, 'error': 'no such subscription'});
    await resizing;
    expect((await events.next)['kind'], 'reconnecting');
    final [detachAgain, again] = await againSent;
    expect(detachAgain['params'], {'sub': 's9'});
    expect(again['params']['columns'], 90);
    link.emit({'t': 'res', 'id': again['id'], 'ok': false, 'error': 'the pane is gone'});
    final closed = await events.next;
    expect(closed['kind'], 'closed');
    expect(closed['error'], 'the pane is gone');
    client.dispose();
  });

  test('forwarded ports go to the native client, and their status comes back', () async {
    final (client, link) = await connected();
    client.setForwards([
      PortForward(localPort: 3000, port: 3000),
      PortForward(localPort: 8081, host: '127.0.0.1', port: 8080),
      PortForward(localPort: 5173, port: 5173, enabled: false),
    ]);
    expect(link.forwards, [
      {'local_port': 3000, 'host': 'localhost', 'port': 3000},
      {'local_port': 8081, 'host': '127.0.0.1', 'port': 8080},
    ]);
    link.emit({
      't': 'forwards',
      'forwards': [
        {'local_port': 3000, 'host': 'localhost', 'port': 3000, 'listening': true, 'error': null, 'open': 2},
        {'local_port': 8081, 'host': '127.0.0.1', 'port': 8080, 'listening': false, 'error': 'cannot listen on port 8081'},
      ],
    });
    await settle();
    expect(client.forwardStatus(3000)!.open, 2);
    expect(client.forwardStatus(8081)!.error, 'cannot listen on port 8081');
    expect(client.forwardStatus(5173), isNull);
    final saved = PortForward.fromJson(PortForward(localPort: 3001, port: 3000, label: 'Vite').toJson());
    expect((saved.localPort, saved.port, saved.host, saved.label, saved.enabled), (3001, 3000, 'localhost', 'Vite', true));
    client.dispose();
  });

  test('a new tab is opened, and its panes come back', () async {
    final (client, link) = await connected();
    link.emit({'t': 'presence', 'online': true});
    link.emit({'t': 'link', 'status': 'direct'});
    await settle();
    final sent = link.nextSent();
    final opening = client.newTab('main', name: ' build ', cwd: '~/src');
    final request = await sent;
    expect(request['method'], 'zellij.new_tab');
    expect(request['params'], {'session': 'main', 'name': 'build', 'cwd': '~/src'});
    link.emit({
      't': 'res',
      'id': request['id'],
      'ok': true,
      'result': {
        'panes': [
          {'id': 'terminal_7', 'kind': 'terminal', 'title': 'pwsh', 'tab_name': 'build', 'tab_position': 2},
        ],
      },
    });
    final panes = await opening;
    expect(panes.single.id, 'terminal_7');
    client.dispose();
  });

  test('an AI agent is opened in a new tab, in a folder or not', () async {
    final (client, link) = await connected();
    link.emit({'t': 'presence', 'online': true});
    link.emit({'t': 'link', 'status': 'direct'});
    await settle();
    var sent = link.nextSent();
    final opening = client.newAgentTab('main', 'codex', cwd: ' ~/src ');
    var request = await sent;
    expect(request['method'], 'zellij.new_agent_tab');
    expect(request['params'], {'session': 'main', 'agent': 'codex', 'cwd': '~/src'});
    link.emit({
      't': 'res',
      'id': request['id'],
      'ok': true,
      'result': {
        'panes': [
          {'id': 'terminal_9', 'kind': 'terminal', 'title': 'codex', 'tab_name': 'Codex', 'tab_position': 3},
        ],
      },
    });
    expect((await opening).single.tabName, 'Codex');
    // (no folder: the focused pane's, on the computer)
    sent = link.nextSent();
    final again = client.newAgentTab('main', 'claude', cwd: '');
    request = await sent;
    expect(request['params'], {'session': 'main', 'agent': 'claude'});
    link.emit({'t': 'res', 'id': request['id'], 'ok': true, 'result': {'panes': []}});
    expect(await again, isEmpty);
    client.dispose();
  });

  test('files on the screen are found, and brought over a piece at a time', () async {
    final (client, link) = await connected();
    link.emit({'t': 'link', 'status': 'relay'});
    await settle();
    // the bridge answers what is asked of it, from a file of 150 000 bytes
    final content = List<int>.generate(150000, (i) => i % 251);
    final reads = <Map>[];
    final listening = link._sent.stream.listen((request) {
      final params = request['params'] as Map;
      switch (request['method']) {
        case 'file.find':
          expect(params['row'], 3);
          expect(params['column'], 7);
          link.emit({'t': 'res', 'id': request['id'], 'ok': true, 'result': {
            'files': [
              {'token': 't1', 'name': 'plot.png', 'path': '/src/plot.png', 'kind': 'image', 'size': content.length, 'under': true},
              {'token': 't2', 'name': 'x.bin', 'kind': 'binary', 'size': 3},
            ],
          }});
        case 'file.read':
          reads.add(params);
          final offset = params['offset'] as int;
          final end = (offset + (params['length'] as int)).clamp(0, content.length);
          link.emit({'t': 'res', 'id': request['id'], 'ok': true, 'result': {
            'data': base64.encode(content.sublist(offset, end)),
            'size': content.length,
            'eof': end == content.length,
          }});
      }
    });

    final files = await client.findFiles('main', 'terminal_1', row: 3, column: 7);
    // (kinds it does not know are left out)
    expect(files.single.name, 'plot.png');
    expect(files.single.under, isTrue);
    expect(files.single.kind, RemoteFileKind.image);

    final folder = await Directory.systemTemp.createTemp('zellij-test-');
    final into = File('${folder.path}/plot.png');
    final progress = <int>[];
    final read = await client.download(files.single, into, onProgress: (done, _) => progress.add(done));
    expect(read, content.length);
    expect(await into.readAsBytes(), content);
    // through the relay: small pieces, one at a time
    expect(reads.map((r) => r['offset']), [0, 65536, 131072]);
    expect(progress.last, content.length);

    // only as much as asked for
    final first = await client.download(files.single, into, limit: 1000);
    expect(first, 1000);
    expect(await into.length(), 1000);

    // cancelled: no more pieces
    await expectLater(client.download(files.single, into, cancelled: () => true), throwsA(isA<RequestError>()));
    await listening.cancel();
    await folder.delete(recursive: true);
    expect(formatBytes(512), '512 B');
    expect(formatBytes(1500), '1.5 KB');
    expect(formatBytes(12345678), '12 MB');
  });

  test('a followed transcript comes as it is written, and is followed again after a reconnect', () async {
    final (client, link) = await connected();
    link.emit({'t': 'link', 'status': 'direct'});
    await settle();
    final sent = link.nextSent();
    final following = client.follow('s1', after: 100, everything: true);
    final request = await sent;
    expect(request['method'], 'session.follow');
    expect(request['params'], {'id': 's1', 'after': 100, 'everything': true});
    link.emit({'t': 'res', 'id': request['id'], 'ok': true, 'result': {'sub': 's5'}});
    final follow = await following;
    final events = <Map<String, dynamic>>[];
    follow.events.listen(events.add);

    link.emit({'t': 'stream', 'sub': 's5', 'kind': 'transcript', 'messages': [{'id': 'a', 'role': 'assistant', 'text': 'hi'}], 'start': 100, 'end': 180, 'size': 180});
    await settle();
    expect(events.single['kind'], 'transcript');
    expect(follow.end, 180);

    // the link drops and comes back: followed again from where it was
    link.emit({'t': 'link', 'status': 'connecting'});
    await settle();
    expect(events.last['kind'], 'reconnecting');
    final again = link.nextSentMany(2);
    link.emit({'t': 'link', 'status': 'relay'});
    final [detach, refollow] = await again;
    expect(detach['method'], 'pane.detach');
    expect(refollow['method'], 'session.follow');
    expect(refollow['params']['after'], 180);
    link.emit({'t': 'res', 'id': refollow['id'], 'ok': true, 'result': {'sub': 's9'}});
    await settle();
    expect(follow.sub, 's9');
    expect(events.last['kind'], 'reattached');

    // a reset ends it
    link.emit({'t': 'stream', 'sub': 's9', 'kind': 'reset'});
    await settle();
    expect(events.map((e) => e['kind']), containsAllInOrder(['reset', 'closed']));
  });

  test('requests wait for the link to be up', () async {
    final (client, _) = await connected();
    await expectLater(client.deleteTask('1'), throwsA(isA<RequestError>()));
    client.dispose();
  });

  test('pairing links and servers are read', () {
    final link = parsePairingLink('zellij-remote://pair?server=https%3A%2F%2Fexample.com%3A8443&code=ABCDEFGHJKMNPQRSTVWXYZ23');
    expect(link?.server, 'https://example.com:8443');
    expect(link?.code, 'ABCDEFGHJKMNPQRSTVWXYZ23');
    expect(parsePairingLink('https://example.com'), isNull);
    expect(normalizeServer(' example.com/ '), 'https://example.com');
    expect(pairing.hostName, 'desk');
  });
}
