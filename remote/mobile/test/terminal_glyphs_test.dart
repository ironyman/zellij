// The terminal draws the characters meant to fill their cell as shapes (packages/xterm,
// cell_glyphs.dart), and shrinks glyphs wider than their cells.

import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:xterm/src/ui/cell_glyphs.dart';
import 'package:xterm/xterm.dart';

/// Draws [codePoint] in a [width] by [height] cell, white on transparent, and returns the alpha
/// of each pixel, row by row.
Future<List<List<int>>> drawCell(int codePoint, {int width = 10, int height = 24}) async {
  final recorder = ui.PictureRecorder();
  final canvas = Canvas(recorder);
  final drawn = paintCellGlyph(
    canvas,
    Rect.fromLTWH(0, 0, width.toDouble(), height.toDouble()),
    codePoint,
    const Color(0xFFFFFFFF),
  );
  expect(drawn, isTrue, reason: 'U+${codePoint.toRadixString(16)} is drawn as a shape');
  final image = await recorder.endRecording().toImage(width, height);
  final bytes = (await image.toByteData(format: ui.ImageByteFormat.rawRgba))!;
  return [
    for (var y = 0; y < height; y++)
      [for (var x = 0; x < width; x++) bytes.getUint8((y * width + x) * 4 + 3)],
  ];
}

void main() {
  test('cell-filling characters are recognised by range, not one by one', () {
    for (final c in [0x2500, 0x2557, 0x256D, 0x2573, 0x2580, 0x2588, 0x259F, 0x2800, 0x28FF, 0xE0B0, 0xE0BF, 0x1FB00, 0x1FB3B, 0x1FB70, 0x1FB8B]) {
      expect(isCellGlyph(c), isTrue, reason: 'U+${c.toRadixString(16)}');
    }
    for (final c in [0x41, 0x23F5, 0x23FA, 0x2731, 0x1F916, 0xE0A0, 0x1FB3C, 0x1FB80]) {
      expect(isCellGlyph(c), isFalse, reason: 'U+${c.toRadixString(16)}');
    }
  });

  testWidgets('a full block fills its whole cell, with no gap at any edge', (tester) async {
    final pixels = await tester.runAsync(() => drawCell(0x2588));
    for (final row in pixels!) {
      expect(row.every((a) => a == 255), isTrue);
    }
  });

  testWidgets('the halves and quadrants of a cell meet exactly', (tester) async {
    // ▀ fills the top 12 rows, ▄ the bottom 12, ▌ the left 5 columns, ▐ the right 5
    final upper = (await tester.runAsync(() => drawCell(0x2580)))!;
    final lower = (await tester.runAsync(() => drawCell(0x2584)))!;
    final left = (await tester.runAsync(() => drawCell(0x258C)))!;
    final right = (await tester.runAsync(() => drawCell(0x2590)))!;
    for (var y = 0; y < 24; y++) {
      for (var x = 0; x < 10; x++) {
        expect(upper[y][x] + lower[y][x], 255, reason: 'upper and lower half at $x,$y');
        expect(left[y][x] + right[y][x], 255, reason: 'left and right half at $x,$y');
      }
    }
    // ▛ is everything but the lower right quadrant
    final quadrants = (await tester.runAsync(() => drawCell(0x259B)))!;
    expect(quadrants[23][9], 0);
    expect(quadrants[0][0], 255);
    expect(quadrants[0][9], 255);
    expect(quadrants[23][0], 255);
  });

  testWidgets('box drawing lines reach the edges of their cell', (tester) async {
    // ─ runs from the left edge to the right one, │ from the top to the bottom
    final horizontal = (await tester.runAsync(() => drawCell(0x2500)))!;
    expect(horizontal.any((row) => row.first == 255 && row.last == 255), isTrue);
    final vertical = (await tester.runAsync(() => drawCell(0x2502)))!;
    for (var x = 0; x < 10; x++) {
      if (vertical.first[x] == 255) {
        expect(vertical.last[x], 255);
        return;
      }
    }
    fail('no column of │ reaches the top');
  });

  testWidgets('the terminal draws block characters edge to edge, with line spacing', (tester) async {
    final terminal = Terminal();
    // two rows of full blocks
    terminal.write('██\r\n██\r\n');
    await tester.pumpWidget(
      MaterialApp(
        home: RepaintBoundary(
          key: const ValueKey('screen'),
          child: SizedBox(
            width: 200,
            height: 200,
            child: TerminalView(
              terminal,
              textStyle: const TerminalStyle(fontSize: 14, height: 1.4),
              theme: TerminalThemes.defaultTheme,
            ),
          ),
        ),
      ),
    );
    await tester.pump();
    final boundary = tester.renderObject<RenderRepaintBoundary>(find.byKey(const ValueKey('screen')));
    final image = (await tester.runAsync(() => boundary.toImage()))!;
    final bytes = (await tester.runAsync(() => image.toByteData(format: ui.ImageByteFormat.rawRgba)))!;
    int red(int x, int y) => bytes.getUint8((y * image.width + x) * 4);
    // a column through the first block, down both rows: lit all the way, with no dark row
    // between them where the line spacing is
    final top = List.generate(image.height, (y) => red(2, y)).indexWhere((v) => v > 128);
    expect(top, greaterThanOrEqualTo(0));
    final lit = List.generate(image.height, (y) => red(2, y) > 128);
    final end = lit.indexWhere((v) => !v, top);
    // two rows of 14 * 1.4 = 19.6 pixels
    expect(end - top, greaterThanOrEqualTo(38));
  });
}
