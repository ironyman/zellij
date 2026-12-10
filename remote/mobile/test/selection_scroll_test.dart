import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:zellij_remote/chat/markdown.dart';
import 'package:zellij_remote/widgets.dart';

/// Selects text by touch in a SelectionArea around a lazy, upside-down list (as the chat's),
/// flings it so the selected item is disposed, and returns the errors thrown on the way.
Future<List<Object>> _selectAndFling(WidgetTester tester, SelectableRegionContextMenuBuilder? menu) async {
  SelectedContent? selected;
  await tester.pumpWidget(MaterialApp(
    home: Scaffold(
      body: SelectionArea(
        contextMenuBuilder: menu ?? (context, region) => AdaptiveTextSelectionToolbar.selectableRegion(selectableRegionState: region),
        onSelectionChanged: (s) => selected = s,
        child: ListView.builder(
          reverse: true,
          padding: const EdgeInsets.all(12),
          itemCount: 300,
          itemBuilder: (_, i) => Padding(
            padding: const EdgeInsets.all(10),
            child: MarkdownText('Message $i: some **bold** and `code` here\n\n- an item\n\n```\nlet x = $i;\n```'),
          ),
        ),
      ),
    ),
  ));
  final gesture = await tester.startGesture(tester.getCenter(find.textContaining('Message 2:').first));
  // (the long press timer starts on the first frame)
  await tester.pump(const Duration(milliseconds: 100));
  await tester.pump(const Duration(milliseconds: 600));
  for (var s = 0; s < 10; s++) {
    await gesture.moveBy(const Offset(0, -30));
    await tester.pump();
  }
  await gesture.up();
  await tester.pumpAndSettle();
  expect(selected?.plainText, isNotEmpty);
  expect(find.text('Copy'), findsOneWidget);

  final errors = <Object>[];
  for (var round = 0; round < 4; round++) {
    await tester.fling(find.byType(ListView), Offset(0, round.isEven ? 3000 : -3000), 8000);
    for (var f = 0; f < 60; f++) {
      await tester.pump(const Duration(milliseconds: 16));
      final e = tester.takeException();
      if (e != null) errors.add(e);
    }
  }
  await tester.pumpAndSettle();
  return errors;
}

void main() {
  testWidgets("Flutter's default selection menu fails once the selection scrolls away", (tester) async {
    // (if this stops failing, Flutter fixed it and lazyListSelectionMenu can go)
    expect(await _selectAndFling(tester, null), isNotEmpty);
  });

  testWidgets('lazyListSelectionMenu hides instead', (tester) async {
    expect(await _selectAndFling(tester, lazyListSelectionMenu), isEmpty);
  });
}
