import 'package:flutter/material.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:zellij_remote/screens/terminal_settings_screen.dart';
import 'package:zellij_remote/terminal/extra_keys.dart';
import 'package:zellij_remote/terminal/view_settings.dart';

void main() {
  setUp(() {
    FlutterSecureStorage.setMockInitialValues({});
    ViewSettings.instance.update((s) {
      s.keyGroups = defaultGroups;
      s.keyRows = 2;
      s.groupsPerRow = 2;
    });
  });

  Future<void> open(WidgetTester tester) async {
    tester.view.physicalSize = const Size(1080, 4000);
    tester.view.devicePixelRatio = 2.5;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(const MaterialApp(home: TerminalSettingsScreen()));
    await tester.pumpAndSettle();
  }

  testWidgets('a group dragged by its handle moves', (tester) async {
    await open(tester);
    final handles = find.byIcon(Icons.drag_handle);
    expect(handles, findsNWidgets(defaultGroups.length));
    // the F keys (last) dragged above the first group
    final from = tester.getCenter(handles.last);
    final to = tester.getCenter(handles.first);
    final gesture = await tester.startGesture(from);
    await tester.pump(const Duration(milliseconds: 100));
    for (var i = 1; i <= 20; i++) {
      await gesture.moveTo(Offset.lerp(from, to - const Offset(0, 30), i / 20)!);
      await tester.pump(const Duration(milliseconds: 16));
    }
    await gesture.up();
    await tester.pumpAndSettle();
    expect(ViewSettings.instance.keyGroups.first.keys.first.key, keyById['f1']);
    expect(ViewSettings.instance.keyGroups.length, defaultGroups.length);
    // (and the list shows it: F1 is now above ESC)
    Finder inList(String label) => find.descendant(of: find.byType(ReorderableListView), matching: find.text(label));
    expect(tester.getTopLeft(inList('F1')).dy, lessThan(tester.getTopLeft(inList('ESC')).dy));
  });

  testWidgets('a new group gets the keys tapped', (tester) async {
    await open(tester);
    await tester.tap(find.text('Add a group'));
    await tester.pumpAndSettle();
    for (final label in ['F5', 'F6']) {
      await tester.tap(find.widgetWithText(ActionChip, label));
      await tester.pump();
    }
    final groups = ViewSettings.instance.keyGroups;
    expect(groups.length, defaultGroups.length + 1);
    expect([for (final slot in groups.last.keys) slot.key.id], ['f5', 'f6']);
  });

  testWidgets('one row of three groups shows twelve keys first', (tester) async {
    ViewSettings.instance.update((s) {
      s.keyRows = 1;
      s.groupsPerRow = 3;
    });
    await open(tester);
    expect(find.text('Page 1 of 2: swipe the bar for the others, and the line to type.'), findsOneWidget);
  });
}
