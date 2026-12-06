// Extra keys: the keys a phone keyboard lacks, in a bar under the terminal. They come in groups
// of up to four (as in Termius), which the terminal settings reorder, add, change and remove;
// the bar shows a page of groups at a time, and is swiped for the next page. CTRL and ALT stay on
// for the next key (from these or the keyboard), or until tapped again once held down; arrows
// repeat while held; a key with a second one sends it when swiped up.

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'terminal_look.dart';

enum _Kind { text, csi, tilde, ss3, ctrl, alt, action }

/// What a key does other than send bytes.
enum KeyAction {
  /// Shows or hides the on-screen keyboard.
  keyboard,
  paste,
}

class ExtraKey {
  /// Sends [value].
  const ExtraKey.text(this.id, this.label, String this.value, {this.name, this.repeat = false})
      : _kind = _Kind.text,
        action = null;

  /// Sends `ESC [ final`, or `ESC [ 1 ; modifiers final` with CTRL or ALT on.
  const ExtraKey.csi(this.id, this.label, String finalChar, {this.name})
      : value = finalChar,
        repeat = true,
        _kind = _Kind.csi,
        action = null;

  /// Sends `ESC [ number ~`, or `ESC [ number ; modifiers ~`.
  const ExtraKey.tilde(this.id, this.label, int number, {this.name, this.repeat = true})
      : value = '$number',
        _kind = _Kind.tilde,
        action = null;

  /// Sends `ESC O final` (F1 to F4), or `ESC [ 1 ; modifiers final`.
  const ExtraKey.ss3(this.id, this.label, String finalChar, {this.name})
      : value = finalChar,
        repeat = false,
        _kind = _Kind.ss3,
        action = null;

  const ExtraKey.ctrl()
      : id = 'ctrl',
        label = 'CTRL',
        name = 'Control (stays on for the next key)',
        value = null,
        repeat = false,
        _kind = _Kind.ctrl,
        action = null;

  const ExtraKey.alt()
      : id = 'alt',
        label = 'ALT',
        name = 'Alt (stays on for the next key)',
        value = null,
        repeat = false,
        _kind = _Kind.alt,
        action = null;

  const ExtraKey.action(this.id, this.label, KeyAction this.action, {this.name})
      : value = null,
        repeat = false,
        _kind = _Kind.action;

  /// A key the user made: [label] on it, sending [text].
  const ExtraKey.custom(this.label, String text)
      : id = '',
        value = text,
        name = null,
        repeat = false,
        _kind = _Kind.text,
        action = null;

  /// Its id in [keyCatalog]; empty for a custom key.
  final String id;
  final String label;

  /// What it is, where its label does not say (in the settings).
  final String? name;
  final String? value;

  /// Whether holding the key sends it again and again.
  final bool repeat;
  final _Kind _kind;
  final KeyAction? action;

  bool get isModifier => _kind == _Kind.ctrl || _kind == _Kind.alt;
  bool get isCustom => id.isEmpty;

  /// What the settings call it.
  String get description => name ?? (isCustom ? 'Sends ${describeText(value ?? '')}' : label);

  /// Stored as its id, or a custom key as its label and text.
  Object toJson() => isCustom ? {'label': label, 'text': value} : id;

  static ExtraKey? fromJson(Object? json) {
    if (json is String) return keyById[json];
    if (json is Map && json['label'] is String && json['text'] is String) {
      return ExtraKey.custom(json['label'] as String, json['text'] as String);
    }
    return null;
  }

  @override
  bool operator ==(Object other) =>
      other is ExtraKey && other.id == id && (!isCustom || (other.label == label && other.value == value));

  @override
  int get hashCode => Object.hash(id, isCustom ? label : null, isCustom ? value : null);
}

/// A key's place in a group: the key, and what a swipe up on it sends.
class KeySlot {
  const KeySlot(this.key, [this.up]);
  final ExtraKey key;
  final ExtraKey? up;

  KeySlot withUp(ExtraKey? up) => KeySlot(key, up);

  Object toJson() => up == null ? {'key': key.toJson()} : {'key': key.toJson(), 'up': up!.toJson()};

  static KeySlot? fromJson(Object? json) {
    if (json is! Map) return null;
    final key = ExtraKey.fromJson(json['key']);
    return key == null ? null : KeySlot(key, ExtraKey.fromJson(json['up']));
  }
}

/// Up to [maxKeys] keys, kept together in the bar.
class KeyGroup {
  const KeyGroup(this.keys);
  final List<KeySlot> keys;

  static const maxKeys = 4;

  Object toJson() => [for (final slot in keys) slot.toJson()];

  static KeyGroup? fromJson(Object? json) {
    if (json is! List) return null;
    final keys = [for (final slot in json) ?KeySlot.fromJson(slot)];
    return keys.isEmpty ? null : KeyGroup(keys.take(maxKeys).toList());
  }
}

/// Every key there is to put in the bar (besides custom ones), by section.
const keyCatalog = <String, List<ExtraKey>>{
  'Modifiers and editing': [
    ExtraKey.ctrl(),
    ExtraKey.alt(),
    ExtraKey.text('esc', 'ESC', '\x1b', name: 'Escape'),
    ExtraKey.text('tab', 'TAB', '\t', name: 'Tab'),
    ExtraKey.text('backtab', '⇤TAB', '\x1b[Z', name: 'Shift Tab'),
    ExtraKey.text('enter', '⏎', '\r', name: 'Enter'),
    ExtraKey.text('backspace', '⌫', '\x7f', name: 'Backspace', repeat: true),
    ExtraKey.tilde('delete', 'DEL', 3, name: 'Delete'),
    ExtraKey.tilde('insert', 'INS', 2, name: 'Insert', repeat: false),
    ExtraKey.text('space', '␣', ' ', name: 'Space'),
  ],
  'Navigation': [
    ExtraKey.csi('left', '←', 'D', name: 'Left'),
    ExtraKey.csi('down', '↓', 'B', name: 'Down'),
    ExtraKey.csi('up', '↑', 'A', name: 'Up'),
    ExtraKey.csi('right', '→', 'C', name: 'Right'),
    ExtraKey.csi('home', 'HOME', 'H', name: 'Home'),
    ExtraKey.csi('end', 'END', 'F', name: 'End'),
    ExtraKey.tilde('pageup', 'PGUP', 5, name: 'Page up'),
    ExtraKey.tilde('pagedown', 'PGDN', 6, name: 'Page down'),
  ],
  'Control keys': [
    ExtraKey.text('ctrl_c', '^C', '\x03', name: 'Ctrl C (interrupt)'),
    ExtraKey.text('ctrl_d', '^D', '\x04', name: 'Ctrl D (end of input)'),
    ExtraKey.text('ctrl_z', '^Z', '\x1a', name: 'Ctrl Z (suspend)'),
    ExtraKey.text('ctrl_l', '^L', '\x0c', name: 'Ctrl L (clear)'),
    ExtraKey.text('ctrl_r', '^R', '\x12', name: 'Ctrl R (search history)'),
    ExtraKey.text('ctrl_a', '^A', '\x01', name: 'Ctrl A (start of line)'),
    ExtraKey.text('ctrl_e', '^E', '\x05', name: 'Ctrl E (end of line)'),
    ExtraKey.text('ctrl_w', '^W', '\x17', name: 'Ctrl W (delete word)'),
    ExtraKey.text('ctrl_u', '^U', '\x15', name: 'Ctrl U (delete line)'),
    ExtraKey.text('ctrl_g', '^G', '\x07', name: 'Ctrl G (Zellij: lock)'),
    ExtraKey.text('ctrl_p', '^P', '\x10', name: 'Ctrl P (Zellij: pane mode)'),
    ExtraKey.text('ctrl_t', '^T', '\x14', name: 'Ctrl T (Zellij: tab mode)'),
  ],
  'Function keys': [
    ExtraKey.ss3('f1', 'F1', 'P'),
    ExtraKey.ss3('f2', 'F2', 'Q'),
    ExtraKey.ss3('f3', 'F3', 'R'),
    ExtraKey.ss3('f4', 'F4', 'S'),
    ExtraKey.tilde('f5', 'F5', 15, repeat: false),
    ExtraKey.tilde('f6', 'F6', 17, repeat: false),
    ExtraKey.tilde('f7', 'F7', 18, repeat: false),
    ExtraKey.tilde('f8', 'F8', 19, repeat: false),
    ExtraKey.tilde('f9', 'F9', 20, repeat: false),
    ExtraKey.tilde('f10', 'F10', 21, repeat: false),
    ExtraKey.tilde('f11', 'F11', 23, repeat: false),
    ExtraKey.tilde('f12', 'F12', 24, repeat: false),
  ],
  'Symbols': [
    ExtraKey.text('slash', '/', '/'),
    ExtraKey.text('backslash', '\\', '\\'),
    ExtraKey.text('pipe', '|', '|'),
    ExtraKey.text('dash', '-', '-'),
    ExtraKey.text('underscore', '_', '_'),
    ExtraKey.text('tilde', '~', '~'),
    ExtraKey.text('backtick', '`', '`'),
    ExtraKey.text('colon', ':', ':'),
    ExtraKey.text('semicolon', ';', ';'),
    ExtraKey.text('quote', "'", "'"),
    ExtraKey.text('dquote', '"', '"'),
    ExtraKey.text('equals', '=', '='),
    ExtraKey.text('plus', '+', '+'),
    ExtraKey.text('star', '*', '*'),
    ExtraKey.text('amp', '&', '&'),
    ExtraKey.text('dollar', r'$', r'$'),
    ExtraKey.text('hash', '#', '#'),
    ExtraKey.text('at', '@', '@'),
    ExtraKey.text('bang', '!', '!'),
    ExtraKey.text('question', '?', '?'),
    ExtraKey.text('percent', '%', '%'),
    ExtraKey.text('caret', '^', '^'),
    ExtraKey.text('lt', '<', '<'),
    ExtraKey.text('gt', '>', '>'),
    ExtraKey.text('lparen', '(', '('),
    ExtraKey.text('rparen', ')', ')'),
    ExtraKey.text('lbracket', '[', '['),
    ExtraKey.text('rbracket', ']', ']'),
    ExtraKey.text('lbrace', '{', '{'),
    ExtraKey.text('rbrace', '}', '}'),
  ],
  'Actions': [
    ExtraKey.action('keyboard', '⌨', KeyAction.keyboard, name: 'Show or hide the keyboard'),
    ExtraKey.action('paste', 'PASTE', KeyAction.paste, name: 'Paste'),
  ],
};

/// [keyCatalog]'s keys by id.
final keyById = {
  for (final section in keyCatalog.values)
    for (final key in section) key.id: key,
};

KeySlot _slot(String id, [String? up]) => KeySlot(keyById[id]!, up == null ? null : keyById[up]);

/// The groups the bar starts with: the first page has the four most used (two rows of two, or
/// a row of the first two), and a swipe shows the others.
final List<KeyGroup> defaultGroups = [
  KeyGroup([_slot('esc', 'ctrl_c'), _slot('tab', 'backtab'), _slot('ctrl'), _slot('alt')]),
  KeyGroup([_slot('left'), _slot('down'), _slot('up'), _slot('right')]),
  KeyGroup([_slot('slash', 'backslash'), _slot('dash', 'pipe'), _slot('tilde', 'backtick'), _slot('underscore', 'equals')]),
  KeyGroup([_slot('home'), _slot('end'), _slot('pageup'), _slot('pagedown')]),
  KeyGroup([_slot('ctrl_c'), _slot('ctrl_d'), _slot('ctrl_z'), _slot('ctrl_l')]),
  KeyGroup([_slot('f1'), _slot('f2'), _slot('f3'), _slot('f4')]),
];

/// [groups] laid out in pages of [rows] rows of [perRow] groups.
List<List<List<KeyGroup>>> keyPages(List<KeyGroup> groups, int rows, int perRow) {
  if (rows < 1 || perRow < 1 || groups.isEmpty) return const [];
  final pages = <List<List<KeyGroup>>>[];
  final perPage = rows * perRow;
  for (var start = 0; start < groups.length; start += perPage) {
    final page = groups.sublist(start, (start + perPage).clamp(0, groups.length));
    pages.add([
      for (var row = 0; row * perRow < page.length; row++)
        page.sublist(row * perRow, ((row + 1) * perRow).clamp(0, page.length)),
    ]);
  }
  return pages;
}

/// [text] with `\e`, `\r`, `\n`, `\t`, `\\` and `\xHH` turned into what they stand for, and `^X`
/// (a caret and a letter, or one of `@[\]^_?`) into its control character. `^^` is a caret.
String parseKeyText(String text) {
  final out = StringBuffer();
  for (var i = 0; i < text.length; i++) {
    final c = text[i];
    final next = i + 1 < text.length ? text[i + 1] : null;
    if (c == r'\' && next != null) {
      i++;
      switch (next) {
        case 'e':
          out.write('\x1b');
        case 'r':
          out.write('\r');
        case 'n':
          out.write('\n');
        case 't':
          out.write('\t');
        case 'x' when i + 2 < text.length && int.tryParse(text.substring(i + 1, i + 3), radix: 16) != null:
          out.writeCharCode(int.parse(text.substring(i + 1, i + 3), radix: 16));
          i += 2;
        default:
          out.write(next);
      }
    } else if (c == '^' && next != null) {
      final control = next == '^' ? '^' : Modifiers.control(next.toUpperCase());
      if (control != null && next != ' ') {
        out.write(control);
        i++;
      } else {
        out.write(c);
      }
    } else {
      out.write(c);
    }
  }
  return out.toString();
}

/// [text] written back as [parseKeyText] reads it.
String describeText(String text) {
  final out = StringBuffer();
  for (final rune in text.runes) {
    out.write(switch (rune) {
      0x1b => r'\e',
      0x0d => r'\r',
      0x0a => r'\n',
      0x09 => r'\t',
      0x5c => r'\\',
      0x5e => '^^',
      0x7f => '^?',
      < 0x20 => '^${String.fromCharCode(rune + 0x40)}',
      _ => String.fromCharCode(rune),
    });
  }
  return out.toString();
}

/// CTRL and ALT, as set from the extra keys.
class Modifiers extends ChangeNotifier {
  bool ctrl = false;
  bool alt = false;
  bool ctrlLocked = false;
  bool altLocked = false;

  bool get any => ctrl || alt;

  void tap(ExtraKey key) {
    if (key._kind == _Kind.ctrl) {
      ctrl = !ctrl;
      ctrlLocked = false;
    } else {
      alt = !alt;
      altLocked = false;
    }
    notifyListeners();
  }

  void lock(ExtraKey key) {
    if (key._kind == _Kind.ctrl) {
      ctrl = ctrlLocked = true;
    } else {
      alt = altLocked = true;
    }
    notifyListeners();
  }

  /// Turns off what is on and not locked, after a key used it.
  void _used() {
    if (!any) return;
    if (!ctrlLocked) ctrl = false;
    if (!altLocked) alt = false;
    notifyListeners();
  }

  /// [data] typed on the keyboard, with CTRL and ALT applied (to a single character).
  String apply(String data) {
    if (!any || data.isEmpty) return data;
    var out = data;
    if (ctrl && data.runes.length == 1) out = control(data) ?? data;
    if (alt) out = '\x1b$out';
    _used();
    return out;
  }

  /// The bytes [key] sends, with CTRL and ALT applied; nothing for a modifier or an action.
  String encode(ExtraKey key) {
    final value = key.value;
    if (value == null) return '';
    // xterm's modifier parameter: 1, plus 2 for ALT, plus 4 for CTRL
    final parameter = 1 + (alt ? 2 : 0) + (ctrl ? 4 : 0);
    switch (key._kind) {
      case _Kind.text:
        return apply(value);
      case _Kind.csi:
        _used();
        return parameter == 1 ? '\x1b[$value' : '\x1b[1;$parameter$value';
      case _Kind.tilde:
        _used();
        return parameter == 1 ? '\x1b[$value~' : '\x1b[$value;$parameter~';
      case _Kind.ss3:
        _used();
        return parameter == 1 ? '\x1bO$value' : '\x1b[1;$parameter$value';
      case _Kind.ctrl || _Kind.alt || _Kind.action:
        return '';
    }
  }

  /// The control character for CTRL and [c], as a terminal sends it.
  static String? control(String c) {
    final code = c.codeUnitAt(0);
    if (code >= 0x61 && code <= 0x7a) return String.fromCharCode(code - 0x60); // a-z
    if (code >= 0x40 && code <= 0x5f) return String.fromCharCode(code - 0x40); // @, A-Z, [ \ ] ^ _
    return switch (c) {
      ' ' || '2' => '\x00',
      '3' => '\x1b',
      '4' => '\x1c',
      '5' => '\x1d',
      '6' => '\x1e',
      '7' || '/' || '-' => '\x1f',
      '8' || '?' => '\x7f',
      _ => null,
    };
  }
}

/// How the keys in the bar look and behave.
class KeyBarStyle {
  const KeyBarStyle({this.rowHeight = TerminalLook.keyRowHeight, this.repeatEvery = 80, this.haptics = true});
  final double rowHeight;

  /// Milliseconds between the repeats of a held key.
  final int repeatEvery;
  final bool haptics;
}

/// One page of the bar: rows of groups, every key as wide as the others in its row, with a
/// little room between groups.
class ExtraKeysBar extends StatelessWidget {
  const ExtraKeysBar({
    super.key,
    required this.rows,
    required this.modifiers,
    required this.onPress,
    this.style = const KeyBarStyle(),
  });

  final List<List<KeyGroup>> rows;
  final Modifiers modifiers;

  /// A key other than a modifier was pressed (its bytes are [Modifiers.encode]'s).
  final ValueChanged<ExtraKey> onPress;
  final KeyBarStyle style;

  static const _groupGap = 6.0;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: modifiers,
      builder: (context, _) => Column(mainAxisSize: MainAxisSize.min, children: [
        for (final row in rows)
          SizedBox(
            height: style.rowHeight,
            child: Row(children: [
              for (var g = 0; g < row.length; g++) ...[
                if (g > 0) const SizedBox(width: _groupGap),
                Expanded(
                  flex: row[g].keys.length,
                  child: Row(children: [
                    for (final slot in row[g].keys) Expanded(child: _KeyButton(slot: slot, bar: this)),
                  ]),
                ),
              ],
            ]),
          ),
      ]),
    );
  }
}

class _KeyButton extends StatefulWidget {
  const _KeyButton({required this.slot, required this.bar});
  final KeySlot slot;
  final ExtraKeysBar bar;

  @override
  State<_KeyButton> createState() => _KeyButtonState();
}

class _KeyButtonState extends State<_KeyButton> {
  static const _longPress = Duration(milliseconds: 400);

  final _popup = OverlayPortalController();
  final _link = LayerLink();
  bool _pressed = false;
  bool _cancelled = false;

  /// Whether holding it down already did something (repeated, or locked a modifier).
  bool _held = false;
  Offset _down = Offset.zero;
  Timer? _timer;

  ExtraKey get _key => widget.slot.key;
  ExtraKey? get _up => widget.slot.up;

  void _press(ExtraKey key) {
    if (key.isModifier) {
      widget.bar.modifiers.tap(key);
    } else {
      widget.bar.onPress(key);
    }
  }

  void _feedback() {
    if (widget.bar.style.haptics) HapticFeedback.lightImpact();
  }

  void _onDown(PointerDownEvent event) {
    setState(() {
      _pressed = true;
      _cancelled = false;
      _held = false;
    });
    _down = event.localPosition;
    _timer = Timer(_longPress, () {
      if (_popup.isShowing) return;
      if (_key.isModifier) {
        _held = true;
        _feedback();
        widget.bar.modifiers.lock(_key);
      } else if (_key.repeat) {
        _held = true;
        _press(_key);
        _timer = Timer.periodic(Duration(milliseconds: widget.bar.style.repeatEvery), (_) => _press(_key));
      }
    });
  }

  void _onMove(PointerMoveEvent event) {
    if (_cancelled) return;
    final moved = event.localPosition - _down;
    // a sideways swipe turns the page of the toolbar instead
    if (moved.dx.abs() > 24 && !_popup.isShowing) {
      _cancel();
      return;
    }
    if (_up == null) return;
    // swiped up above the key: its second key
    if (event.localPosition.dy < 0 && !_popup.isShowing) {
      _timer?.cancel();
      setState(() => _pressed = false);
      _popup.show();
    } else if (event.localPosition.dy > 0 && _popup.isShowing) {
      setState(() => _pressed = true);
      _popup.hide();
    }
  }

  void _onUp(PointerUpEvent event) {
    _timer?.cancel();
    if (_cancelled) return;
    if (_popup.isShowing) {
      _popup.hide();
      _feedback();
      _press(_up!);
    } else if (!_held) {
      _feedback();
      _press(_key);
    }
    setState(() => _pressed = false);
  }

  void _cancel() {
    _timer?.cancel();
    if (_popup.isShowing) _popup.hide();
    setState(() {
      _cancelled = true;
      _pressed = false;
    });
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final modifiers = widget.bar.modifiers;
    final (active, locked) = switch (_key._kind) {
      _Kind.ctrl => (modifiers.ctrl, modifiers.ctrlLocked),
      _Kind.alt => (modifiers.alt, modifiers.altLocked),
      _ => (false, false),
    };
    final up = _up;
    return CompositedTransformTarget(
      link: _link,
      child: OverlayPortal(
        controller: _popup,
        overlayChildBuilder: (context) {
          final size = (this.context.findRenderObject() as RenderBox?)?.size ?? Size.zero;
          return CompositedTransformFollower(
            link: _link,
            showWhenUnlinked: false,
            offset: Offset(0, -size.height),
            child: Align(
              alignment: Alignment.topLeft,
              child: Container(
                width: size.width,
                height: size.height,
                color: TerminalLook.keyPressed,
                alignment: Alignment.center,
                child: Text(up?.label ?? '', style: _labelStyle(TerminalLook.white)),
              ),
            ),
          );
        },
        child: Listener(
          behavior: HitTestBehavior.opaque,
          onPointerDown: _onDown,
          onPointerMove: _onMove,
          onPointerUp: _onUp,
          onPointerCancel: (_) => _cancel(),
          child: Container(
            color: _pressed ? TerminalLook.keyPressed : TerminalLook.black,
            child: Stack(children: [
              Center(
                child: Text(
                  _key.label,
                  maxLines: 1,
                  overflow: TextOverflow.clip,
                  softWrap: false,
                  style: _labelStyle(active ? TerminalLook.keyActiveText : TerminalLook.white).copyWith(
                    decoration: locked ? TextDecoration.underline : null,
                    decorationColor: TerminalLook.keyActiveText,
                    decorationThickness: 2,
                  ),
                ),
              ),
              // (what a swipe up sends, faintly)
              if (up != null)
                Positioned(
                  top: 2,
                  right: 4,
                  child: Text(up.label,
                      maxLines: 1, style: const TextStyle(color: Color(0xFF6A6A6A), fontSize: 9, height: 1)),
                ),
            ]),
          ),
        ),
      ),
    );
  }

  static TextStyle _labelStyle(Color color) =>
      TextStyle(color: color, fontSize: 14, fontWeight: FontWeight.w500, letterSpacing: 0.3);
}
