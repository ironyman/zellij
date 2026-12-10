// Claude's answers are Markdown: the parts it uses, rendered simply - paragraphs, headings,
// lists, quotes, fenced code blocks and tables (kept monospace), and inline code, bold, italics
// and links (their text).

import 'package:flutter/material.dart';

import '../terminal/terminal_look.dart';

/// A block of a Markdown text.
sealed class MdBlock {}

class MdParagraph extends MdBlock {
  MdParagraph(this.text);
  final String text;
}

class MdHeading extends MdBlock {
  MdHeading(this.level, this.text);
  final int level;
  final String text;
}

class MdItem extends MdBlock {
  MdItem(this.marker, this.text, this.indent);

  /// `•`, or the number (`3.`).
  final String marker;
  final String text;
  final int indent;
}

class MdQuote extends MdBlock {
  MdQuote(this.text);
  final String text;
}

/// A fenced code block, or a table (both kept as they are, monospace).
class MdCode extends MdBlock {
  MdCode(this.text, {this.language = ''});
  final String text;
  final String language;
}

final _heading = RegExp(r'^(#{1,6})\s+(.*)$');
final _bullet = RegExp(r'^(\s*)[-*+]\s+(.*)$');
final _numbered = RegExp(r'^(\s*)(\d+)[.)]\s+(.*)$');
final _rule = RegExp(r'^\s*([-*_])(\s*\1){2,}\s*$');

List<MdBlock> parseMarkdown(String text) {
  final blocks = <MdBlock>[];
  final lines = text.replaceAll('\r\n', '\n').split('\n');
  final paragraph = <String>[];
  void flush() {
    if (paragraph.isNotEmpty) blocks.add(MdParagraph(paragraph.join('\n')));
    paragraph.clear();
  }

  for (var i = 0; i < lines.length; i++) {
    final line = lines[i];
    final trimmed = line.trimLeft();
    if (trimmed.startsWith('```') || trimmed.startsWith('~~~')) {
      flush();
      final fence = trimmed.substring(0, 3);
      final language = trimmed.substring(3).trim();
      final code = <String>[];
      for (i++; i < lines.length && !lines[i].trimLeft().startsWith(fence); i++) {
        code.add(lines[i]);
      }
      blocks.add(MdCode(code.join('\n'), language: language));
      continue;
    }
    if (trimmed.startsWith('|')) {
      flush();
      final table = <String>[];
      for (; i < lines.length && lines[i].trimLeft().startsWith('|'); i++) {
        // (the line under the header, `|---|---|`, says nothing once monospace)
        if (!RegExp(r'^\s*\|[\s:|-]+\|\s*$').hasMatch(lines[i])) table.add(lines[i].trim());
      }
      i--;
      blocks.add(MdCode(_alignTable(table)));
      continue;
    }
    if (trimmed.isEmpty || _rule.hasMatch(line)) {
      flush();
      continue;
    }
    if (_heading.firstMatch(line) case final m?) {
      flush();
      blocks.add(MdHeading(m.group(1)!.length, m.group(2)!.trim()));
      continue;
    }
    if (_bullet.firstMatch(line) case final m?) {
      flush();
      blocks.add(MdItem('•', m.group(2)!, m.group(1)!.length ~/ 2));
      continue;
    }
    if (_numbered.firstMatch(line) case final m?) {
      flush();
      blocks.add(MdItem('${m.group(2)}.', m.group(3)!, m.group(1)!.length ~/ 2));
      continue;
    }
    if (trimmed.startsWith('>')) {
      flush();
      final quote = <String>[];
      for (; i < lines.length && lines[i].trimLeft().startsWith('>'); i++) {
        quote.add(lines[i].trimLeft().substring(1).trimLeft());
      }
      i--;
      blocks.add(MdQuote(quote.join('\n')));
      continue;
    }
    // (a list item's next line goes on with it)
    if (paragraph.isEmpty && blocks.isNotEmpty && blocks.last is MdItem && line.startsWith('  ')) {
      final item = blocks.removeLast() as MdItem;
      blocks.add(MdItem(item.marker, '${item.text} $trimmed', item.indent));
      continue;
    }
    paragraph.add(line);
  }
  flush();
  return blocks;
}

/// A table's columns lined up.
String _alignTable(List<String> rows) {
  final cells = [
    for (final row in rows)
      row.replaceFirst(RegExp(r'^\|'), '').replaceFirst(RegExp(r'\|$'), '').split('|').map((c) => c.trim()).toList(),
  ];
  final columns = cells.fold(0, (n, row) => row.length > n ? row.length : n);
  final widths = List.filled(columns, 0);
  for (final row in cells) {
    for (var c = 0; c < row.length; c++) {
      if (row[c].length > widths[c]) widths[c] = row[c].length;
    }
  }
  return cells.map((row) => [for (var c = 0; c < row.length; c++) row[c].padRight(widths[c])].join('  ').trimRight()).join('\n');
}

final _inline = RegExp(r'`([^`]+)`|\*\*(.+?)\*\*|__(.+?)__|(?<![\w*])\*(?!\s)(.+?)(?<!\s)\*(?![\w*])|\[([^\]]+)\]\(([^)\s]+)\)');

/// Inline Markdown as spans: `code`, **bold**, *italics*, [links](...) (their text).
List<InlineSpan> inlineSpans(String text, TextStyle code) {
  final spans = <InlineSpan>[];
  var at = 0;
  for (final m in _inline.allMatches(text)) {
    if (m.start > at) spans.add(TextSpan(text: text.substring(at, m.start)));
    if (m.group(1) != null) {
      spans.add(TextSpan(text: m.group(1), style: code));
    } else if (m.group(2) != null || m.group(3) != null) {
      spans.add(TextSpan(
          children: inlineSpans(m.group(2) ?? m.group(3)!, code), style: const TextStyle(fontWeight: FontWeight.w700)));
    } else if (m.group(4) != null) {
      spans.add(TextSpan(children: inlineSpans(m.group(4)!, code), style: const TextStyle(fontStyle: FontStyle.italic)));
    } else {
      spans.add(TextSpan(text: m.group(5), style: const TextStyle(decoration: TextDecoration.underline)));
    }
    at = m.end;
  }
  if (at < text.length) spans.add(TextSpan(text: text.substring(at)));
  return spans;
}

/// A Markdown text, rendered.
class MarkdownText extends StatelessWidget {
  const MarkdownText(this.text, {super.key, this.style});

  final String text;
  final TextStyle? style;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    final base = style ?? theme.textTheme.bodyMedium!;
    final mono = base.copyWith(fontFamily: 'monospace', fontFamilyFallback: TerminalFonts.fallback, fontSize: (base.fontSize ?? 14) * 0.92);
    final code = mono.copyWith(backgroundColor: colors.surfaceContainerHighest);
    Widget rich(String text, [TextStyle? style]) => Text.rich(TextSpan(children: inlineSpans(text, code), style: style ?? base));

    final children = <Widget>[];
    for (final block in parseMarkdown(text)) {
      children.add(switch (block) {
        MdParagraph(:final text) => rich(text),
        MdHeading(:final level, :final text) => Padding(
            padding: const EdgeInsets.only(top: 4),
            child: rich(text, base.copyWith(fontWeight: FontWeight.w700, fontSize: (base.fontSize ?? 14) * (level <= 2 ? 1.2 : 1.05))),
          ),
        MdItem(:final marker, :final text, :final indent) => Padding(
            padding: EdgeInsets.only(left: 4.0 + indent * 16),
            child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
              SizedBox(width: marker == '•' ? 14 : 22, child: Text(marker, style: base)),
              Expanded(child: rich(text)),
            ]),
          ),
        MdQuote(:final text) => Container(
            padding: const EdgeInsets.only(left: 10),
            decoration: BoxDecoration(border: Border(left: BorderSide(color: colors.outlineVariant, width: 3))),
            child: rich(text, base.copyWith(color: colors.onSurfaceVariant)),
          ),
        MdCode(:final text) => Container(
            width: double.infinity,
            padding: const EdgeInsets.all(10),
            decoration: BoxDecoration(
              color: colors.surfaceContainerHighest,
              borderRadius: BorderRadius.circular(8),
            ),
            child: SingleChildScrollView(scrollDirection: Axis.horizontal, child: Text(text, style: mono)),
          ),
      });
    }
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        for (var i = 0; i < children.length; i++) ...[
          if (i > 0) const SizedBox(height: 8),
          children[i],
        ],
      ],
    );
  }
}
