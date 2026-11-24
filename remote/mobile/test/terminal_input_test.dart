import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:xterm/xterm.dart';
import 'package:zellij_remote/terminal/terminal_input.dart';

void main() {
  late StringBuffer sent;
  late TerminalInput input;

  setUp(() {
    sent = StringBuffer();
    final terminal = Terminal()..onOutput = sent.write;
    input = TerminalInput(terminal: terminal, focusNode: FocusNode());
  });

  // what the keyboard puts in the field (which starts with two spaces), the cursor at the end
  void field(String text, {int? cursor, TextRange composing = TextRange.empty}) {
    final value = '  $text';
    input.updateEditingValue(TextEditingValue(
      text: value,
      selection: TextSelection.collapsed(offset: cursor == null ? value.length : cursor + 2),
      composing: composing,
    ));
  }

  test('typing is sent as typed', () {
    field('l');
    field('ls');
    field('ls ');
    expect(sent.toString(), 'ls ');
  });

  test('an autocorrection is sent as backspaces and the corrected word', () {
    field('teh', composing: const TextRange(start: 2, end: 5));
    field('the ');
    expect(sent.toString(), 'teh\x7f\x7fhe ');
  });

  test('voice typing revising what it heard', () {
    field('get', composing: const TextRange(start: 2, end: 5));
    field('git stat', composing: const TextRange(start: 2, end: 10));
    field('git status');
    expect(sent.toString(), 'get\x7f\x7fit status');
  });

  test('a backspace with nothing typed is still sent', () {
    field('');
    input.updateEditingValue(const TextEditingValue(text: ' ', selection: TextSelection.collapsed(offset: 1)));
    expect(sent.toString(), '\x7f');
    expect(input.currentTextEditingValue!.text, '  ');
  });

  test('a line break is Enter, and starts the field afresh', () {
    field('ls');
    field('ls\n');
    expect(sent.toString(), 'ls\r');
    expect(input.currentTextEditingValue!.text, '  ');
  });

  test('moving the cursor in the field moves it on the line', () {
    field('cat');
    field('cat', cursor: 1);
    field('cbat', cursor: 2);
    expect(sent.toString(), 'cat\x1b[D\x1b[Db');
  });
}
