// Terminal settings: the extra keys (groups of up to four keys, reordered, added, changed and
// removed, each key with what a swipe up on it sends), the look of the terminal (colors, text,
// cursor, fit), gestures and the volume buttons, and the keyboard. Opened from the Settings tab
// and from a pane. Every change is kept at once, and an open pane follows it.

import 'package:flutter/material.dart';

import '../terminal/color_schemes.dart';
import '../terminal/extra_keys.dart';
import '../terminal/terminal_look.dart';
import '../terminal/view_settings.dart';

class TerminalSettingsScreen extends StatefulWidget {
  const TerminalSettingsScreen({super.key});

  @override
  State<TerminalSettingsScreen> createState() => _TerminalSettingsScreenState();
}

class _TerminalSettingsScreenState extends State<TerminalSettingsScreen> {
  final _settings = ViewSettings.instance;

  @override
  void initState() {
    super.initState();
    _settings.load();
  }

  Widget _heading(BuildContext context, String text) => Padding(
        padding: const EdgeInsets.fromLTRB(16, 24, 16, 4),
        child: Text(text, style: Theme.of(context).textTheme.labelLarge?.copyWith(color: Theme.of(context).colorScheme.primary)),
      );

  Widget _note(BuildContext context, String text) => Padding(
        padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
        child: Text(text, style: Theme.of(context).textTheme.bodySmall),
      );

  /// A label, and a choice under it.
  Widget _choice<T>(BuildContext context, String label, List<(T, String)> options, T selected, ValueChanged<T> onChanged) {
    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 8, 16, 8),
      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Text(label, style: Theme.of(context).textTheme.bodyLarge),
        const SizedBox(height: 8),
        SegmentedButton<T>(
          showSelectedIcon: false,
          segments: [for (final (value, text) in options) ButtonSegment(value: value, label: Text(text))],
          selected: {selected},
          onSelectionChanged: (values) => onChanged(values.first),
        ),
      ]),
    );
  }

  Widget _slider(BuildContext context, String label, double value, double min, double max, int divisions,
      String Function(double) shown, ValueChanged<double> onChanged) {
    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 4, 8, 0),
      child: Row(children: [
        SizedBox(width: 96, child: Text(label, style: Theme.of(context).textTheme.bodyLarge)),
        Expanded(
          child: Slider(
            value: value.clamp(min, max),
            min: min,
            max: max,
            divisions: divisions,
            label: shown(value),
            onChanged: onChanged,
          ),
        ),
        SizedBox(width: 36, child: Text(shown(value), textAlign: TextAlign.end)),
      ]),
    );
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('Terminal')),
      body: ListenableBuilder(
        listenable: _settings,
        builder: (context, _) {
          final s = _settings;
          return ListView(padding: const EdgeInsets.only(bottom: 48), children: [
            const _Preview(),
            _heading(context, 'Extra keys'),
            _note(context, 'The keys a phone keyboard lacks, in groups of up to four under the terminal. '
                'The bar shows a page of groups; swipe it sideways for the next page, and last for a line '
                'to type. Hold CTRL or ALT to keep it on; swipe up on a key for its second key.'),
            _choice<int>(context, 'Rows', const [(0, 'Off'), (1, 'One'), (2, 'Two')], s.keyRows,
                (rows) => s.update((s) => s.keyRows = rows)),
            if (s.keyRows > 0) ...[
              _choice<int>(context, 'Groups in a row', const [(1, 'One'), (2, 'Two'), (3, 'Three')], s.groupsPerRow,
                  (count) => s.update((s) => s.groupsPerRow = count)),
              _choice<KeyHeight>(context, 'Key height', [for (final h in KeyHeight.values) (h, h.label)], s.keyHeight,
                  (height) => s.update((s) => s.keyHeight = height)),
            ],
            const _GroupList(),
            ListTile(
              leading: const Icon(Icons.add),
              title: const Text('Add a group'),
              onTap: () => Navigator.push(context, MaterialPageRoute<void>(builder: (_) => const _GroupEditor(index: null))),
            ),
            ListTile(
              leading: const Icon(Icons.restore),
              title: const Text('Reset the groups'),
              onTap: () => _resetGroups(context),
            ),
            _choice<KeyRepeat>(context, 'Held keys repeat', [for (final r in KeyRepeat.values) (r, r.label)], s.keyRepeat,
                (repeat) => s.update((s) => s.keyRepeat = repeat)),
            SwitchListTile(
              title: const Text('Vibrate on keys'),
              value: s.haptics,
              onChanged: (on) => s.update((s) => s.haptics = on),
            ),
            _heading(context, 'Appearance'),
            const _SchemePicker(),
            _slider(context, 'Text size', s.fontSize, 8, 28, 20, (v) => '${v.round()}',
                (size) => s.update((s) => s.fontSize = size)),
            _slider(context, 'Line spacing', s.lineHeight, 1.0, 1.6, 6, (v) => v.toStringAsFixed(1),
                (height) => s.update((s) => s.lineHeight = (height * 10).round() / 10)),
            _choice<CursorStyle>(context, 'Cursor', [for (final c in CursorStyle.values) (c, c.label)], s.cursor,
                (cursor) => s.update((s) => s.cursor = cursor)),
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 8, 16, 0),
              child: Text('Fit', style: Theme.of(context).textTheme.bodyLarge),
            ),
            RadioGroup<TerminalFit>(
              groupValue: s.fit,
              onChanged: (fit) => s.update((s) => s.fit = fit ?? s.fit),
              child: Column(children: [
                for (final fit in TerminalFit.values)
                  RadioListTile<TerminalFit>(
                    dense: true,
                    value: fit,
                    title: Text(fit.label),
                    subtitle: Text(switch (fit) {
                      TerminalFit.screen => 'All of the pane on the screen',
                      TerminalFit.width => 'As wide as the screen, scrolling up and down',
                      TerminalFit.original => 'The text at its size, scrolling both ways',
                      TerminalFit.resize => 'The pane resized on the computer to fit this screen',
                    }),
                  ),
              ]),
            ),
            SwitchListTile(
              title: const Text('Full screen'),
              subtitle: const Text('No title bar or system bars. Swipe from the left edge for the menu.'),
              value: s.fullScreen,
              onChanged: (on) => s.update((s) => s.fullScreen = on),
            ),
            _heading(context, 'Gestures and buttons'),
            _note(context, 'Pinch to zoom and drag to pan in any case; a long press opens the menu.'),
            _ActionTile(
              title: 'Double tap',
              action: s.doubleTap,
              allowZoom: true,
              onChanged: (action) => s.update((s) => s.doubleTap = action),
            ),
            _ActionTile(
              title: 'Volume up',
              action: s.volumeUp,
              onChanged: (action) => s.update((s) => s.volumeUp = action),
            ),
            _ActionTile(
              title: 'Volume down',
              action: s.volumeDown,
              onChanged: (action) => s.update((s) => s.volumeDown = action),
            ),
            _note(context, 'A volume button given a key presses it while a pane is open (and no longer '
                'changes the volume there).'),
            _heading(context, 'Keyboard'),
            SwitchListTile(
              title: const Text('Keyboard suggestions'),
              subtitle: const Text('Autocorrect, suggestions and voice typing. A correction is sent as '
                  'backspaces and the corrected text.'),
              value: s.keyboardSuggestions,
              onChanged: (on) => s.update((s) => s.keyboardSuggestions = on),
            ),
          ]);
        },
      ),
    );
  }

  Future<void> _resetGroups(BuildContext context) async {
    final reset = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Reset the groups?'),
        content: const Text('The extra keys go back to the groups the app comes with. Custom keys are lost.'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(context, true), child: const Text('Reset')),
        ],
      ),
    );
    if (reset == true) {
      _settings.update((s) {
        s.keyGroups = defaultGroups;
        s.groupsPerRow = 2;
      });
    }
  }
}

/// The terminal as the settings draw it, and the first page of the extra keys (which work, on a
/// pretend terminal: CTRL and ALT light up).
class _Preview extends StatefulWidget {
  const _Preview();

  @override
  State<_Preview> createState() => _PreviewState();
}

class _PreviewState extends State<_Preview> {
  final _modifiers = Modifiers();

  @override
  void dispose() {
    _modifiers.dispose();
    super.dispose();
  }

  // (const where it is used: it follows the settings itself)
  @override
  Widget build(BuildContext context) =>
      ListenableBuilder(listenable: ViewSettings.instance, builder: (context, _) => _build(context));

  Widget _build(BuildContext context) {
    final s = ViewSettings.instance;
    final theme = s.colors.theme;
    final style = TextStyle(
      fontFamily: 'monospace', fontFamilyFallback: TerminalFonts.fallback,
      fontSize: s.fontSize.clamp(8, 18),
      height: s.lineHeight,
      color: theme.foreground,
    );
    TextSpan span(String text, Color color, {bool bold = false}) =>
        TextSpan(text: text, style: TextStyle(color: color, fontWeight: bold ? FontWeight.bold : null));
    final cursor = switch (s.cursor) {
      CursorStyle.block => Container(width: style.fontSize! * 0.6, height: style.fontSize! * s.lineHeight, color: theme.cursor),
      CursorStyle.underline => Container(
          width: style.fontSize! * 0.6, height: style.fontSize! * s.lineHeight, alignment: Alignment.bottomCenter,
          child: Container(height: 2, color: theme.cursor)),
      CursorStyle.bar => Container(
          width: style.fontSize! * 0.6, height: style.fontSize! * s.lineHeight, alignment: Alignment.centerLeft,
          child: Container(width: 2, color: theme.cursor)),
    };
    final pages = keyPages(s.keyGroups, s.keyRows, s.groupsPerRow);
    return Container(
      margin: const EdgeInsets.fromLTRB(12, 12, 12, 0),
      clipBehavior: Clip.antiAlias,
      decoration: BoxDecoration(
        color: TerminalLook.black,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: Theme.of(context).colorScheme.outlineVariant),
      ),
      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Container(
          color: theme.background,
          padding: const EdgeInsets.fromLTRB(10, 10, 10, 8),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text.rich(
              TextSpan(style: style, children: [
                span('me@computer', theme.green, bold: true),
                span(':', theme.foreground),
                span('~/project', theme.blue, bold: true),
                span(r'$ ', theme.foreground),
                const TextSpan(text: 'ls\n'),
                span('README.md  ', theme.foreground),
                span('src  target', theme.blue, bold: true),
                span('  build.sh\n', theme.green),
                span('error', theme.red, bold: true),
                const TextSpan(text: ': '),
                span('a missing ', theme.foreground),
                span('`;`', theme.yellow),
                const TextSpan(text: '\n'),
                span('me@computer', theme.green, bold: true),
                span(':', theme.foreground),
                span('~/project', theme.blue, bold: true),
                span(r'$ ', theme.foreground),
                WidgetSpan(alignment: PlaceholderAlignment.middle, child: cursor),
              ]),
              maxLines: 4,
              overflow: TextOverflow.clip,
            ),
            const SizedBox(height: 6),
            Row(children: [
              for (final color in s.colors.palette)
                Expanded(child: Container(height: 6, margin: const EdgeInsets.only(right: 2), color: color)),
            ]),
          ]),
        ),
        if (pages.isEmpty)
          const Padding(
            padding: EdgeInsets.all(10),
            child: Text('Extra keys are off: only the line to type is under the terminal.',
                style: TextStyle(color: TerminalLook.dim, fontSize: 12)),
          )
        else ...[
          ExtraKeysBar(rows: pages.first, modifiers: _modifiers, onPress: (_) {}, style: s.keyBarStyle),
          Padding(
            padding: const EdgeInsets.fromLTRB(10, 4, 10, 6),
            child: Text(
              pages.length == 1
                  ? 'Swipe the bar for the line to type.'
                  : 'Page 1 of ${pages.length}: swipe the bar for the others, and the line to type.',
              style: const TextStyle(color: TerminalLook.dim, fontSize: 11),
            ),
          ),
        ],
      ]),
    );
  }
}

/// The color schemes, as cards side by side.
class _SchemePicker extends StatelessWidget {
  const _SchemePicker();

  @override
  Widget build(BuildContext context) =>
      ListenableBuilder(listenable: ViewSettings.instance, builder: (context, _) => _build(context));

  Widget _build(BuildContext context) {
    final s = ViewSettings.instance;
    final selected = s.colors.id;
    return SizedBox(
      height: 92,
      child: ListView(
        scrollDirection: Axis.horizontal,
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        children: [
          for (final scheme in colorSchemes)
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 4),
              child: InkWell(
                borderRadius: BorderRadius.circular(10),
                onTap: () => s.update((s) => s.colorScheme = scheme.id),
                child: Container(
                  width: 104,
                  padding: const EdgeInsets.all(8),
                  decoration: BoxDecoration(
                    color: scheme.background,
                    borderRadius: BorderRadius.circular(10),
                    border: Border.all(
                      color: scheme.id == selected ? Theme.of(context).colorScheme.primary : const Color(0xFF444444),
                      width: scheme.id == selected ? 3 : 1,
                    ),
                  ),
                  child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                    Text(scheme.name,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(color: scheme.foreground, fontFamily: 'monospace', fontFamilyFallback: TerminalFonts.fallback, fontSize: 12)),
                    const Spacer(),
                    Row(children: [
                      for (final color in scheme.palette.sublist(1, 7))
                        Expanded(child: Container(height: 10, margin: const EdgeInsets.only(right: 2), color: color)),
                    ]),
                  ]),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

/// The groups of extra keys, in their order, dragged to reorder and tapped to change.
class _GroupList extends StatelessWidget {
  const _GroupList();

  /// Where [index] shows in the bar.
  static String _where(ViewSettings s, int index) {
    if (s.keyRows == 0) return 'Not shown: extra keys are off';
    final perPage = s.keyRows * s.groupsPerRow;
    final page = index ~/ perPage + 1;
    final row = (index % perPage) ~/ s.groupsPerRow + 1;
    final where = page == 1 ? 'On the bar' : 'Page $page';
    return s.keyRows > 1 ? '$where, row $row' : where;
  }

  @override
  Widget build(BuildContext context) =>
      ListenableBuilder(listenable: ViewSettings.instance, builder: (context, _) => _build(context));

  Widget _build(BuildContext context) {
    final s = ViewSettings.instance;
    final groups = s.keyGroups;
    return ReorderableListView.builder(
      shrinkWrap: true,
      physics: const NeverScrollableScrollPhysics(),
      buildDefaultDragHandles: false,
      itemCount: groups.length,
      onReorderItem: (from, to) {
        final reordered = [...groups];
        reordered.insert(to, reordered.removeAt(from));
        s.update((s) => s.keyGroups = reordered);
      },
      itemBuilder: (context, index) => ListTile(
        key: ObjectKey(groups[index]),
        contentPadding: const EdgeInsets.only(left: 4, right: 16),
        leading: ReorderableDragStartListener(
          index: index,
          child: const Padding(padding: EdgeInsets.all(12), child: Icon(Icons.drag_handle)),
        ),
        title: _KeyStrip(keys: groups[index].keys),
        subtitle: Text(_where(s, index)),
        trailing: const Icon(Icons.chevron_right),
        onTap: () => Navigator.push(context, MaterialPageRoute<void>(builder: (_) => _GroupEditor(index: index))),
      ),
    );
  }
}

/// A group's keys, small, as the bar shows them.
class _KeyStrip extends StatelessWidget {
  const _KeyStrip({required this.keys, this.height = 34, this.onTap});
  final List<KeySlot> keys;
  final double height;

  /// With it, the keys are buttons, and empty places are shown up to [KeyGroup.maxKeys].
  final void Function(int index)? onTap;

  @override
  Widget build(BuildContext context) {
    final count = onTap == null ? keys.length : KeyGroup.maxKeys;
    return Container(
      height: height,
      decoration: BoxDecoration(color: TerminalLook.black, borderRadius: BorderRadius.circular(6)),
      clipBehavior: Clip.antiAlias,
      child: Row(children: [
        for (var i = 0; i < count; i++)
          Expanded(
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: onTap == null ? null : () => onTap!(i),
              child: Container(
                margin: const EdgeInsets.all(1),
                decoration: BoxDecoration(
                  border: i < keys.length ? null : Border.all(color: const Color(0xFF333333)),
                  borderRadius: BorderRadius.circular(4),
                ),
                child: i < keys.length
                    ? Stack(children: [
                        Center(
                          child: Text(keys[i].key.label,
                              maxLines: 1,
                              softWrap: false,
                              overflow: TextOverflow.fade,
                              style: const TextStyle(color: TerminalLook.white, fontSize: 13, fontWeight: FontWeight.w500)),
                        ),
                        if (keys[i].up != null)
                          Positioned(
                            top: 2,
                            right: 3,
                            child: Text(keys[i].up!.label,
                                style: const TextStyle(color: Color(0xFF8A8A8A), fontSize: 9, height: 1)),
                          ),
                      ])
                    : const Icon(Icons.add, size: 16, color: Color(0xFF555555)),
              ),
            ),
          ),
      ]),
    );
  }
}

/// A group of keys, changed (or, with no [index], made).
class _GroupEditor extends StatefulWidget {
  const _GroupEditor({required this.index});

  /// Its place in [ViewSettings.keyGroups]; null for a new group, added with its first key.
  final int? index;

  @override
  State<_GroupEditor> createState() => _GroupEditorState();
}

class _GroupEditorState extends State<_GroupEditor> {
  final _settings = ViewSettings.instance;
  late int? _index = widget.index;
  late List<KeySlot> _keys = _index == null ? [] : [..._settings.keyGroups[_index!].keys];

  bool get _full => _keys.length >= KeyGroup.maxKeys;

  /// Keeps [keys] in the settings: a group without keys is taken away.
  void _set(List<KeySlot> keys) {
    setState(() => _keys = keys);
    final groups = [..._settings.keyGroups];
    if (keys.isEmpty) {
      if (_index != null) groups.removeAt(_index!);
      _index = null;
    } else if (_index == null) {
      groups.add(KeyGroup(keys));
      _index = groups.length - 1;
    } else {
      groups[_index!] = KeyGroup(keys);
    }
    _settings.update((s) => s.keyGroups = groups);
  }

  void _add(ExtraKey key) {
    if (_full) return;
    _set([..._keys, KeySlot(key)]);
  }

  Future<void> _addCustom() async {
    final key = await editCustomKey(context, null);
    if (key != null) _add(key);
  }

  Future<void> _slot(int index) async {
    if (index >= _keys.length) {
      final picked = await pickKey(context, title: 'Add a key', allowCustom: true);
      if (picked?.key != null) _add(picked!.key!);
      return;
    }
    final slot = _keys[index];
    final action = await showModalBottomSheet<String>(
      context: context,
      showDragHandle: true,
      builder: (context) => SafeArea(
        child: ListView(shrinkWrap: true, children: [
          ListTile(
            title: Text(slot.key.label, style: const TextStyle(fontWeight: FontWeight.bold)),
            subtitle: Text(slot.key.description),
          ),
          const Divider(),
          ListTile(
            leading: const Icon(Icons.swipe_up_outlined),
            title: const Text('Swipe up sends'),
            subtitle: Text(slot.up == null ? 'Nothing' : '${slot.up!.label} · ${slot.up!.description}'),
            onTap: () => Navigator.pop(context, 'up'),
          ),
          if (slot.key.isCustom)
            ListTile(
              leading: const Icon(Icons.edit_outlined),
              title: const Text('Edit the custom key'),
              onTap: () => Navigator.pop(context, 'edit'),
            ),
          ListTile(
            leading: const Icon(Icons.swap_horiz),
            title: const Text('Replace with another key'),
            onTap: () => Navigator.pop(context, 'replace'),
          ),
          if (index > 0)
            ListTile(
              leading: const Icon(Icons.arrow_back),
              title: const Text('Move left'),
              onTap: () => Navigator.pop(context, 'left'),
            ),
          if (index < _keys.length - 1)
            ListTile(
              leading: const Icon(Icons.arrow_forward),
              title: const Text('Move right'),
              onTap: () => Navigator.pop(context, 'right'),
            ),
          ListTile(
            leading: const Icon(Icons.delete_outline),
            title: const Text('Remove'),
            onTap: () => Navigator.pop(context, 'remove'),
          ),
        ]),
      ),
    );
    if (!mounted || action == null) return;
    final keys = [..._keys];
    switch (action) {
      case 'up':
        final picked = await pickKey(context, title: 'Swipe up on ${slot.key.label} sends', allowNone: true, allowCustom: true);
        if (picked != null) keys[index] = slot.withUp(picked.key);
      case 'edit':
        final edited = await editCustomKey(context, slot.key);
        if (edited != null) keys[index] = KeySlot(edited, slot.up);
      case 'replace':
        final picked = await pickKey(context, title: 'Replace ${slot.key.label}', allowCustom: true);
        if (picked?.key != null) keys[index] = KeySlot(picked!.key!, slot.up);
      case 'left':
        keys.insert(index - 1, keys.removeAt(index));
      case 'right':
        keys.insert(index + 1, keys.removeAt(index));
      case 'remove':
        keys.removeAt(index);
    }
    if (mounted) _set(keys);
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        title: Text(widget.index == null ? 'New group' : 'Group ${widget.index! + 1}'),
        actions: [
          if (_index != null)
            IconButton(
              tooltip: 'Delete the group',
              icon: const Icon(Icons.delete_outline),
              onPressed: () {
                _set(const []);
                Navigator.pop(context);
              },
            ),
        ],
      ),
      body: ListView(padding: const EdgeInsets.fromLTRB(16, 16, 16, 48), children: [
        _KeyStrip(keys: _keys, height: 52, onTap: _slot),
        const SizedBox(height: 8),
        Text(
          _full
              ? 'The group is full. Tap one of its keys to set what a swipe up on it sends, move it, '
                  'replace it or remove it.'
              : 'Tap keys below to add them (up to ${KeyGroup.maxKeys}). Tap one of the group\'s keys '
                  'to set what a swipe up on it sends, move it or remove it.',
          style: Theme.of(context).textTheme.bodySmall,
        ),
        _KeyCatalog(enabled: !_full, onPick: _add, onCustom: _addCustom),
      ]),
    );
  }
}

/// Every key, by section, as buttons.
class _KeyCatalog extends StatelessWidget {
  const _KeyCatalog({required this.onPick, this.onCustom, this.enabled = true, this.except = const {}});
  final ValueChanged<ExtraKey> onPick;
  final VoidCallback? onCustom;
  final bool enabled;

  /// Ids of keys left out.
  final Set<String> except;

  @override
  Widget build(BuildContext context) {
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      for (final MapEntry(key: section, value: keys) in keyCatalog.entries)
        if (keys.any((k) => !except.contains(k.id))) ...[
          Padding(
            padding: const EdgeInsets.only(top: 16, bottom: 8),
            child: Text(section, style: Theme.of(context).textTheme.labelLarge),
          ),
          Wrap(spacing: 6, runSpacing: 6, children: [
            for (final key in keys)
              if (!except.contains(key.id))
                Tooltip(
                  message: key.description,
                  child: ActionChip(
                    label: Text(key.label, style: const TextStyle(fontFamily: 'monospace', fontFamilyFallback: TerminalFonts.fallback)),
                    onPressed: enabled ? () => onPick(key) : null,
                  ),
                ),
          ]),
        ],
      if (onCustom != null) ...[
        Padding(
          padding: const EdgeInsets.only(top: 16, bottom: 8),
          child: Text('Custom', style: Theme.of(context).textTheme.labelLarge),
        ),
        ActionChip(
          avatar: const Icon(Icons.add, size: 18),
          label: const Text('A key that sends any text…'),
          onPressed: enabled ? onCustom : null,
        ),
      ],
    ]);
  }
}

/// Asks for a key; null when cancelled, and `(key: null)` for none (with [allowNone]).
Future<({ExtraKey? key})?> pickKey(
  BuildContext context, {
  required String title,
  bool allowNone = false,
  bool allowCustom = false,
  Set<String> except = const {},
}) {
  return showModalBottomSheet<({ExtraKey? key})>(
    context: context,
    showDragHandle: true,
    isScrollControlled: true,
    builder: (context) => DraggableScrollableSheet(
      expand: false,
      initialChildSize: 0.7,
      maxChildSize: 0.95,
      builder: (context, scroll) => ListView(controller: scroll, padding: const EdgeInsets.fromLTRB(16, 0, 16, 32), children: [
        Text(title, style: Theme.of(context).textTheme.titleMedium),
        if (allowNone) ...[
          const SizedBox(height: 8),
          OutlinedButton(onPressed: () => Navigator.pop(context, (key: null)), child: const Text('Nothing')),
        ],
        _KeyCatalog(
          except: except,
          onPick: (key) => Navigator.pop(context, (key: key)),
          onCustom: allowCustom
              ? () async {
                  final key = await editCustomKey(context, null);
                  if (key != null && context.mounted) Navigator.pop(context, (key: key));
                }
              : null,
        ),
      ]),
    ),
  );
}

/// Asks for a custom key (a new one, or [key] changed); null when cancelled.
Future<ExtraKey?> editCustomKey(BuildContext context, ExtraKey? key) {
  return showDialog<ExtraKey>(context: context, builder: (_) => _CustomKeyDialog(initial: key));
}

class _CustomKeyDialog extends StatefulWidget {
  const _CustomKeyDialog({this.initial});
  final ExtraKey? initial;

  @override
  State<_CustomKeyDialog> createState() => _CustomKeyDialogState();
}

class _CustomKeyDialogState extends State<_CustomKeyDialog> {
  final _form = GlobalKey<FormState>();
  late final _label = TextEditingController(text: widget.initial?.label ?? '');
  late final _text = TextEditingController(text: widget.initial == null ? '' : describeText(widget.initial!.value ?? ''));

  @override
  void dispose() {
    _label.dispose();
    _text.dispose();
    super.dispose();
  }

  void _save() {
    if (!_form.currentState!.validate()) return;
    Navigator.pop(context, ExtraKey.custom(_label.text.trim(), parseKeyText(_text.text)));
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: Text(widget.initial == null ? 'Custom key' : 'Edit the key'),
      content: Form(
        key: _form,
        child: SingleChildScrollView(
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            TextFormField(
              controller: _label,
              autofocus: true,
              maxLength: 6,
              decoration: const InputDecoration(labelText: 'Label on the key', hintText: 'gs'),
              validator: (text) => (text ?? '').trim().isEmpty ? 'A label, to show on the key' : null,
            ),
            TextFormField(
              controller: _text,
              style: const TextStyle(fontFamily: 'monospace', fontFamilyFallback: TerminalFonts.fallback),
              decoration: const InputDecoration(
                labelText: 'Sends',
                hintText: r'git status\r',
                helperText: r'\r Enter, \t Tab, \e Escape, ^C Ctrl C, \x1b a byte, \\ and ^^ for \ and ^',
                helperMaxLines: 3,
              ),
              validator: (text) => (text ?? '').isEmpty ? 'What the key types' : null,
              onFieldSubmitted: (_) => _save(),
            ),
          ]),
        ),
      ),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
        FilledButton(onPressed: _save, child: const Text('Save')),
      ],
    );
  }
}

/// What a double tap or a volume button does, as a setting.
class _ActionTile extends StatelessWidget {
  const _ActionTile({required this.title, required this.action, required this.onChanged, this.allowZoom = false});
  final String title;
  final GestureAction action;
  final bool allowZoom;
  final ValueChanged<GestureAction> onChanged;

  /// Offered first: the keys most worth a gesture.
  static const _suggested = ['ctrl', 'esc', 'tab', 'enter', 'up', 'down', 'pageup', 'pagedown', 'ctrl_c', 'keyboard'];

  Future<void> _pick(BuildContext context) async {
    final options = [
      if (allowZoom) GestureAction.zoom,
      GestureAction.none,
      for (final id in _suggested) GestureAction.key(keyById[id]!),
      if (action.key != null && !_suggested.contains(action.value)) action,
    ];
    final picked = await showModalBottomSheet<Object>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      builder: (context) => DraggableScrollableSheet(
        expand: false,
        initialChildSize: 0.6,
        maxChildSize: 0.9,
        builder: (context, scroll) => RadioGroup<GestureAction>(
          groupValue: action,
          onChanged: (picked) => Navigator.pop(context, picked),
          child: ListView(controller: scroll, children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
              child: Text(title, style: Theme.of(context).textTheme.titleMedium),
            ),
            for (final option in options)
              RadioListTile<GestureAction>(value: option, title: Text(option.label)),
            ListTile(
              leading: const Icon(Icons.keyboard_outlined),
              title: const Text('Another key…'),
              onTap: () => Navigator.pop(context, 'other'),
            ),
          ]),
        ),
      ),
    );
    if (!context.mounted) return;
    if (picked is GestureAction) {
      onChanged(picked);
    } else if (picked == 'other') {
      final key = await pickKey(context, title: title);
      if (key?.key != null) onChanged(GestureAction.key(key!.key!));
    }
  }

  @override
  Widget build(BuildContext context) {
    return ListTile(
      title: Text(title),
      subtitle: Text(action.label),
      trailing: const Icon(Icons.chevron_right),
      onTap: () => _pick(context),
    );
  }
}
