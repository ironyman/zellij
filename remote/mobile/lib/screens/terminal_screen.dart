// A Zellij pane, attached: what it shows (streamed by `zellij subscribe` through the bridge) and
// what is typed into it, with the keys a phone keyboard lacks.

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:xterm/xterm.dart';

import '../api/client.dart';
import '../widgets.dart';

/// Keys a phone keyboard does not have, as the bytes a terminal sends for them.
const _keys = <(String, String)>[
  ('Esc', '\x1b'),
  ('Tab', '\t'),
  ('^C', '\x03'),
  ('↑', '\x1b[A'),
  ('↓', '\x1b[B'),
  ('←', '\x1b[D'),
  ('→', '\x1b[C'),
  ('⏎', '\r'),
  ('^D', '\x04'),
  ('^R', '\x12'),
  ('^L', '\x0c'),
  ('PgUp', '\x1b[5~'),
  ('PgDn', '\x1b[6~'),
];

class TerminalScreen extends StatefulWidget {
  const TerminalScreen({
    super.key,
    required this.client,
    required this.session,
    required this.paneId,
    required this.title,
    this.columns,
    this.rows,
  });

  final RemoteClient client;
  final String session;
  final String paneId;
  final String title;
  final int? columns;
  final int? rows;

  @override
  State<TerminalScreen> createState() => _TerminalScreenState();
}

class _TerminalScreenState extends State<TerminalScreen> {
  final _terminal = Terminal(maxLines: 2000);
  final _line = TextEditingController();
  PaneStream? _stream;
  StreamSubscription? _events;
  String? _problem;
  bool _fit = true;
  late int _columns = widget.columns ?? 100;

  // what is typed is sent in batches, since every send runs a Zellij command on the host
  final _typed = StringBuffer();
  Timer? _flush;

  @override
  void initState() {
    super.initState();
    _terminal.onOutput = _type;
    _attach();
  }

  Future<void> _attach() async {
    setState(() => _problem = null);
    try {
      final stream = await widget.client.attach(widget.session, widget.paneId);
      if (!mounted) {
        widget.client.detach(stream);
        return;
      }
      _stream = stream;
      _events = stream.events.listen(_onEvent);
    } on RequestError catch (e) {
      if (mounted) setState(() => _problem = e.message);
    }
  }

  void _onEvent(Map<String, dynamic> event) {
    if (event['kind'] == 'closed') {
      setState(() => _problem = 'The pane closed, or the connection was lost.');
      return;
    }
    final viewport = [for (final line in (event['viewport'] as List? ?? const [])) '$line'];
    if (viewport.isEmpty) return;
    if (widget.columns == null) {
      // (without the pane's size, as wide as its widest line)
      final widest = viewport.map(_visibleLength).fold(0, (a, b) => a > b ? a : b);
      if (widest > _columns) setState(() => _columns = widest);
    }
    if (_terminal.viewWidth != _columns || _terminal.viewHeight != viewport.length) {
      _terminal.resize(_columns, viewport.length);
    }
    // the whole screen, every time: home, clear, then the lines
    _terminal.write('\x1b[0m\x1b[H\x1b[2J${viewport.join('\x1b[0m\r\n')}');
  }

  static final _ansi = RegExp(r'\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07');
  int _visibleLength(String line) => line.replaceAll(_ansi, '').runes.length;

  void _type(String data) {
    _typed.write(data);
    _flush ??= Timer(const Duration(milliseconds: 40), _send);
  }

  void _send() {
    _flush = null;
    if (_typed.isEmpty) return;
    final data = _typed.toString();
    _typed.clear();
    widget.client.paneInput(widget.session, widget.paneId, data).catchError((Object e) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text('Not sent: $e')));
      }
    });
  }

  void _sendLine() {
    final text = _line.text;
    if (text.isEmpty) {
      _type('\r');
      return;
    }
    _line.clear();
    runRequest(context, () => widget.client.paneInput(widget.session, widget.paneId, '$text\r'));
  }

  @override
  void dispose() {
    _flush?.cancel();
    if (_typed.isNotEmpty) _send();
    _events?.cancel();
    final stream = _stream;
    if (stream != null) widget.client.detach(stream);
    _line.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        title: Text(widget.title.isEmpty ? widget.paneId : widget.title, overflow: TextOverflow.ellipsis),
        actions: [
          IconButton(
            tooltip: _fit ? 'Bigger text (scroll sideways)' : 'Fit to width',
            icon: Icon(_fit ? Icons.zoom_in : Icons.fit_screen),
            onPressed: () => setState(() => _fit = !_fit),
          ),
          PopupMenuButton<String>(
            onSelected: (value) {
              if (value == 'focus') {
                runRequest(context, () => widget.client.focusPane(widget.session, widget.paneId),
                    done: 'Focused in Zellij');
              }
              if (value == 'reattach') {
                _events?.cancel();
                if (_stream != null) widget.client.detach(_stream!);
                _attach();
              }
            },
            itemBuilder: (_) => const [
              PopupMenuItem(value: 'focus', child: Text('Focus this pane in Zellij')),
              PopupMenuItem(value: 'reattach', child: Text('Attach again')),
            ],
          ),
        ],
      ),
      body: SafeArea(
        child: Column(children: [
          if (_problem != null)
            MaterialBanner(
              content: Text(_problem!),
              actions: [TextButton(onPressed: _attach, child: const Text('Retry'))],
            ),
          Expanded(
            child: LayoutBuilder(builder: (context, constraints) {
              // monospace glyphs are about 0.6 of the font size wide
              final fitSize = (constraints.maxWidth / (_columns * 0.6)).clamp(4.0, 16.0);
              final fontSize = _fit ? fitSize : 13.0;
              final view = TerminalView(
                _terminal,
                autoResize: false,
                textStyle: TerminalStyle(fontSize: fontSize),
                keyboardType: TextInputType.text,
                cursorType: TerminalCursorType.underline,
              );
              if (_fit) return view;
              return SingleChildScrollView(
                scrollDirection: Axis.horizontal,
                child: SizedBox(width: _columns * fontSize * 0.6 + 16, child: view),
              );
            }),
          ),
          SizedBox(
            height: 44,
            child: ListView(
              scrollDirection: Axis.horizontal,
              padding: const EdgeInsets.symmetric(horizontal: 4),
              children: [
                for (final (label, bytes) in _keys)
                  Padding(
                    padding: const EdgeInsets.all(4),
                    child: OutlinedButton(
                      style: OutlinedButton.styleFrom(
                        padding: const EdgeInsets.symmetric(horizontal: 10),
                        minimumSize: const Size(40, 32),
                      ),
                      onPressed: () => _type(bytes),
                      child: Text(label),
                    ),
                  ),
              ],
            ),
          ),
          Padding(
            padding: const EdgeInsets.fromLTRB(8, 0, 8, 8),
            child: Row(children: [
              Expanded(
                child: TextField(
                  controller: _line,
                  autocorrect: false,
                  textInputAction: TextInputAction.send,
                  onSubmitted: (_) => _sendLine(),
                  decoration: const InputDecoration(
                    isDense: true,
                    hintText: 'Type a line, Enter sends it',
                    border: OutlineInputBorder(),
                  ),
                ),
              ),
              IconButton(onPressed: _sendLine, icon: const Icon(Icons.send)),
            ]),
          ),
        ]),
      ),
    );
  }
}
