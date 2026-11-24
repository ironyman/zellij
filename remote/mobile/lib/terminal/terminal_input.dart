// The on-screen keyboard, typing into a terminal.
//
// xterm's own input empties the keyboard's text field after every key, so the keyboard never
// has a word to correct, and voice typing has nowhere to put what it hears. Here the field keeps
// what was typed since the last Enter (or the last key sent some other way), and every change
// the keyboard makes to it is sent as the keys that make the same change on the terminal's line:
// backspaces for what it took away, then what it put in, with arrows where the cursor moved. So
// autocorrect, suggestions and voice typing work as they do in any text field.

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:xterm/xterm.dart';

class TerminalInput with TextInputClient {
  TerminalInput({required this.terminal, required this.focusNode}) {
    focusNode.addListener(_onFocusChange);
  }

  final Terminal terminal;

  /// The terminal view's (hardware keys arrive there).
  final FocusNode focusNode;

  /// Autocorrect, suggestions and voice typing; off, a plain keyboard (which some keyboards
  /// show without a microphone).
  bool suggestions = true;

  TextInputConnection? _connection;

  /// Something in the field, ahead of what is typed: a backspace with nothing typed changes it,
  /// so the keyboard does not swallow it (some send no key for a backspace in an empty field).
  static const _lead = '  ';
  static const _empty = TextEditingValue(text: _lead, selection: TextSelection.collapsed(offset: _lead.length));

  /// The longest line kept in the field: past it, started afresh at the next word.
  static const _longest = 400;

  TextEditingValue _value = _empty;

  /// Set while what the keyboard typed is being sent: the terminal's output is then the
  /// keyboard's, and does not start the field afresh.
  bool sending = false;

  bool get isOpen => _connection?.attached ?? false;

  void open() {
    if (!focusNode.hasFocus) focusNode.requestFocus();
    if (isOpen) {
      _connection!.show();
      return;
    }
    _connection = TextInput.attach(
      this,
      TextInputConfiguration(
        // (a password field: no suggestions, and on most keyboards no microphone)
        inputType: suggestions ? TextInputType.multiline : TextInputType.visiblePassword,
        inputAction: TextInputAction.newline,
        keyboardAppearance: Brightness.dark,
        autocorrect: suggestions,
        enableSuggestions: suggestions,
        enableIMEPersonalizedLearning: suggestions,
        enableDeltaModel: false,
        textCapitalization: TextCapitalization.none,
        smartDashesType: SmartDashesType.disabled,
        smartQuotesType: SmartQuotesType.disabled,
      ),
    );
    _value = _empty;
    _connection!
      ..show()
      ..setEditingState(_value);
  }

  void close() {
    _connection?.close();
    _connection = null;
  }

  /// With the keyboard's [suggestions] changed: opened again with them, if it is open.
  void reopen() {
    if (!isOpen) return;
    close();
    open();
  }

  /// The terminal's line changed some other way (a key from the extra keys, a paste, a line from
  /// the line field): what the field has no longer matches it, so it starts afresh.
  void reset() {
    if (_value == _empty) return;
    _value = _empty;
    if (isOpen) _connection!.setEditingState(_value);
  }

  void dispose() {
    focusNode.removeListener(_onFocusChange);
    close();
  }

  void _onFocusChange() {
    if (!focusNode.hasFocus) close();
  }

  // the keyboard

  @override
  TextEditingValue? get currentTextEditingValue => _value;

  @override
  AutofillScope? get currentAutofillScope => null;

  @override
  void updateEditingValue(TextEditingValue value) {
    final old = _value;
    _value = value;
    if (value.text == old.text) {
      // the cursor moved (eg. dragged along the space bar): moved on the terminal too
      if (value.selection.isCollapsed && old.selection.isCollapsed) {
        _send(() => _moveCursor(value.selection.baseOffset - old.selection.baseOffset));
      }
      return;
    }
    _send(() => _apply(old, value));
    // Enter, or the field getting long or losing what leads it: started afresh, once the keyboard
    // is done with the word it is on
    final done = value.composing.isCollapsed || !value.composing.isValid;
    if (done &&
        (value.text.contains('\n') ||
            !value.text.startsWith(_lead) ||
            (value.text.length > _longest && value.text.endsWith(' ')))) {
      _value = _empty;
      _connection?.setEditingState(_value);
    }
  }

  void _send(void Function() keys) {
    sending = true;
    try {
      keys();
    } finally {
      sending = false;
    }
  }

  /// The keys that turn the line [from] was into the line [to] is.
  void _apply(TextEditingValue from, TextEditingValue to) {
    final a = from.text, b = to.text;
    // the part that changed: what is the same at both ends left out
    var start = 0;
    while (start < a.length && start < b.length && a.codeUnitAt(start) == b.codeUnitAt(start)) {
      start++;
    }
    // the terminal's cursor is where the field's was
    final cursor = from.selection.isValid ? from.selection.extentOffset.clamp(0, a.length) : a.length;
    // (only what is after the cursor counts as the same at the end: what is before it is typed
    // over rather than reached with arrows - eg. voice typing revising the words it heard)
    var end = 0;
    while (end < a.length - start &&
        end < b.length - start &&
        end < a.length - cursor &&
        a.codeUnitAt(a.length - 1 - end) == b.codeUnitAt(b.length - 1 - end)) {
      end++;
    }
    // (not splitting a surrogate pair)
    if (start > 0 && _isLowSurrogate(a, start)) start--;
    if (end > 0 && _isLowSurrogate(a, a.length - end)) end--;
    final removed = a.substring(start, a.length - end);
    final added = b.substring(start, b.length - end);
    // to the end of what changed, then back over it
    _moveCursor(_count(a, cursor, a.length - end));
    for (var i = removed.runes.length; i > 0; i--) {
      terminal.keyInput(TerminalKey.backspace);
    }
    _type(added);
    // then to where the field's cursor is now
    final at = to.selection.isValid ? to.selection.extentOffset.clamp(0, b.length) : b.length;
    _moveCursor(_count(b, b.length - end, at));
  }

  static bool _isLowSurrogate(String s, int i) => i < s.length && (s.codeUnitAt(i) & 0xFC00) == 0xDC00;

  /// The characters from [from] to [to] in [text], negative when [to] is before [from].
  static int _count(String text, int from, int to) =>
      from <= to ? text.substring(from, to).runes.length : -text.substring(to, from).runes.length;

  void _moveCursor(int by) {
    final key = by < 0 ? TerminalKey.arrowLeft : TerminalKey.arrowRight;
    for (var i = by.abs(); i > 0; i--) {
      terminal.keyInput(key);
    }
  }

  void _type(String text) {
    var from = 0;
    for (var i = 0; i < text.length; i++) {
      if (text.codeUnitAt(i) != 0x0A) continue;
      if (i > from) terminal.textInput(text.substring(from, i));
      terminal.keyInput(TerminalKey.enter);
      from = i + 1;
    }
    if (from < text.length) terminal.textInput(text.substring(from));
  }

  @override
  void performAction(TextInputAction action) {
    // (a keyboard that sends Enter as an action rather than a line break: most put the line break
    // in the field, which is sent from there)
    if (action == TextInputAction.done || action == TextInputAction.go || action == TextInputAction.send) {
      _send(() => terminal.keyInput(TerminalKey.enter));
      reset();
    }
  }

  @override
  void connectionClosed() {
    _connection = null;
  }

  @override
  void updateFloatingCursor(RawFloatingCursorPoint point) {}

  @override
  void showAutocorrectionPromptRect(int start, int end) {}

  @override
  void performPrivateCommand(String action, Map<String, dynamic> data) {}
}
