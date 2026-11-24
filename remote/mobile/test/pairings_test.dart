import 'dart:convert';

import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:zellij_remote/api/pairing.dart';

Map<String, dynamic> native(String device, String host, {String name = 'pc'}) => {
      'server': 'https://example.test',
      'token': 'token-$device',
      'device_id': device,
      'host_id': host,
      'host_name': name,
      'host_public': 'pub',
      'device_secret': 'secret',
    };

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final pairings = Pairings.instance;

  test('the one pairing from before is kept, as the active one', () async {
    FlutterSecureStorage.setMockInitialValues({'pairing.v2': jsonEncode(native('d1', 'h1'))});
    await pairings.load();
    expect(pairings.all.map((p) => p.id), ['d1']);
    expect(pairings.active?.hostId, 'h1');
  });

  test('pairing another computer connects to it; pairing one again replaces it', () async {
    FlutterSecureStorage.setMockInitialValues({});
    await pairings.load();
    await pairings.add(Pairing(native('d1', 'h1')));
    await pairings.add(Pairing(native('d2', 'h2', name: 'laptop')));
    expect(pairings.all.map((p) => p.id), ['d1', 'd2']);
    expect(pairings.active?.id, 'd2');

    await pairings.setActive(pairings.all.first);
    await pairings.add(Pairing(native('d3', 'h2', name: 'laptop')));
    expect(pairings.all.map((p) => p.id), ['d1', 'd3']);
    expect(pairings.active?.id, 'd3');
    expect(pairings.byHost('h2')?.id, 'd3');

    // and kept
    await pairings.load();
    expect(pairings.all.map((p) => p.id), ['d1', 'd3']);
    expect(pairings.active?.id, 'd3');
  });

  test('unpairing the one connected to falls back to another', () async {
    FlutterSecureStorage.setMockInitialValues({});
    await pairings.load();
    await pairings.add(Pairing(native('d1', 'h1')));
    await pairings.add(Pairing(native('d2', 'h2')));
    await pairings.remove(pairings.active!);
    expect(pairings.active?.id, 'd1');
    await pairings.remove(pairings.active!);
    expect(pairings.active, isNull);
  });
}
