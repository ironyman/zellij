// A terminal of a fixed size (a Zellij pane keeps the size it has on the host), fitted to the
// screen and pinched, panned, flung and double-tapped like a picture.

import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';
import 'package:xterm/xterm.dart';

import 'terminal_look.dart';
import 'view_settings.dart';

/// The size of a cell at [style], measured as xterm measures it.
Size cellSize(TerminalStyle style) {
  const sample = 'mmmmmmmmmm';
  final textStyle = style.toTextStyle();
  final builder = ui.ParagraphBuilder(textStyle.getParagraphStyle())
    ..pushStyle(textStyle.getTextStyle(textScaler: TextScaler.noScaling))
    ..addText(sample);
  final paragraph = builder.build()..layout(const ui.ParagraphConstraints(width: double.infinity));
  return Size(paragraph.maxIntrinsicWidth / sample.length, paragraph.height);
}

class ZoomTerminalView extends StatefulWidget {
  const ZoomTerminalView({
    super.key,
    required this.terminal,
    required this.terminalKey,
    required this.focusNode,
    required this.columns,
    required this.rows,
    required this.fit,
    required this.style,
    this.theme = TerminalLook.theme,
    this.cursorType = TerminalCursorType.block,
    this.zoomOnDoubleTap = true,
    this.onDoubleTap,
    this.onTap,
    this.onLongPress,
    this.onZoomChanged,
  });

  final Terminal terminal;
  final GlobalKey<TerminalViewState> terminalKey;

  /// Focused for typing: hardware keys arrive here (the on-screen keyboard's text, at a
  /// [TerminalInput]).
  final FocusNode focusNode;
  final int columns;
  final int rows;
  final TerminalFit fit;
  /// The text at [TerminalFit.original] (other fits scale it).
  final TerminalStyle style;
  final TerminalTheme theme;
  final TerminalCursorType cursorType;

  /// A double tap zooms in, or back to the fit; otherwise it is [onDoubleTap]'s (and with neither,
  /// a tap is not held back to tell it from a double tap).
  final bool zoomOnDoubleTap;
  final VoidCallback? onDoubleTap;
  final VoidCallback? onTap;

  /// A long press, with the row and column under the finger.
  final void Function(int row, int column, Offset globalPosition)? onLongPress;

  /// The scale, relative to [TerminalFit.original], whenever it changes; and whether it is still [fit].
  final void Function(double scale, bool fitted)? onZoomChanged;

  @override
  State<ZoomTerminalView> createState() => ZoomTerminalViewState();
}

class ZoomTerminalViewState extends State<ZoomTerminalView> with TickerProviderStateMixin {
  late TerminalStyle _style;
  late Size _cell;
  Size _viewport = Size.zero;

  double _scale = 1;

  /// Where the top left of the terminal is, in the viewport.
  Offset _offset = Offset.zero;

  /// Pinched or double-tapped away from [ZoomTerminalView.fit].
  bool _zoomed = false;

  // a pinch or pan
  double _startScale = 1;
  Offset _startOffset = Offset.zero;
  Offset _startFocal = Offset.zero;
  int _pointers = 0;

  // a fling
  Ticker? _fling;

  // a double tap
  late final _animation = AnimationController(vsync: this, duration: const Duration(milliseconds: 220));
  Offset _doubleTapAt = Offset.zero;

  @override
  void initState() {
    super.initState();
    _measure();
  }

  void _measure() {
    _style = widget.style;
    _cell = cellSize(_style);
  }

  @override
  void didUpdateWidget(ZoomTerminalView oldWidget) {
    final old = oldWidget;
    super.didUpdateWidget(oldWidget);
    final restyled = old.style.fontSize != widget.style.fontSize || old.style.height != widget.style.height;
    if (restyled) {
      // the same view, with the text measured at the new size
      final before = _cell.width;
      _measure();
      _scale *= before / _cell.width;
    }
    if (old.fit != widget.fit) _zoomed = false;
    if (old.fit != widget.fit || old.columns != widget.columns || old.rows != widget.rows || restyled) {
      _relayout();
    }
  }

  @override
  void dispose() {
    _fling?.dispose();
    _animation.dispose();
    super.dispose();
  }

  Size get _content => Size(widget.columns * _cell.width, widget.rows * _cell.height);

  double _fitScale(TerminalFit fit) {
    final content = _content;
    if (content.isEmpty || _viewport.isEmpty) return 1;
    return switch (fit) {
      TerminalFit.screen => math.min(_viewport.width / content.width, _viewport.height / content.height),
      TerminalFit.width => _viewport.width / content.width,
      TerminalFit.original || TerminalFit.resize => 1,
    };
  }

  double get _minScale => math.min(_fitScale(TerminalFit.screen), 1);
  double get _maxScale => math.max(_fitScale(TerminalFit.width), 1) * 4;

  /// [offset], kept so the terminal covers the viewport where it can, and centered across where
  /// it is narrower (at the top where it is shorter).
  Offset _clamp(Offset offset, double scale) {
    final width = _content.width * scale;
    final height = _content.height * scale;
    final x = width <= _viewport.width ? (_viewport.width - width) / 2 : offset.dx.clamp(_viewport.width - width, 0.0);
    final y = height <= _viewport.height ? 0.0 : offset.dy.clamp(_viewport.height - height, 0.0);
    return Offset(x, y);
  }

  void _relayout() {
    if (!_zoomed) {
      _scale = _fitScale(widget.fit);
    } else {
      _scale = _scale.clamp(_minScale, _maxScale);
    }
    _offset = _clamp(_offset, _scale);
    _notify();
  }

  void _notify() {
    final callback = widget.onZoomChanged;
    if (callback == null) return;
    final scale = _scale, fitted = !_zoomed;
    WidgetsBinding.instance.addPostFrameCallback((_) => callback(scale, fitted));
  }

  void _setViewport(Size size) {
    if (size == _viewport) return;
    final old = _viewport;
    _viewport = size;
    // the bottom stays where it was when the viewport gets shorter (the keyboard opened), so the
    // line being typed on usually stays in sight
    if (!old.isEmpty && size.width == old.width) _offset += Offset(0, size.height - old.height);
    _relayout();
  }

  /// Back to [ZoomTerminalView.fit].
  void reset() {
    setState(() {
      _zoomed = false;
      _offset = Offset.zero;
      _relayout();
    });
  }

  /// Scrolls by [delta], in viewport pixels.
  void scrollBy(Offset delta) {
    setState(() => _offset = _clamp(_offset - delta, _scale));
  }

  // pinch and pan

  void _onScaleStart(ScaleStartDetails details) {
    _stopFling();
    _animation.stop();
    _startScale = _scale;
    _startOffset = _offset;
    _startFocal = details.localFocalPoint;
    _pointers = details.pointerCount;
  }

  void _onScaleUpdate(ScaleUpdateDetails details) {
    _pointers = math.max(_pointers, details.pointerCount);
    final scale = (_startScale * details.scale).clamp(_minScale, _maxScale);
    // the point of the terminal under the fingers stays under them
    final anchor = (_startFocal - _startOffset) / _startScale;
    setState(() {
      if (details.scale != 1) _zoomed = true;
      _scale = scale;
      _offset = _clamp(details.localFocalPoint - anchor * scale, scale);
    });
    if (details.scale != 1) _notify();
  }

  void _onScaleEnd(ScaleEndDetails details) {
    if (_pointers > 1) return;
    final velocity = details.velocity.pixelsPerSecond;
    if (velocity.distance < 50) return;
    _startFling(velocity);
  }

  void _startFling(Offset velocity) {
    _stopFling();
    final x = ClampingScrollSimulation(position: _offset.dx, velocity: velocity.dx);
    final y = ClampingScrollSimulation(position: _offset.dy, velocity: velocity.dy);
    _fling = createTicker((elapsed) {
      final t = elapsed.inMicroseconds / Duration.microsecondsPerSecond;
      final next = _clamp(Offset(x.x(t), y.x(t)), _scale);
      final stuck = next == _offset;
      setState(() => _offset = next);
      if ((x.isDone(t) && y.isDone(t)) || (stuck && t > 0.05)) _stopFling();
    })..start();
  }

  void _stopFling() {
    _fling?.dispose();
    _fling = null;
  }

  // double tap: in to the original size where it was tapped, or back out to the fit

  void _onDoubleTap() {
    final fitScale = _fitScale(widget.fit);
    final zoomIn = !_zoomed && _scale < 1.5 * fitScale;
    final target = zoomIn ? math.max(1.0, fitScale * 2).clamp(_minScale, _maxScale) : fitScale;
    final fromScale = _scale, fromOffset = _offset;
    final anchor = (_doubleTapAt - fromOffset) / fromScale;
    final toOffset = zoomIn ? _clamp(_doubleTapAt - anchor * target, target) : _clamp(Offset.zero, target);
    final curve = CurvedAnimation(parent: _animation, curve: Curves.easeOutCubic);
    void step() {
      final t = curve.value;
      setState(() {
        _scale = ui.lerpDouble(fromScale, target, t)!;
        _offset = _clamp(Offset.lerp(fromOffset, toOffset, t)!, _scale);
      });
    }

    _animation
      ..removeListener(_lastStep ?? () {})
      ..addListener(step);
    _lastStep = step;
    _zoomed = zoomIn;
    _animation.forward(from: 0).whenComplete(_notify);
  }

  VoidCallback? _lastStep;

  @override
  Widget build(BuildContext context) {
    final content = _content;
    return LayoutBuilder(builder: (context, constraints) {
      _setViewport(constraints.biggest);
      return Listener(
        onPointerSignal: (signal) {
          if (signal is PointerScrollEvent) scrollBy(signal.scrollDelta);
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: widget.onTap,
          onDoubleTapDown: widget.zoomOnDoubleTap ? (details) => _doubleTapAt = details.localPosition : null,
          onDoubleTap: widget.zoomOnDoubleTap ? _onDoubleTap : widget.onDoubleTap,
          onLongPressStart: (details) {
            final row = ((details.localPosition.dy - _offset.dy) / (_cell.height * _scale)).floor();
            final column = ((details.localPosition.dx - _offset.dx) / (_cell.width * _scale)).floor();
            widget.onLongPress?.call(
                row.clamp(0, widget.rows - 1), column.clamp(0, widget.columns - 1), details.globalPosition);
          },
          onScaleStart: _onScaleStart,
          onScaleUpdate: _onScaleUpdate,
          onScaleEnd: _onScaleEnd,
          child: ClipRect(
            child: ColoredBox(
              color: widget.theme.background,
              child: Stack(children: [
                Positioned(
                  left: _offset.dx,
                  top: _offset.dy,
                  child: Transform.scale(
                    scale: _scale,
                    alignment: Alignment.topLeft,
                    child: SizedBox.fromSize(
                      size: content,
                      // (the terminal takes no touches: the gestures here are for the view)
                      child: IgnorePointer(
                        child: MediaQuery.removePadding(
                          context: context,
                          removeTop: true,
                          removeBottom: true,
                          removeLeft: true,
                          removeRight: true,
                          child: TerminalView(
                            widget.terminal,
                            key: widget.terminalKey,
                            autoResize: false,
                            theme: widget.theme,
                            textStyle: _style,
                            textScaler: TextScaler.noScaling,
                            focusNode: widget.focusNode,
                            // (the on-screen keyboard is a TerminalInput's)
                            hardwareKeyboardOnly: true,
                            cursorType: widget.cursorType,
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              ]),
            ),
          ),
        ),
      );
    });
  }
}
