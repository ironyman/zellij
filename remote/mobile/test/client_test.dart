import 'dart:async';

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
  bool closed = false;

  void emit(Map<String, dynamic> event) => _events.add(event);
  Future<Map<String, dynamic>> nextSent() => _sent.stream.first;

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
    client.reconnect();
    expect(link.retries, 1);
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
    expect((await events.next)['kind'], 'closed');
    client.dispose();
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
