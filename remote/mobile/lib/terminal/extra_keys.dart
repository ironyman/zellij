// Extra keys: the keys a phone keyboard lacks, in rows under the terminal. CTRL and ALT
// stay on for the next key (from these or the keyboard), or until tapped again once held down;
// arrows repeat while held; a key with a second one sends it when swiped up.

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'terminal_look.dart';

enum _Kind { text, csi, tilde, ctrl, alt }

class ExtraKey {
  /// Sends [value].
  const ExtraKey.text(this.label, String this.value, {this.popup, this.repeat = false}) : _kind = _Kind.text;

  /// Sends `ESC [ final`, or `ESC [ 1 ; modifiers final` with CTRL or ALT on.
  const ExtraKey.csi(this.label, String finalChar, {this.popup})
      : value = finalChar,
        repeat = true,
        _kind = _Kind.csi;

  /// Sends `ESC [ number ~`, or `ESC [ number ; modifiers ~`.
  const ExtraKey.tilde(this.label, int number, {this.popup})
      : value = '$number',
        repeat = true,
        _kind = _Kind.tilde;

  const ExtraKey.ctrl() : label = 'CTRL', value = null, popup = null, repeat = false, _kind = _Kind.ctrl;
  const ExtraKey.alt() : label = 'ALT', value = null, popup = null, repeat = false, _kind = _Kind.alt;

  final String label;
  final String? value;

  /// Sent instead when the key is swiped up.
  final ExtraKey? popup;

  /// Whether holding the key sends it again and again.
  final bool repeat;
  final _Kind _kind;

  bool get isModifier => _kind == _Kind.ctrl || _kind == _Kind.alt;
}

const _escape = ExtraKey.text('ESC', '\x1b', popup: ExtraKey.text('^C', '\x03'));
const _slash = ExtraKey.text('/', '/', popup: ExtraKey.text('\\', '\\'));
const _dash = ExtraKey.text('-', '-', popup: ExtraKey.text('|', '|'));
const _tab = ExtraKey.text('TAB', '\t');
const _up = ExtraKey.csi('↑', 'A');
const _down = ExtraKey.csi('↓', 'B');
const _right = ExtraKey.csi('→', 'C');
const _left = ExtraKey.csi('←', 'D');
const _home = ExtraKey.csi('HOME', 'H');
const _end = ExtraKey.csi('END', 'F');
const _pageUp = ExtraKey.tilde('PGUP', 5);
const _pageDown = ExtraKey.tilde('PGDN', 6);

/// The default keys, in two rows.
const defaultKeys = [
  [_escape, _slash, _dash, _home, _up, _end, _pageUp],
  [_tab, ExtraKey.ctrl(), ExtraKey.alt(), _left, _down, _right, _pageDown],
];

/// The same in one row, for small screens.
const compactKeys = [
  [_escape, _tab, ExtraKey.ctrl(), ExtraKey.alt(), _dash, _left, _down, _up, _right],
];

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
    if (ctrl && data.runes.length == 1) out = _control(data) ?? data;
    if (alt) out = '\x1b$out';
    _used();
    return out;
  }

  /// The bytes [key] sends, with CTRL and ALT applied.
  String encode(ExtraKey key) {
    final value = key.value!;
    switch (key._kind) {
      case _Kind.text:
        return apply(value);
      case _Kind.csi || _Kind.tilde:
        // xterm's modifier parameter: 1, plus 2 for ALT, plus 4 for CTRL
        final parameter = 1 + (alt ? 2 : 0) + (ctrl ? 4 : 0);
        _used();
        if (key._kind == _Kind.tilde) return parameter == 1 ? '\x1b[$value~' : '\x1b[$value;$parameter~';
        return parameter == 1 ? '\x1b[$value' : '\x1b[1;$parameter$value';
      case _Kind.ctrl || _Kind.alt:
        return '';
    }
  }

  /// The control character for CTRL and [c], as a terminal sends it.
  static String? _control(String c) {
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

class ExtraKeysBar extends StatelessWidget {
  const ExtraKeysBar({
    super.key,
    required this.rows,
    required this.modifiers,
    required this.onSend,
    this.haptics = true,
  });

  final List<List<ExtraKey>> rows;
  final Modifiers modifiers;
  final ValueChanged<String> onSend;
  final bool haptics;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: modifiers,
      builder: (context, _) => Column(mainAxisSize: MainAxisSize.min, children: [
        for (final row in rows)
          SizedBox(
            height: TerminalLook.keyRowHeight,
            child: Row(children: [
              for (final key in row)
                Expanded(child: _KeyButton(keyInfo: key, bar: this)),
            ]),
          ),
      ]),
    );
  }
}

class _KeyButton extends StatefulWidget {
  const _KeyButton({required this.keyInfo, required this.bar});
  final ExtraKey keyInfo;
  final ExtraKeysBar bar;

  @override
  State<_KeyButton> createState() => _KeyButtonState();
}

class _KeyButtonState extends State<_KeyButton> {
  static const _longPress = Duration(milliseconds: 400);
  static const _repeatEvery = Duration(milliseconds: 80);

  final _popup = OverlayPortalController();
  final _link = LayerLink();
  bool _pressed = false;
  bool _cancelled = false;

  /// Whether holding it down already did something (repeated, or locked a modifier).
  bool _held = false;
  Offset _down = Offset.zero;
  Timer? _timer;

  ExtraKey get _key => widget.keyInfo;

  void _send(ExtraKey key) {
    final bytes = widget.bar.modifiers.encode(key);
    if (bytes.isNotEmpty) widget.bar.onSend(bytes);
  }

  void _feedback() {
    if (widget.bar.haptics) HapticFeedback.lightImpact();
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
        _send(_key);
        _timer = Timer.periodic(_repeatEvery, (_) => _send(_key));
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
    if (_key.popup == null) return;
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
      _send(_key.popup!);
    } else if (!_held) {
      _feedback();
      if (_key.isModifier) {
        widget.bar.modifiers.tap(_key);
      } else {
        _send(_key);
      }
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
    final popup = _key.popup;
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
                child: Text(popup?.label ?? '', style: _labelStyle(TerminalLook.white)),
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
                  style: _labelStyle(active ? TerminalLook.keyActiveText : TerminalLook.white).copyWith(
                    decoration: locked ? TextDecoration.underline : null,
                    decorationColor: TerminalLook.keyActiveText,
                    decorationThickness: 2,
                  ),
                ),
              ),
              // (what a swipe up sends, faintly)
              if (popup != null)
                Positioned(
                  top: 2,
                  right: 4,
                  child: Text(popup.label, style: const TextStyle(color: Color(0xFF6A6A6A), fontSize: 9, height: 1)),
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
