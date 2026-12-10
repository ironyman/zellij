// A Zellij pane, attached: what it shows (streamed by `zellij subscribe` through the bridge) and
// what is typed into it: white on black, with extra keys (swiped aside for a
// line of text), and a drawer of the session's other panes. The pane keeps the size it has on
// the host, so it is fitted to the screen and can be pinched and panned.

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:xterm/xterm.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../terminal/extra_keys.dart';
import '../terminal/terminal_input.dart';
import '../terminal/terminal_look.dart';
import '../terminal/view_settings.dart';
import '../terminal/zoom_view.dart';
import '../widgets.dart';
import 'file_viewer_screen.dart';
import 'terminal_settings_screen.dart';
import 'zellij_screen.dart';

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

class _TerminalScreenState extends State<TerminalScreen> with WidgetsBindingObserver {
  final _terminal = Terminal(maxLines: 2000);
  final _terminalKey = GlobalKey<TerminalViewState>();
  final _zoomKey = GlobalKey<ZoomTerminalViewState>();
  final _scaffoldKey = GlobalKey<ScaffoldState>();
  final _inputFocus = FocusNode();
  late final _input = TerminalInput(terminal: _terminal, focusNode: _inputFocus);
  final _line = TextEditingController();
  final _lineFocus = FocusNode();
  final _toolbar = PageController();
  final _modifiers = Modifiers();
  final _settings = ViewSettings.instance;
  PaneStream? _stream;
  StreamSubscription? _events;
  String? _problem;
  bool _rendered = false;

  /// The link went down (or the bridge restarted): the pane is attached again once it is back.
  String? _reconnecting;

  /// The pane's size on the host.
  late int _columns = widget.columns ?? 0;
  late int _rows = widget.rows ?? 24;

  /// Zoomed away from the fit, and how far (for the title bar).
  bool _zoomed = false;
  double _zoom = 1;

  Future<List<ZellijPane>>? _panes;

  // [TerminalFit.resize]: the size that fits the screen, and the size the pane was asked for
  ({int columns, int rows})? _fits;
  ({int columns, int rows})? _asked;
  Size? _area;
  Timer? _resizeSoon;
  TerminalFit _attachedFit = TerminalFit.screen;

  // what is typed is sent in batches, since every send runs a Zellij command on the host
  final _typed = StringBuffer();
  Timer? _flush;

  @override
  void initState() {
    super.initState();
    _terminal.onOutput = (data) => _type(_modifiers.apply(data));
    _input.suggestions = _settings.keyboardSuggestions;
    _settings.addListener(_onSettings);
    WidgetsBinding.instance.addObserver(this);
    HardwareKeyboard.instance.addHandler(_onHardwareKey);
    _applySystemBars();
    // (attached once the view settings are known: with a size, or not, at the right text size)
    _settings.load().whenComplete(() {
      if (mounted && _stream == null && !_attaching) _attach();
    });
  }

  bool _attaching = false;

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    // back from elsewhere: the keyboard may have closed (or the screen turned) meanwhile, and the
    // tab on the host been resized by someone else - fitted again, once the layout has settled
    if (state == AppLifecycleState.resumed && _resizing) {
      _resizeSoon?.cancel();
      _resizeSoon = Timer(const Duration(milliseconds: 400), () => _resizeToFit(force: true));
    }
  }

  void _onSettings() {
    _applySystemBars();
    if (_input.suggestions != _settings.keyboardSuggestions) {
      _input.suggestions = _settings.keyboardSuggestions;
      _input.reopen();
    }
    // into or out of resizing: attached afresh, with or without a size
    final resizing = _settings.fit == TerminalFit.resize;
    if (resizing != (_attachedFit == TerminalFit.resize)) _reattach();
    setState(() {});
  }

  bool get _resizing => _settings.fit == TerminalFit.resize;

  /// What fits [area] at the chosen text size, when resizing: the pane follows it (a little
  /// after the last change, so that a keyboard sliding in does not resize it at every frame).
  void _fitTo(Size area) {
    if (area.isEmpty) return;
    _area = area;
    final cell = cellSize(_settings.textStyle);
    final fits = (
      columns: (area.width / cell.width).floor().clamp(20, 1000),
      rows: (area.height / cell.height).floor().clamp(5, 1000),
    );
    if (fits == _fits) return;
    // (kept up to date in every mode: switching to resizing attaches at the size of now)
    _fits = fits;
    if (!_resizing) return;
    _resizeSoon?.cancel();
    _resizeSoon = Timer(Duration(milliseconds: _stream == null && _asked == null ? 0 : 250), _resizeToFit);
  }

  /// With [force], asked for even when it is the size last asked for (the host may not have it:
  /// it was resized from elsewhere, or the request was lost).
  Future<void> _resizeToFit({bool force = false}) async {
    final fits = _fits;
    if (!mounted || !_resizing || fits == null || (fits == _asked && !force)) return;
    final stream = _stream;
    if (stream == null || _attachedFit != TerminalFit.resize) {
      // (the first size: attached with it)
      if (_problem == null && _stream == null && _asked == null && !_attaching) _attach();
      return;
    }
    _asked = fits;
    setState(() => _columns = fits.columns);
    try {
      await widget.client.resize(stream, fits.columns, fits.rows);
    } on RequestError catch (e) {
      // (asked for again at the next change, or once attached again)
      if (_asked == fits) _asked = null;
      if (mounted) setState(() => _problem = e.message);
    }
  }

  /// Fits the pane to the screen as it is now ([TerminalFit.resize]), from the menu.
  void _refit() {
    final area = _area;
    if (area != null) {
      _fits = null;
      _fitTo(area);
      _resizeSoon?.cancel();
    }
    if (_stream == null || _problem != null) {
      _reattach();
    } else {
      _resizeToFit(force: true);
    }
    final fits = _fits;
    if (fits != null) {
      ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Resized to ${fits.columns}×${fits.rows}'), duration: const Duration(seconds: 1)));
    }
  }

  void _applySystemBars() {
    SystemChrome.setEnabledSystemUIMode(_settings.fullScreen ? SystemUiMode.immersiveSticky : SystemUiMode.edgeToEdge);
  }

  Future<void> _attach() async {
    // resizing: attached once the screen's size is known (see [_fitTo])
    final fits = _resizing ? _fits : null;
    if (_resizing && fits == null) return;
    _attachedFit = _settings.fit;
    _asked = fits;
    setState(() {
      _problem = null;
      if (fits != null) _columns = fits.columns;
    });
    if (widget.columns == null && fits == null) _lookUpSize();
    _attaching = true;
    try {
      final stream = await widget.client.attach(widget.session, widget.paneId,
          columns: fits?.columns, rows: fits?.rows);
      if (!mounted) {
        widget.client.detach(stream);
        return;
      }
      _stream = stream;
      _events = stream.events.listen(_onEvent);
      // the screen (or the text size) changed while it was being attached: fitted to it now
      if (_attachedFit == TerminalFit.resize && _resizing && _fits != _asked) _resizeToFit();
    } on RequestError catch (e) {
      if (mounted) setState(() => _problem = e.message);
    } finally {
      _attaching = false;
    }
  }

  /// The pane's size, when it was not given, from the list of panes.
  Future<void> _lookUpSize() async {
    try {
      final panes = await (_panes ??= widget.client.panes(widget.session));
      final pane = panes.where((p) => p.id == widget.paneId).firstOrNull;
      if (pane != null && mounted && pane.columns > _columns) setState(() => _columns = pane.columns);
    } catch (_) {
      _panes = null;
    }
  }

  void _onEvent(Map<String, dynamic> event) {
    switch (event['kind']) {
      case 'closed':
        final error = event['error'];
        setState(() {
          _stream = null;
          _reconnecting = null;
          _problem = error is String ? 'Could not attach again: $error' : 'The pane closed.';
        });
        return;
      case 'reconnecting':
        setState(() => _reconnecting = '${event['reason'] ?? 'reconnecting'}');
        return;
      case 'reattached':
        setState(() {
          _reconnecting = null;
          _problem = null;
        });
        // (attached at the size last asked for; the screen may have changed since - eg. the
        // keyboard closed while the link was down)
        if (_attachedFit == TerminalFit.resize) _resizeToFit(force: true);
        return;
    }
    final viewport = [for (final line in (event['viewport'] as List? ?? const [])) '$line'];
    if (viewport.isEmpty) return;
    // (without the pane's size, as wide as its widest line; resized, the size asked for)
    final widest = viewport.map(_visibleLength).fold(0, (a, b) => a > b ? a : b);
    final asked = _attachedFit == TerminalFit.resize ? _asked : null;
    // (resizing: the size asked for - or wider, for a render from before the host took it, so that
    // it shows as it is rather than wrapped)
    final columns = asked != null
        ? (widest > asked.columns ? widest : asked.columns)
        : (widest > _columns ? widest : _columns);
    if (columns != _columns || viewport.length != _rows || !_rendered) {
      setState(() {
        _columns = columns;
        _rows = viewport.length;
        _rendered = true;
      });
    }
    if (_terminal.viewWidth != _columns || _terminal.viewHeight != _rows) _terminal.resize(_columns, _rows);
    // the whole screen, every time: home, clear, then the lines, then the cursor where it is in
    // the pane (hidden when the pane hides it, or the host does not say where it is)
    final cursor = event['cursor'];
    final x = cursor is Map ? cursor['x'] : null;
    final y = cursor is Map ? cursor['y'] : null;
    final showCursor = x is int && y is int && x < _columns && y < _rows;
    _terminal.write('\x1b[0m\x1b[H\x1b[2J${viewport.join('\x1b[0m\r\n')}\x1b[0m'
        '${showCursor ? '\x1b[${y + 1};${x + 1}H\x1b[?25h' : '\x1b[?25l'}');
  }

  static final _ansi = RegExp(r'\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07');
  int _visibleLength(String line) => line.replaceAll(_ansi, '').runes.length;

  void _type(String data) {
    if (data.isEmpty) return;
    // (not from the keyboard's text: the line it has no longer matches the terminal's)
    if (!_input.sending) _input.reset();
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

  /// An extra key (or a volume button, or a double tap) pressed: what it sends, with CTRL and ALT
  /// applied, or what it does.
  void _press(ExtraKey key) {
    if (key.isModifier) {
      _modifiers.tap(key);
      return;
    }
    switch (key.action) {
      case KeyAction.keyboard:
        _toggleKeyboard();
      case KeyAction.paste:
        _paste();
      case null:
        _type(_modifiers.encode(key));
    }
  }

  /// The volume buttons, when the settings give them a key (and this screen is on top).
  bool _onHardwareKey(KeyEvent event) {
    final GestureAction action;
    if (event.logicalKey == LogicalKeyboardKey.audioVolumeUp) {
      action = _settings.volumeUp;
    } else if (event.logicalKey == LogicalKeyboardKey.audioVolumeDown) {
      action = _settings.volumeDown;
    } else {
      return false;
    }
    final key = action.key;
    if (key == null || !mounted || !(ModalRoute.of(context)?.isCurrent ?? false)) return false;
    if (event is KeyDownEvent || (event is KeyRepeatEvent && key.repeat)) {
      if (_settings.haptics) HapticFeedback.lightImpact();
      _press(key);
    }
    return true;
  }

  void _sendLine() {
    final text = _line.text;
    _line.clear();
    _type(text.isEmpty ? '\r' : '$text\r');
    _lineFocus.requestFocus();
  }

  void _toggleKeyboard() {
    if (_input.isOpen && MediaQuery.viewInsetsOf(context).bottom > 0) {
      _input.close();
    } else {
      _input.open();
    }
  }

  /// The text of the screen, without trailing spaces.
  List<String> _screenLines() {
    final lines = _terminal.buffer.lines;
    return [for (var i = 0; i < lines.length; i++) lines[i].getText().trimRight()];
  }

  void _copy(String text, String what) {
    Clipboard.setData(ClipboardData(text: text));
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text('Copied $what'), duration: const Duration(seconds: 1)));
  }

  Future<void> _paste() async {
    final data = await Clipboard.getData(Clipboard.kTextPlain);
    final text = data?.text;
    if (text != null && text.isNotEmpty) _type(text.replaceAll('\r\n', '\r').replaceAll('\n', '\r'));
  }

  void _reattach() {
    _events?.cancel();
    if (_stream != null) widget.client.detach(_stream!);
    _stream = null;
    _asked = null;
    _reconnecting = null;
    if (!_resizing) _columns = widget.columns ?? 0;
    _attach();
  }

  @override
  void dispose() {
    _flush?.cancel();
    _resizeSoon?.cancel();
    if (_typed.isNotEmpty) _send();
    _events?.cancel();
    final stream = _stream;
    if (stream != null) widget.client.detach(stream);
    _settings.removeListener(_onSettings);
    WidgetsBinding.instance.removeObserver(this);
    HardwareKeyboard.instance.removeHandler(_onHardwareKey);
    _input.dispose();
    _inputFocus.dispose();
    if (_settings.fullScreen) SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge);
    _line.dispose();
    _lineFocus.dispose();
    _toolbar.dispose();
    _modifiers.dispose();
    super.dispose();
  }

  // the long press menu

  Future<void> _showMenu(int row, int column) async {
    final lines = _screenLines();
    final line = row < lines.length ? lines[row] : '';
    final urls = _urls.allMatches(lines.join('\n')).map((m) => m.group(0)!).toSet().toList();
    // the files the screen shows the paths of, as the bridge finds them (where it was pressed first)
    final files = widget.client.findFiles(widget.session, widget.paneId, row: row, column: column);
    final action = await showModalBottomSheet<String>(
      context: context,
      showDragHandle: true,
      builder: (context) => SafeArea(
        child: ListView(shrinkWrap: true, children: [
          _FilesFound(files: files, onPick: (index) => Navigator.pop(context, 'file:$index')),
          if (line.isNotEmpty)
            ListTile(
              leading: const Icon(Icons.short_text),
              title: const Text('Copy line'),
              subtitle: Text(line, maxLines: 1, overflow: TextOverflow.ellipsis, style: _mono(12)),
              onTap: () => Navigator.pop(context, 'line'),
            ),
          ListTile(
            leading: const Icon(Icons.copy_all),
            title: const Text('Copy screen'),
            onTap: () => Navigator.pop(context, 'screen'),
          ),
          ListTile(
            leading: const Icon(Icons.content_paste),
            title: const Text('Paste'),
            onTap: () => Navigator.pop(context, 'paste'),
          ),
          if (urls.isNotEmpty)
            ListTile(
              leading: const Icon(Icons.link),
              title: Text(urls.length == 1 ? 'Copy URL' : 'Copy a URL (${urls.length})'),
              subtitle: urls.length == 1 ? Text(urls.first, maxLines: 1, overflow: TextOverflow.ellipsis) : null,
              onTap: () => Navigator.pop(context, 'urls'),
            ),
          const Divider(),
          if (_resizing)
            ListTile(
              leading: const Icon(Icons.fit_screen),
              title: const Text('Resize to fit'),
              onTap: () => Navigator.pop(context, 'refit'),
            ),
          ListTile(
            leading: const Icon(Icons.tune),
            title: const Text('View'),
            subtitle: Text('${_settings.fit.label} · text ${_settings.fontSize.round()}'),
            onTap: () => Navigator.pop(context, 'view'),
          ),
          ListTile(
            leading: const Icon(Icons.center_focus_strong),
            title: const Text('Focus this pane in Zellij'),
            onTap: () => Navigator.pop(context, 'focus'),
          ),
          ListTile(
            leading: const Icon(Icons.sync),
            title: const Text('Attach again'),
            onTap: () => Navigator.pop(context, 'reattach'),
          ),
        ]),
      ),
    );
    if (!mounted) return;
    if (action != null && action.startsWith('file:')) {
      final index = int.parse(action.substring(5));
      final found = await files;
      if (!mounted) return;
      if (index == _FilesFound.more) {
        final picked = await _pickFile(found);
        if (picked != null && mounted) openRemoteFile(context, widget.client, picked);
      } else {
        openRemoteFile(context, widget.client, found[index]);
      }
      return;
    }
    switch (action) {
      case 'line':
        _copy(line, 'the line');
      case 'screen':
        _copy(lines.join('\n').trimRight(), 'the screen');
      case 'paste':
        _paste();
      case 'urls':
        if (urls.length == 1) {
          _copy(urls.first, 'the URL');
        } else {
          final url = await showModalBottomSheet<String>(
            context: context,
            showDragHandle: true,
            builder: (context) => SafeArea(
              child: ListView(shrinkWrap: true, children: [
                for (final url in urls)
                  ListTile(title: Text(url, style: _mono(13)), onTap: () => Navigator.pop(context, url)),
              ]),
            ),
          );
          if (url != null && mounted) _copy(url, 'the URL');
        }
      case 'view':
        _showViewSettings();
      case 'focus':
        runRequest(context, () => widget.client.focusPane(widget.session, widget.paneId), done: 'Focused in Zellij');
      case 'reattach':
        _reattach();
      case 'refit':
        _refit();
    }
  }

  Future<RemoteFile?> _pickFile(List<RemoteFile> files) => showModalBottomSheet<RemoteFile>(
        context: context,
        showDragHandle: true,
        isScrollControlled: true,
        builder: (context) => SafeArea(
          child: ConstrainedBox(
            constraints: BoxConstraints(maxHeight: MediaQuery.sizeOf(context).height * 0.7),
            child: ListView(shrinkWrap: true, children: [
              for (final file in files) _FilesFound.tile(file, () => Navigator.pop(context, file)),
            ]),
          ),
        ),
      );

  static final _urls = RegExp(r'''(?:https?|ftp|file)://[^\s<>"'`]+[^\s<>"'`.,;:!?)\]}]''');

  // view settings

  void _showViewSettings() {
    showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      builder: (context) => ListenableBuilder(
        listenable: _settings,
        builder: (context, _) => SafeArea(
          child: Padding(
            padding: const EdgeInsets.fromLTRB(20, 0, 20, 16),
            child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.stretch, children: [
              Text('Pane size $_columns×$_rows', style: Theme.of(context).textTheme.titleMedium),
              const SizedBox(height: 4),
              Text(
                _resizing
                    ? 'The pane is resized on the host to fit this screen at the text size below, as if '
                        'Zellij were attached from a terminal this size: the tab on the computer shrinks to it '
                        'while you are here.'
                    : 'The pane keeps its size on the host. Pinch to zoom, drag to pan, double-tap to zoom in or back.',
                style: TextStyle(color: TerminalLook.dim, fontSize: 13),
              ),
              const SizedBox(height: 16),
              SegmentedButton<TerminalFit>(
                showSelectedIcon: false,
                segments: const [
                  ButtonSegment(value: TerminalFit.screen, icon: Icon(Icons.fit_screen), label: Text('Screen')),
                  ButtonSegment(value: TerminalFit.width, icon: Icon(Icons.swap_horiz), label: Text('Width')),
                  ButtonSegment(value: TerminalFit.original, icon: Icon(Icons.crop_original), label: Text('Original')),
                  ButtonSegment(value: TerminalFit.resize, icon: Icon(Icons.aspect_ratio), label: Text('Resize')),
                ],
                selected: {_settings.fit},
                onSelectionChanged: (fit) => _setFit(fit.first),
              ),
              const SizedBox(height: 16),
              Row(children: [
                Text(_resizing ? 'Text size' : 'Original text size'),
                Expanded(
                  child: Slider(
                    value: _settings.fontSize,
                    min: 8,
                    max: 28,
                    divisions: 20,
                    label: '${_settings.fontSize.round()}',
                    onChanged: (size) => _settings.update((s) => s.fontSize = size),
                  ),
                ),
                SizedBox(width: 24, child: Text('${_settings.fontSize.round()}', textAlign: TextAlign.end)),
              ]),
              const SizedBox(height: 8),
              const Text('Extra keys'),
              const SizedBox(height: 8),
              SegmentedButton<int>(
                showSelectedIcon: false,
                segments: const [
                  ButtonSegment(value: 0, label: Text('Off')),
                  ButtonSegment(value: 1, label: Text('One row')),
                  ButtonSegment(value: 2, label: Text('Two rows')),
                ],
                selected: {_settings.keyRows},
                onSelectionChanged: (rows) => _settings.update((s) => s.keyRows = rows.first),
              ),
              const SizedBox(height: 8),
              SwitchListTile(
                contentPadding: EdgeInsets.zero,
                title: const Text('Full screen'),
                subtitle: const Text('No title bar or system bars. Swipe from the left edge for the menu.'),
                value: _settings.fullScreen,
                onChanged: (on) => _settings.update((s) => s.fullScreen = on),
              ),
              ListTile(
                contentPadding: EdgeInsets.zero,
                leading: const Icon(Icons.settings_outlined),
                title: const Text('All terminal settings'),
                subtitle: const Text('Key groups, colors, cursor, gestures, volume buttons, keyboard'),
                trailing: const Icon(Icons.chevron_right),
                onTap: () {
                  Navigator.pop(context);
                  _openTerminalSettings();
                },
              ),
            ]),
          ),
        ),
      ),
    );
  }

  void _openTerminalSettings() {
    _input.close();
    Navigator.push(context, MaterialPageRoute<void>(builder: (_) => const TerminalSettingsScreen()));
  }

  void _setFit(TerminalFit fit) {
    if (fit == _settings.fit) {
      _zoomKey.currentState?.reset();
    } else {
      _settings.update((s) => s.fit = fit);
    }
  }

  /// Screen, then width, then original, then screen again (or back to the fit, once zoomed).
  void _cycleFit() {
    if (_zoomed) {
      _zoomKey.currentState?.reset();
      return;
    }
    _setFit(TerminalFit.values[(_settings.fit.index + 1) % TerminalFit.values.length]);
  }

  // the drawer: the main screen's, with this pane highlighted

  /// Opens another pane in place of this one.
  void _openPane(String session, ZellijPane pane) {
    Navigator.pushReplacement(
      context,
      PageRouteBuilder(
        transitionDuration: Duration.zero,
        reverseTransitionDuration: Duration.zero,
        pageBuilder: (_, _, _) => TerminalScreen(
          client: widget.client,
          session: session,
          paneId: pane.id,
          title: pane.title,
          columns: pane.columns,
          rows: pane.rows,
        ),
      ),
    );
  }

  Widget _drawer() {
    return Theme(
      // (the app's own look: this context is above the terminal's theme)
      data: Theme.of(context),
      child: ZellijDrawer(
        client: widget.client,
        current: (session: widget.session, pane: widget.paneId),
        onOpen: _openPane,
        actions: [
          TextButton.icon(
            icon: const Icon(Icons.tune, size: 18),
            label: const Text('View'),
            onPressed: () {
              Navigator.pop(context);
              _showViewSettings();
            },
          ),
          TextButton.icon(
            icon: const Icon(Icons.keyboard_outlined, size: 18),
            label: const Text('Keyboard'),
            onPressed: () {
              Navigator.pop(context);
              _toggleKeyboard();
            },
          ),
        ],
      ),
    );
  }

  // the title bar: slim and black

  Widget _titleBar() {
    final title = widget.title.isEmpty ? widget.paneId : widget.title;
    final size = _columns > 0 ? '$_columns×$_rows' : '…';
    final fit = _zoomed ? '${(_zoom * 100).round()}%' : _settings.fit.label.toLowerCase();
    return SizedBox(
      height: 44,
      child: Row(children: [
        IconButton(
          tooltip: 'Panes',
          icon: const Icon(Icons.menu, color: TerminalLook.white, size: 22),
          onPressed: () => _scaffoldKey.currentState?.openDrawer(),
        ),
        Expanded(
          child: Column(mainAxisAlignment: MainAxisAlignment.center, crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(title, maxLines: 1, overflow: TextOverflow.ellipsis, style: _mono(14)),
            Text('${widget.session} · $size · $fit',
                maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(color: TerminalLook.dim, fontSize: 11)),
          ]),
        ),
        IconButton(
          tooltip: _zoomed ? 'Back to ${_settings.fit.label.toLowerCase()}' : 'Fit: ${_settings.fit.label}',
          icon: Icon(
            _zoomed
                ? Icons.zoom_out_map
                : switch (_settings.fit) {
                    TerminalFit.screen => Icons.fit_screen,
                    TerminalFit.width => Icons.swap_horiz,
                    TerminalFit.original => Icons.crop_original,
                    TerminalFit.resize => Icons.aspect_ratio,
                  },
            color: TerminalLook.white,
            size: 22,
          ),
          onPressed: _cycleFit,
        ),
        IconButton(
          tooltip: 'Keyboard',
          icon: const Icon(Icons.keyboard_outlined, color: TerminalLook.white, size: 22),
          onPressed: _toggleKeyboard,
        ),
        PopupMenuButton<String>(
          tooltip: 'More',
          icon: const Icon(Icons.more_vert, color: TerminalLook.white, size: 22),
          onSelected: (action) => switch (action) {
            'refit' => _refit(),
            'paste' => _paste(),
            'reattach' => _reattach(),
            'settings' => _openTerminalSettings(),
            _ => _showViewSettings(),
          },
          itemBuilder: (context) => [
            if (_resizing)
              const PopupMenuItem(
                value: 'refit',
                child: ListTile(leading: Icon(Icons.fit_screen), title: Text('Resize to fit')),
              ),
            const PopupMenuItem(
              value: 'paste',
              child: ListTile(leading: Icon(Icons.content_paste), title: Text('Paste')),
            ),
            const PopupMenuItem(
              value: 'reattach',
              child: ListTile(leading: Icon(Icons.sync), title: Text('Attach again')),
            ),
            const PopupMenuItem(
              value: 'view',
              child: ListTile(leading: Icon(Icons.tune), title: Text('View settings')),
            ),
            const PopupMenuItem(
              value: 'settings',
              child: ListTile(leading: Icon(Icons.settings_outlined), title: Text('Terminal settings')),
            ),
          ],
        ),
      ]),
    );
  }

  Widget _toolbarPages() {
    final style = _settings.keyBarStyle;
    final pages = keyPages(_settings.keyGroups, _settings.keyRows, _settings.groupsPerRow);
    final height = style.rowHeight * (pages.isEmpty ? 1 : pages.first.length);
    final input = Padding(
      padding: const EdgeInsets.symmetric(horizontal: 8),
      child: Row(children: [
        Expanded(
          child: TextField(
            controller: _line,
            focusNode: _lineFocus,
            autocorrect: _settings.keyboardSuggestions,
            enableSuggestions: _settings.keyboardSuggestions,
            textInputAction: TextInputAction.send,
            onSubmitted: (_) => _sendLine(),
            style: _mono(14),
            cursorColor: TerminalLook.white,
            decoration: const InputDecoration(
              isDense: true,
              border: InputBorder.none,
              hintText: 'Type a line, Enter sends it',
              hintStyle: TextStyle(color: Color(0xFF5A5A5A)),
            ),
          ),
        ),
        IconButton(
          visualDensity: VisualDensity.compact,
          onPressed: _sendLine,
          icon: const Icon(Icons.keyboard_return, color: TerminalLook.white, size: 20),
        ),
      ]),
    );
    // without extra keys, the line is all there is
    if (pages.isEmpty) return SizedBox(height: height, child: input);
    return SizedBox(
      height: height,
      child: Stack(children: [
        PageView(
          controller: _toolbar,
          children: [
            for (final page in pages)
              Align(
                alignment: Alignment.topCenter,
                child: ExtraKeysBar(rows: page, modifiers: _modifiers, onPress: _press, style: style),
              ),
            input,
          ],
        ),
        // (faint dots: a page for each, the line to type last)
        Positioned(
          right: 3,
          bottom: 3,
          child: IgnorePointer(
            child: AnimatedBuilder(
              animation: _toolbar,
              builder: (context, _) {
                final page = _toolbar.hasClients ? (_toolbar.page ?? 0).round() : 0;
                return Row(children: [
                  for (var i = 0; i <= pages.length; i++)
                    Container(
                      width: 3,
                      height: 3,
                      margin: const EdgeInsets.only(left: 2),
                      decoration: BoxDecoration(
                        shape: BoxShape.circle,
                        color: i == page ? const Color(0xFF8A8A8A) : const Color(0xFF3A3A3A),
                      ),
                    ),
                ]);
              },
            ),
          ),
        ),
      ]),
    );
  }

  static TextStyle _mono(double size) =>
      TextStyle(fontFamily: 'monospace', fontFamilyFallback: TerminalFonts.fallback, fontSize: size, color: TerminalLook.white, height: 1.25);

  @override
  Widget build(BuildContext context) {
    final theme = TerminalLook.material(Theme.of(context));
    return Theme(
      data: theme,
      child: AnnotatedRegion<SystemUiOverlayStyle>(
        value: SystemUiOverlayStyle.light.copyWith(
          statusBarColor: TerminalLook.black,
          systemNavigationBarColor: TerminalLook.black,
        ),
        child: Scaffold(
          key: _scaffoldKey,
          backgroundColor: TerminalLook.black,
          drawer: _drawer(),
          drawerEdgeDragWidth: 24,
          body: SafeArea(
            top: !_settings.fullScreen,
            bottom: !_settings.fullScreen,
            child: Column(children: [
              if (!_settings.fullScreen) _titleBar(),
              if (_reconnecting != null && _problem == null)
                Container(
                  width: double.infinity,
                  color: const Color(0xFF1C1C1C),
                  padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 4),
                  child: Row(children: [
                    const SizedBox(
                      width: 12,
                      height: 12,
                      child: CircularProgressIndicator(strokeWidth: 1.5, color: TerminalLook.dim),
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        'Reconnecting (${_reconnecting!}): the pane comes back by itself',
                        style: const TextStyle(color: TerminalLook.dim, fontSize: 12),
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  ]),
                ),
              if (_problem != null)
                MaterialBanner(
                  backgroundColor: const Color(0xFF1C1C1C),
                  content: Text(_problem!),
                  actions: [TextButton(onPressed: _reattach, child: const Text('RETRY'))],
                ),
              Expanded(
                child: Padding(
                  // a little room at the sides
                  padding: const EdgeInsets.symmetric(horizontal: 3),
                  child: LayoutBuilder(builder: (context, area) {
                    final size = area.biggest;
                    WidgetsBinding.instance.addPostFrameCallback((_) {
                      if (mounted) _fitTo(size);
                    });
                    return Stack(fit: StackFit.expand, children: [
                    if (_columns > 0)
                      ZoomTerminalView(
                        key: _zoomKey,
                        terminal: _terminal,
                        terminalKey: _terminalKey,
                        focusNode: _inputFocus,
                        columns: _columns,
                        rows: _rows,
                        fit: _settings.fit,
                        style: _settings.textStyle,
                        theme: _settings.colors.theme,
                        cursorType: _settings.cursor.type,
                        zoomOnDoubleTap: _settings.doubleTap == GestureAction.zoom,
                        onDoubleTap: switch (_settings.doubleTap.key) {
                          final key? => () => _press(key),
                          null => null,
                        },
                        onTap: _input.open,
                        onLongPress: (row, column, _) {
                          HapticFeedback.mediumImpact();
                          _showMenu(row, column);
                        },
                        onZoomChanged: (scale, fitted) {
                          if (mounted && (_zoomed != !fitted || _zoom != scale)) {
                            setState(() {
                              _zoomed = !fitted;
                              _zoom = scale;
                            });
                          }
                        },
                      ),
                    if (!_rendered && _problem == null)
                      const Center(
                        child: SizedBox(
                          width: 22,
                          height: 22,
                          child: CircularProgressIndicator(strokeWidth: 2, color: TerminalLook.dim),
                        ),
                      ),
                    ]);
                  }),
                ),
              ),
              _toolbarPages(),
            ]),
          ),
        ),
      ),
    );
  }
}

/// The files the screen shows the paths of, at the top of the long press menu: the few nearest
/// where it was pressed, and the others a tap away. Nothing when there are none.
class _FilesFound extends StatelessWidget {
  const _FilesFound({required this.files, required this.onPick});

  final Future<List<RemoteFile>> files;

  /// An index into the files, or [more].
  final void Function(int index) onPick;

  static const more = -1;
  static const _shown = 3;

  static Widget tile(RemoteFile file, VoidCallback onTap) => ListTile(
        leading: Icon(remoteFileIcon(file.kind)),
        title: Text('Open ${file.name}', maxLines: 1, overflow: TextOverflow.ellipsis),
        subtitle: Text('${formatBytes(file.size)} · ${file.path}', maxLines: 1, overflow: TextOverflow.ellipsis),
        onTap: onTap,
      );

  @override
  Widget build(BuildContext context) {
    return FutureBuilder<List<RemoteFile>>(
      future: files,
      builder: (context, snapshot) {
        if (snapshot.connectionState != ConnectionState.done) {
          return const ListTile(
            dense: true,
            leading: SizedBox(
              width: 24,
              child: Center(
                child: SizedBox(width: 16, height: 16, child: CircularProgressIndicator(strokeWidth: 1.5)),
              ),
            ),
            title: Text('Looking for files on the screen…', style: TextStyle(color: TerminalLook.dim)),
          );
        }
        if (snapshot.hasError) {
          final error = '${snapshot.error}';
          // (a bridge from before files says so; other failures are not worth the menu's room)
          if (!error.contains('unknown method') && !error.contains('turned off')) return const SizedBox.shrink();
          return ListTile(
            dense: true,
            leading: const Icon(Icons.info_outline, color: TerminalLook.dim),
            title: Text(
              error.contains('turned off')
                  ? 'Opening files is turned off on the computer'
                  : 'Update Zellij on the computer to open the files the screen shows',
              style: const TextStyle(color: TerminalLook.dim),
            ),
          );
        }
        final found = snapshot.data ?? const [];
        if (found.isEmpty) return const SizedBox.shrink();
        return Column(mainAxisSize: MainAxisSize.min, children: [
          for (var i = 0; i < found.length && i < _shown; i++) tile(found[i], () => onPick(i)),
          if (found.length > _shown)
            ListTile(
              leading: const Icon(Icons.folder_open),
              title: Text('All files on the screen (${found.length})'),
              onTap: () => onPick(more),
            ),
          const Divider(),
        ]);
      },
    );
  }
}
