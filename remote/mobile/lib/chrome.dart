// The home screen's floating pieces: round buttons and pills over the content, at the top (the
// sidebar's button, the title, the actions), and the dashed boxes of what waits for an answer.

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';

/// A round button floating over the content, with a dot when something wants attention.
class RoundButton extends StatelessWidget {
  const RoundButton({super.key, required this.icon, required this.onPressed, this.tooltip, this.dot = false});

  final IconData icon;
  final VoidCallback? onPressed;
  final String? tooltip;
  final bool dot;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    // (the dot on the button's rim, outside its clip)
    return Badge(
      isLabelVisible: dot,
      smallSize: 10,
      offset: const Offset(-5, 3),
      backgroundColor: colors.primary,
      child: Pill(child: IconButton(tooltip: tooltip, icon: Icon(icon), onPressed: onPressed)),
    );
  }
}

/// A rounded, slightly raised surface floating over the content.
class Pill extends StatelessWidget {
  const Pill({super.key, required this.child, this.onTap, this.padding = EdgeInsets.zero});

  final Widget child;
  final VoidCallback? onTap;
  final EdgeInsetsGeometry padding;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    return Material(
      color: colors.surfaceContainerHigh.withValues(alpha: 0.94),
      elevation: 2,
      shadowColor: Colors.black54,
      shape: const StadiumBorder(),
      clipBehavior: Clip.antiAlias,
      child: InkWell(onTap: onTap, child: Padding(padding: padding, child: child)),
    );
  }
}

/// The row at the top: the sidebar's (or back) button on the left, a title pill in the middle and
/// the actions in a pill on the right, floating over the content (which shows between them).
class FloatingHeader extends StatelessWidget {
  const FloatingHeader({super.key, required this.leading, this.title, this.onTitle, this.actions = const []});

  final Widget leading;
  final Widget? title;
  final VoidCallback? onTitle;
  final List<Widget> actions;

  /// How much room it takes from the top of the content.
  static const height = 64.0;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      height: height,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(12, 8, 12, 8),
        child: Row(children: [
          leading,
          const SizedBox(width: 8),
          Expanded(
            child: title == null
                ? const SizedBox.shrink()
                : Center(
                    child: Pill(
                      onTap: onTitle,
                      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 9),
                      child: DefaultTextStyle.merge(
                        style: Theme.of(context).textTheme.titleSmall,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        child: title!,
                      ),
                    ),
                  ),
          ),
          const SizedBox(width: 8),
          if (actions.isEmpty)
            // (the title stays in the middle)
            const SizedBox(width: 48)
          else
            Pill(child: Row(mainAxisSize: MainAxisSize.min, children: actions)),
        ]),
      ),
    );
  }
}

/// A box with a dashed, rounded border: what Claude waits for an answer to, at the end of a chat.
class DashedBox extends StatelessWidget {
  const DashedBox({super.key, required this.child, this.color, this.onTap, this.selected = false});

  final Widget child;
  final Color? color;
  final VoidCallback? onTap;
  final bool selected;

  static const _radius = 12.0;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    return Material(
      color: selected ? colors.primaryContainer : Colors.transparent,
      borderRadius: BorderRadius.circular(_radius),
      child: InkWell(
        borderRadius: BorderRadius.circular(_radius),
        onTap: onTap,
        child: CustomPaint(
          painter: _DashedBorder(color ?? colors.outline, _radius),
          child: Padding(padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 11), child: child),
        ),
      ),
    );
  }
}

class _DashedBorder extends CustomPainter {
  _DashedBorder(this.color, this.radius);

  final Color color;
  final double radius;

  @override
  void paint(Canvas canvas, Size size) {
    final paint = Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1;
    final outline = Path()
      ..addRRect(RRect.fromRectAndRadius((Offset.zero & size).deflate(0.5), Radius.circular(radius)));
    const dash = 5.0, gap = 4.0;
    for (final metric in outline.computeMetrics()) {
      for (var at = 0.0; at < metric.length; at += dash + gap) {
        canvas.drawPath(metric.extractPath(at, at + dash), paint);
      }
    }
  }

  @override
  bool shouldRepaint(_DashedBorder old) => old.color != color || old.radius != radius;
}

/// Its child fading out under the bars floating over it: at the top, gone under the first part of
/// [top] and back fully [fade] below it. At the bottom it goes on behind the bar (in [bottom]),
/// showing around it, and fades out there. Lists in it keep [fade] of room more at the top.
class FadeEdges extends StatelessWidget {
  const FadeEdges({super.key, required this.top, required this.bottom, required this.child});

  final double top;
  final double bottom;
  final Widget child;

  /// How far the fading goes into the content.
  static const fade = 20.0;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(builder: (context, constraints) {
      final height = constraints.maxHeight;
      if (!height.isFinite || height <= top + bottom + 2 * fade) return child;
      return ShaderMask(
        blendMode: BlendMode.dstIn,
        shaderCallback: (bounds) => LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: const [Colors.transparent, Colors.transparent, Colors.black, Colors.black, Colors.transparent],
          stops: [0, top * 0.5 / height, (top + fade) / height, (height - bottom) / height, (height - bottom * 0.2) / height],
        ).createShader(bounds),
        child: child,
      );
    });
  }
}

/// Tells its height once laid out, and again when it changes.
class MeasureHeight extends SingleChildRenderObjectWidget {
  const MeasureHeight({super.key, required this.onHeight, required super.child});

  final void Function(double height) onHeight;

  @override
  RenderObject createRenderObject(BuildContext context) => _RenderMeasureHeight(onHeight);

  @override
  void updateRenderObject(BuildContext context, RenderObject renderObject) =>
      (renderObject as _RenderMeasureHeight).onHeight = onHeight;
}

class _RenderMeasureHeight extends RenderProxyBox {
  _RenderMeasureHeight(this.onHeight);

  void Function(double height) onHeight;
  double? _told;

  @override
  void performLayout() {
    super.performLayout();
    final height = size.height;
    if (height == _told) return;
    _told = height;
    // (after this frame: the layout cannot change what is being laid out)
    WidgetsBinding.instance.addPostFrameCallback((_) => onHeight(height));
  }
}
