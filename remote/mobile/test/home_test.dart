import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:zellij_remote/api/client.dart';
import 'package:zellij_remote/app_settings.dart';
import 'package:zellij_remote/chrome.dart';
import 'package:zellij_remote/notifications.dart';
import 'package:zellij_remote/screens/computers.dart';
import 'package:zellij_remote/screens/home_screen.dart';

import 'client_test.dart' show FakeLink, pairing;

/// The home screen, connected (through a fake link) to a computer with three Claude sessions,
/// one of them waiting for an answer to a permission prompt.
Future<RemoteClient> _home(WidgetTester tester) async {
  tester.view.physicalSize = const Size(412, 915) * 2.625;
  tester.view.devicePixelRatio = 2.625;
  addTearDown(tester.view.reset);
  final link = FakeLink();
  final client = RemoteClient(pairing, connect: (_) async => link);
  await tester.runAsync(client.start);
  link.emit({'t': 'presence', 'online': true});
  link.emit({'t': 'link', 'status': 'direct'});
  link.emit({
    't': 'state',
    'state': {
      'host': {'name': 'desk'},
      'tasks': [],
      'sessions': [
        {'id': 's1', 'cwd': '/src/app', 'state': 'idle', 'zellij_session': 'main', 'pane': 1, 'title': 'Fix the login bug', 'updated': 1791969300},
        {
          'id': 's2',
          'cwd': '/src/web',
          'state': 'needs_input',
          'zellij_session': 'main',
          'pane': 2,
          'title': 'Write the release notes',
          'activity': 'Claude needs your permission to use Bash',
          'updated': 1791969400,
        },
        {'id': 's3', 'cwd': '/src/old', 'state': 'ended', 'title': 'An old one', 'updated': 1791960000},
      ],
    },
  });
  await tester.runAsync(() => Future.delayed(Duration.zero));
  final computers = ComputerActions(switchTo: (_) async {}, pairAnother: () {}, unpair: (_) async {});
  await tester.pumpWidget(MaterialApp(
    theme: ThemeData(colorSchemeSeed: const Color(0xFF2E8B57), brightness: Brightness.dark, useMaterial3: true),
    home: HomeScreen(client: client, notifications: Notifications(), computers: computers),
  ));
  await tester.pump();
  return client;
}

void main() {
  test('the tabs come in the order saved, the unknown left out and the missing added', () {
    expect(HomeTab.ordered(['zellij', 'nope', 'chat', 'zellij']),
        [HomeTab.zellij, HomeTab.chat, HomeTab.tasks, HomeTab.sessions, HomeTab.activity]);
    expect(HomeTab.ordered([]), HomeTab.values);
  });

  testWidgets('the chat opens on the session waiting for an answer, with its answers at the end', (tester) async {
    final client = await _home(tester);
    // the title at the top is the conversation's
    expect(find.text('Write the release notes'), findsOneWidget);
    // the permission prompt's answers, in dashed boxes, at the end of the conversation
    expect(find.text('Claude needs your permission to use Bash'), findsOneWidget);
    expect(find.widgetWithText(DashedBox, 'Yes'), findsOneWidget);
    expect(find.widgetWithText(DashedBox, 'No (Esc)'), findsOneWidget);
    // the chat bar, with the microphone (nothing typed)
    expect(find.byTooltip('Speak'), findsOneWidget);
    expect(find.byTooltip('More'), findsOneWidget);
    await tester.enterText(find.byType(TextField), 'hello');
    await tester.pump();
    expect(find.byTooltip('Send'), findsOneWidget);
    expect(find.byTooltip('Speak'), findsNothing);
    // the tabs' icons at the bottom
    for (final tab in HomeTab.values) {
      expect(find.byTooltip(tab.label), findsOneWidget);
    }
    client.dispose();
  });

  testWidgets('the sidebar has the tabs, then the conversations; picking one shows it', (tester) async {
    AppSettings.instance.tabOrder = [];
    final client = await _home(tester);
    await tester.tap(find.byTooltip('Menu'));
    await tester.pumpAndSettle();
    final drawer = find.byType(Drawer);
    expect(find.descendant(of: drawer, matching: find.text('TABS')), findsOneWidget);
    expect(find.descendant(of: drawer, matching: find.text('CONVERSATIONS')), findsOneWidget);
    for (final tab in HomeTab.values) {
      expect(find.descendant(of: drawer, matching: find.text(tab.label)), findsOneWidget);
    }
    // the live ones, the ended folded away
    expect(find.descendant(of: drawer, matching: find.text('Fix the login bug')), findsOneWidget);
    expect(find.descendant(of: drawer, matching: find.text('An old one')), findsNothing);
    expect(find.descendant(of: drawer, matching: find.text('Ended (1)')), findsOneWidget);
    // searched, the ended too
    await tester.enterText(find.descendant(of: drawer, matching: find.byType(TextField)), 'old');
    await tester.pump();
    expect(find.descendant(of: drawer, matching: find.text('An old one')), findsOneWidget);
    expect(find.descendant(of: drawer, matching: find.text('Fix the login bug')), findsNothing);
    await tester.enterText(find.descendant(of: drawer, matching: find.byType(TextField)), '');
    await tester.pump();
    await tester.tap(find.descendant(of: drawer, matching: find.text('Fix the login bug')));
    await tester.pumpAndSettle();
    expect(find.byType(Drawer), findsNothing);
    expect(find.text('Fix the login bug'), findsOneWidget);
    // (no answers waited for in this one; the other one's wait is a dot on the menu button)
    expect(find.byType(DashedBox), findsNothing);
    client.dispose();
  });

  testWidgets('a long press reorders the tabs, in the bottom bar too, and it is kept', (tester) async {
    AppSettings.instance.tabOrder = [];
    final client = await _home(tester);
    await tester.tap(find.byTooltip('Menu'));
    await tester.pumpAndSettle();
    final drawer = find.byType(Drawer);
    final activity = find.descendant(of: drawer, matching: find.text('Activity'));
    final chat = find.descendant(of: drawer, matching: find.text('Chat'));
    final distance = tester.getCenter(activity).dy - tester.getTopLeft(chat).dy + 10;
    final gesture = await tester.startGesture(tester.getCenter(activity));
    await tester.pump(kLongPressTimeout + const Duration(milliseconds: 100));
    for (var i = 0; i < 10; i++) {
      await gesture.moveBy(Offset(0, -distance / 10));
      await tester.pump(const Duration(milliseconds: 50));
    }
    await gesture.up();
    await tester.pumpAndSettle();
    expect(AppSettings.instance.tabOrder.first, 'activity');
    final icons = [for (final tab in HomeTab.values) (tab, tester.getCenter(find.byTooltip(tab.label)).dx)]
      ..sort((a, b) => a.$2.compareTo(b.$2));
    expect(icons.first.$1, HomeTab.activity);
    AppSettings.instance.tabOrder = [];
    client.dispose();
  });
}
