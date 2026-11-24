import 'package:flutter/painting.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:zellij_remote/api/models.dart';
import 'package:zellij_remote/chat/markdown.dart';

void main() {
  test('a transcript piece is read, files and all', () {
    final piece = TranscriptPiece.fromJson({
      'messages': [
        {'id': 'u1', 'role': 'user', 'text': 'fix it', 'time': '2026-11-24T02:44:42.302Z'},
        {
          'id': 'a1',
          'role': 'assistant',
          'text': 'Done: see `out/plot.png`.',
          'files': [
            {'token': 't', 'name': 'plot.png', 'path': '/w/out/plot.png', 'kind': 'image', 'size': 10},
          ],
        },
        {'id': 'a2', 'role': 'tool', 'text': 'Bash(ls)', 'tool': 'Bash', 'tool_id': 't1', 'detail': '{"command": "ls"}', 'offset': 40},
        {
          'id': 'r1',
          'role': 'result',
          'text': 'a\nb',
          'tool_id': 't1',
          'cut': 9000,
          'error': true,
          'agent': 'abc',
          'diff': '@@ -1 +1 @@\n-a\n+b\n',
          'images': [{'media_type': 'image/png', 'size': 400}],
        },
        {'id': 'th', 'role': 'thinking', 'text': ''},
        {'id': 'x', 'role': 'mystery', 'text': 'not shown'},
      ],
      'start': 10,
      'end': 99,
      'size': 120,
      'more': true,
    });
    expect(piece.messages.map((m) => m.role),
        [ChatRole.user, ChatRole.assistant, ChatRole.tool, ChatRole.result, ChatRole.thinking]);
    final result = piece.messages[3];
    expect((result.toolId, result.cut, result.error, result.agent), ('t1', 9000, true, 'abc'));
    expect(result.diff, startsWith('@@'));
    expect(result.images.single.bytes, 300);
    expect(piece.messages[2].offset, 40);
    expect(piece.messages[2].detail, contains('ls'));
    expect(piece.messages[0].time, DateTime.utc(2026, 11, 24, 2, 44, 42, 302).toLocal());
    expect(piece.messages[1].files.single.name, 'plot.png');
    expect(piece.messages[2].tool, 'Bash');
    expect((piece.start, piece.end, piece.size, piece.more), (10, 99, 120, true));
  });

  test('markdown blocks', () {
    final blocks = parseMarkdown('# Title\n\nSome *text*\nand more.\n\n- one\n  goes on\n2. two\n\n'
        '```rust\nfn main() {}\n```\n> quoted\n| a | bb |\n|---|---|\n| ccc | d |');
    expect(blocks.map((b) => b.runtimeType.toString()),
        ['MdHeading', 'MdParagraph', 'MdItem', 'MdItem', 'MdCode', 'MdQuote', 'MdCode']);
    expect((blocks[0] as MdHeading).level, 1);
    expect((blocks[1] as MdParagraph).text, 'Some *text*\nand more.');
    expect((blocks[2] as MdItem).text, 'one goes on');
    expect((blocks[3] as MdItem).marker, '2.');
    expect((blocks[4] as MdCode).text, 'fn main() {}');
    expect((blocks[4] as MdCode).language, 'rust');
    expect((blocks[6] as MdCode).text, 'a    bb\nccc  d');
  });

  test('inline markdown', () {
    const code = TextStyle(fontFamily: 'monospace');
    final spans = inlineSpans('run `cargo test` **now**, see [docs](https://x.y)', code);
    final texts = [
      for (final span in spans)
        span is TextSpan ? (span.text ?? span.children!.map((c) => (c as TextSpan).text).join()) : '',
    ];
    expect(texts, ['run ', 'cargo test', ' ', 'now', ', see ', 'docs']);
    expect((spans[1] as TextSpan).style, code);
  });
}
