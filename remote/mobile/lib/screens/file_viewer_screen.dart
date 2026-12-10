// A file a pane showed the path of, brought over from the bridge's computer (`file.read`, a
// piece at a time, end-to-end encrypted like everything else) and shown: an image to pinch and
// pan, a video with playback controls (pinch and pan too), or text. The copy is kept in the app's
// temporary folder while the screen is open.

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:video_player/video_player.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../terminal/terminal_look.dart';

/// How much of a text file is brought over and shown.
const maxTextBytes = 2 * 1000 * 1000;

/// Through the relay, a big file is asked about first: it is slow there, and the server's
/// relayed bytes are limited (per day, and shared with everyone).
const _bigOverRelay = 8 * 1000 * 1000;

/// How a kind of file is shown in lists.
IconData remoteFileIcon(RemoteFileKind kind) => switch (kind) {
      RemoteFileKind.image => Icons.image_outlined,
      RemoteFileKind.video => Icons.movie_outlined,
      RemoteFileKind.text => Icons.description_outlined,
    };

/// Opens a file the bridge offered, in the viewer.
Future<void> openRemoteFile(BuildContext context, RemoteClient client, RemoteFile file) async {
  final size = file.kind == RemoteFileKind.text && file.size > maxTextBytes ? maxTextBytes : file.size;
  if (client.path == LinkPath.relay && size > _bigOverRelay) {
    final go = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text('Open ${formatBytes(size)} through the relay?'),
        content: const Text('There is no direct connection to the computer right now, so the file would '
            'come through the server: slowly, and out of a daily allowance of relayed data that a '
            'big file can use up (the terminal stops updating until the next day if it does).'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('CANCEL')),
          TextButton(onPressed: () => Navigator.pop(context, true), child: const Text('OPEN')),
        ],
      ),
    );
    if (go != true || !context.mounted) return;
  }
  await Navigator.push(context, MaterialPageRoute(builder: (_) => FileViewerScreen(client: client, file: file)));
}

class FileViewerScreen extends StatefulWidget {
  const FileViewerScreen({super.key, required this.client, required this.file});

  final RemoteClient client;
  final RemoteFile file;

  @override
  State<FileViewerScreen> createState() => _FileViewerScreenState();
}

class _FileViewerScreenState extends State<FileViewerScreen> {
  Directory? _folder;
  File? _local;
  int _done = 0;
  late int _total = _wanted;
  String? _problem;
  bool _cancelled = false;

  // what is shown, once it is here
  String? _text;
  bool _wrap = true;
  VideoPlayerController? _video;

  RemoteFile get file => widget.file;
  int get _wanted => file.kind == RemoteFileKind.text && file.size > maxTextBytes ? maxTextBytes : file.size;
  bool get _cut => file.kind == RemoteFileKind.text && file.size > maxTextBytes;

  @override
  void initState() {
    super.initState();
    _download();
  }

  @override
  void dispose() {
    _cancelled = true;
    _video?.dispose();
    final folder = _folder;
    if (folder != null) folder.delete(recursive: true).catchError((_) => folder);
    super.dispose();
  }

  void _retry() {
    setState(() {
      _problem = null;
      _done = 0;
    });
    _download();
  }

  Future<void> _download() async {
    try {
      final folder = _folder ??= await Directory.systemTemp.createTemp('zellij-file-');
      // (the name as on the computer, for the extension the players go by)
      final local = File('${folder.path}/${_safeName(file.name)}');
      await widget.client.download(
        file,
        local,
        limit: _wanted,
        cancelled: () => _cancelled,
        onProgress: (done, total) {
          if (mounted) {
            setState(() {
              _done = done;
              _total = total;
            });
          }
        },
      );
      if (!mounted) return;
      await _show(local);
    } catch (e) {
      if (!mounted || _cancelled) return;
      setState(() => _problem = 'Could not bring the file over: $e');
    }
  }

  static String _safeName(String name) {
    final safe = name.replaceAll(RegExp(r'[/\\:\x00]'), '_');
    return safe.isEmpty ? 'file' : safe;
  }

  Future<void> _show(File local) async {
    switch (file.kind) {
      case RemoteFileKind.image:
        setState(() => _local = local);
      case RemoteFileKind.text:
        final bytes = await local.readAsBytes();
        setState(() {
          _local = local;
          _text = utf8.decode(bytes, allowMalformed: true);
        });
      case RemoteFileKind.video:
        _video?.dispose();
        final video = VideoPlayerController.file(local);
        _video = video;
        try {
          await video.initialize();
        } catch (e) {
          if (mounted) setState(() => _problem = 'This phone cannot play this video (${file.extension}): $e');
          return;
        }
        if (!mounted) return;
        setState(() => _local = local);
        video.play();
    }
  }

  void _copyPath() {
    Clipboard.setData(ClipboardData(text: file.path));
    ScaffoldMessenger.of(context).showSnackBar(const SnackBar(content: Text('Copied the path')));
  }

  @override
  Widget build(BuildContext context) {
    return Theme(
      data: TerminalLook.material(Theme.of(context)),
      child: Scaffold(
        backgroundColor: TerminalLook.black,
        appBar: AppBar(
          backgroundColor: TerminalLook.black,
          title: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(file.name, overflow: TextOverflow.ellipsis),
            Text(
              '${formatBytes(file.size)} · ${file.path}',
              style: const TextStyle(fontSize: 12, color: TerminalLook.dim),
              overflow: TextOverflow.ellipsis,
            ),
          ]),
          actions: [
            if (_text != null)
              IconButton(
                tooltip: _wrap ? 'Do not wrap lines' : 'Wrap lines',
                icon: Icon(_wrap ? Icons.wrap_text : Icons.notes),
                onPressed: () => setState(() => _wrap = !_wrap),
              ),
            if (_text != null)
              IconButton(
                tooltip: 'Copy the text',
                icon: const Icon(Icons.copy),
                onPressed: () {
                  Clipboard.setData(ClipboardData(text: _text!));
                  ScaffoldMessenger.of(context).showSnackBar(const SnackBar(content: Text('Copied the text')));
                },
              ),
            IconButton(tooltip: 'Copy the path', icon: const Icon(Icons.link), onPressed: _copyPath),
          ],
        ),
        body: SafeArea(child: _body()),
      ),
    );
  }

  Widget _body() {
    if (_problem != null) {
      return Center(
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            Text(_problem!, textAlign: TextAlign.center),
            const SizedBox(height: 16),
            FilledButton.tonal(onPressed: _retry, child: const Text('Try again')),
          ]),
        ),
      );
    }
    final local = _local;
    if (local == null) return _progress();
    return switch (file.kind) {
      RemoteFileKind.image => ZoomPan(
          child: Image.file(
            local,
            fit: BoxFit.contain,
            errorBuilder: (context, error, _) =>
                Center(child: Text('This phone cannot show this image (${file.extension})')),
          ),
        ),
      RemoteFileKind.video => _VideoView(controller: _video!),
      RemoteFileKind.text => _textView(),
    };
  }

  Widget _progress() {
    final fraction = _total > 0 ? _done / _total : null;
    final relayed = widget.client.path == LinkPath.relay;
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(32),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          LinearProgressIndicator(value: fraction),
          const SizedBox(height: 12),
          Text('${formatBytes(_done)} of ${formatBytes(_total)}', style: const TextStyle(color: TerminalLook.dim)),
          if (relayed)
            const Padding(
              padding: EdgeInsets.only(top: 8),
              child: Text(
                'Through the relay: slower than a direct connection',
                style: TextStyle(color: TerminalLook.dim, fontSize: 12),
              ),
            ),
          const SizedBox(height: 16),
          TextButton(onPressed: () => Navigator.pop(context), child: const Text('CANCEL')),
        ]),
      ),
    );
  }

  Widget _textView() {
    const style = TextStyle(fontFamily: 'monospace', fontFamilyFallback: TerminalFonts.fallback, fontSize: 13, height: 1.3, color: Colors.white);
    final text = SelectableText(_text!, style: style);
    final body = SingleChildScrollView(
      padding: const EdgeInsets.all(12),
      child: _wrap
          ? text
          : SingleChildScrollView(scrollDirection: Axis.horizontal, child: text),
    );
    if (!_cut) return body;
    return Column(children: [
      MaterialBanner(
        backgroundColor: const Color(0xFF1C1C1C),
        content: Text('Showing the first ${formatBytes(maxTextBytes)} of ${formatBytes(file.size)}'),
        actions: const [SizedBox.shrink()],
      ),
      Expanded(child: body),
    ]);
  }
}

/// An image that came as bytes (eg. a screenshot in a Claude session), to pinch and pan.
class ImageBytesScreen extends StatelessWidget {
  const ImageBytesScreen({super.key, required this.bytes, required this.title});

  final Uint8List bytes;
  final String title;

  @override
  Widget build(BuildContext context) {
    return Theme(
      data: TerminalLook.material(Theme.of(context)),
      child: Scaffold(
        backgroundColor: TerminalLook.black,
        appBar: AppBar(backgroundColor: TerminalLook.black, title: Text(title)),
        body: SafeArea(
          child: ZoomPan(
            child: Image.memory(
              bytes,
              fit: BoxFit.contain,
              errorBuilder: (context, error, _) => const Center(child: Text('This phone cannot show this image')),
            ),
          ),
        ),
      ),
    );
  }
}

/// Two fingers zoom and pan (one pans once zoomed); a double tap zooms in there, or back out.
class ZoomPan extends StatefulWidget {
  const ZoomPan({super.key, required this.child});
  final Widget child;

  @override
  State<ZoomPan> createState() => _ZoomPanState();
}

class _ZoomPanState extends State<ZoomPan> with SingleTickerProviderStateMixin {
  final _transform = TransformationController();
  late final _animation = AnimationController(vsync: this, duration: const Duration(milliseconds: 200));
  Offset _tapped = Offset.zero;
  Animation<Matrix4>? _towards;

  @override
  void initState() {
    super.initState();
    _animation.addListener(() {
      final towards = _towards;
      if (towards != null) _transform.value = towards.value;
    });
  }

  @override
  void dispose() {
    _animation.dispose();
    _transform.dispose();
    super.dispose();
  }

  void _doubleTap() {
    final zoomed = _transform.value.getMaxScaleOnAxis() > 1.01;
    const scale = 3.0;
    final target = zoomed
        ? Matrix4.identity()
        : (Matrix4.identity()
          ..translateByDouble(-_tapped.dx * (scale - 1), -_tapped.dy * (scale - 1), 0, 1)
          ..scaleByDouble(scale, scale, 1, 1));
    _towards = Matrix4Tween(begin: _transform.value, end: target)
        .animate(CurvedAnimation(parent: _animation, curve: Curves.easeOut));
    _animation.forward(from: 0);
  }

  @override
  Widget build(BuildContext context) {
    return GestureDetector(
      onDoubleTapDown: (details) => _tapped = details.localPosition,
      onDoubleTap: _doubleTap,
      child: InteractiveViewer(
        transformationController: _transform,
        minScale: 1,
        maxScale: 12,
        child: SizedBox.expand(child: widget.child),
      ),
    );
  }
}

/// A video, zoomable, with its controls: play and pause, where it is (draggable), how long it
/// is, sound on or off. A tap shows or hides them.
class _VideoView extends StatefulWidget {
  const _VideoView({required this.controller});
  final VideoPlayerController controller;

  @override
  State<_VideoView> createState() => _VideoViewState();
}

class _VideoViewState extends State<_VideoView> {
  bool _controls = true;
  Timer? _hide;

  VideoPlayerController get video => widget.controller;

  @override
  void initState() {
    super.initState();
    _hideSoon();
  }

  @override
  void dispose() {
    _hide?.cancel();
    super.dispose();
  }

  void _hideSoon() {
    _hide?.cancel();
    _hide = Timer(const Duration(seconds: 3), () {
      if (mounted && video.value.isPlaying) setState(() => _controls = false);
    });
  }

  void _toggleControls() {
    setState(() => _controls = !_controls);
    if (_controls) _hideSoon();
  }

  void _playPause() {
    final value = video.value;
    if (value.isPlaying) {
      video.pause();
    } else {
      // (at the end: from the start again)
      if (value.position >= value.duration) video.seekTo(Duration.zero);
      video.play();
    }
    _hideSoon();
  }

  void _skip(Duration by) {
    final value = video.value;
    var to = value.position + by;
    if (to < Duration.zero) to = Duration.zero;
    if (to > value.duration) to = value.duration;
    video.seekTo(to);
    _hideSoon();
  }

  static String _time(Duration d) {
    final minutes = d.inMinutes.remainder(60).toString().padLeft(d.inHours > 0 ? 2 : 1, '0');
    final seconds = d.inSeconds.remainder(60).toString().padLeft(2, '0');
    return d.inHours > 0 ? '${d.inHours}:$minutes:$seconds' : '$minutes:$seconds';
  }

  @override
  Widget build(BuildContext context) {
    return Stack(fit: StackFit.expand, children: [
      GestureDetector(
        onTap: _toggleControls,
        child: ZoomPan(
          child: Center(
            child: AspectRatio(aspectRatio: video.value.aspectRatio, child: VideoPlayer(video)),
          ),
        ),
      ),
      Positioned(
        left: 0,
        right: 0,
        bottom: 0,
        child: IgnorePointer(
          ignoring: !_controls,
          child: AnimatedOpacity(
            opacity: _controls ? 1 : 0,
            duration: const Duration(milliseconds: 200),
            child: _controlBar(),
          ),
        ),
      ),
    ]);
  }

  Widget _controlBar() {
    return Container(
      padding: const EdgeInsets.fromLTRB(8, 24, 8, 8),
      decoration: const BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: [Colors.transparent, Colors.black87],
        ),
      ),
      child: ValueListenableBuilder<VideoPlayerValue>(
        valueListenable: video,
        builder: (context, value, _) {
          final duration = value.duration.inMilliseconds;
          final position = value.position.inMilliseconds.clamp(0, duration > 0 ? duration : 0);
          return Column(mainAxisSize: MainAxisSize.min, children: [
            Row(children: [
              Text(_time(value.position), style: const TextStyle(fontSize: 12)),
              Expanded(
                child: Slider(
                  value: duration > 0 ? position / duration : 0,
                  onChangeStart: (_) => _hide?.cancel(),
                  onChanged: duration > 0
                      ? (fraction) => video.seekTo(Duration(milliseconds: (fraction * duration).round()))
                      : null,
                  onChangeEnd: (_) => _hideSoon(),
                ),
              ),
              Text(_time(value.duration), style: const TextStyle(fontSize: 12)),
            ]),
            Row(mainAxisAlignment: MainAxisAlignment.center, children: [
              IconButton(
                tooltip: value.volume > 0 ? 'Sound off' : 'Sound on',
                icon: Icon(value.volume > 0 ? Icons.volume_up : Icons.volume_off),
                onPressed: () {
                  video.setVolume(value.volume > 0 ? 0 : 1);
                  _hideSoon();
                },
              ),
              IconButton(
                tooltip: 'Back 10 seconds',
                icon: const Icon(Icons.replay_10),
                onPressed: () => _skip(const Duration(seconds: -10)),
              ),
              IconButton.filledTonal(
                iconSize: 36,
                tooltip: value.isPlaying ? 'Pause' : 'Play',
                icon: Icon(value.isPlaying ? Icons.pause : Icons.play_arrow),
                onPressed: _playPause,
              ),
              IconButton(
                tooltip: 'Forward 10 seconds',
                icon: const Icon(Icons.forward_10),
                onPressed: () => _skip(const Duration(seconds: 10)),
              ),
              IconButton(
                tooltip: value.isLooping ? 'Do not loop' : 'Loop',
                icon: Icon(value.isLooping ? Icons.repeat_on : Icons.repeat),
                onPressed: () {
                  video.setLooping(!value.isLooping);
                  _hideSoon();
                },
              ),
            ]),
          ]);
        },
      ),
    );
  }
}
