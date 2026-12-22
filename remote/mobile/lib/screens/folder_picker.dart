// Picking a folder on the computer, for where a new tab or agent session starts: a field that
// completes folder names as they are typed (a drop-down of the folders that match), and a
// browser like Android's own file picker - the folders and files of a folder, a tap on a folder
// opening it - from the field's button. Both list folders with `fs.list`.

import 'dart:async';

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../widgets.dart';

/// Opens the folder browser at [start] (the home folder if empty); returns the folder picked.
Future<String?> pickFolder(BuildContext context, RemoteClient client, {String? start}) {
  return Navigator.of(context).push<String>(
    MaterialPageRoute(builder: (_) => FolderPickerScreen(client: client, start: start ?? '')),
  );
}

class FolderPickerScreen extends StatefulWidget {
  const FolderPickerScreen({super.key, required this.client, this.start = ''});
  final RemoteClient client;
  final String start;

  @override
  State<FolderPickerScreen> createState() => _FolderPickerScreenState();
}

class _FolderPickerScreenState extends State<FolderPickerScreen> {
  FolderListing? _listing;
  String? _problem;
  bool _loading = false;
  bool _showFiles = true;

  /// The folders opened before this one, for the back button.
  final List<String> _back = [];

  @override
  void initState() {
    super.initState();
    _open(widget.start, remember: false).then((_) {
      // (a folder that is not there, eg. typed half-way: its home instead)
      if (mounted && _listing == null && widget.start.isNotEmpty) _open('', remember: false);
    });
  }

  Future<void> _open(String path, {bool remember = true}) async {
    final from = _listing?.path;
    setState(() => _loading = true);
    try {
      final listing = await widget.client.listFolder(path);
      if (!mounted) return;
      setState(() {
        if (remember && from != null && from != listing.path) _back.add(from);
        _listing = listing;
        _problem = null;
      });
    } catch (e) {
      if (mounted) setState(() => _problem = '$e');
    } finally {
      if (mounted) setState(() => _loading = false);
    }
  }

  void _goBack() {
    if (_back.isEmpty) {
      Navigator.pop(context);
      return;
    }
    _open(_back.removeLast(), remember: false);
  }

  /// The folder's parts, to tap on to go up to one.
  List<(String, String)> _crumbs(FolderListing listing) {
    return folderCrumbs(listing.path, listing.separator);
  }

  @override
  Widget build(BuildContext context) {
    final listing = _listing;
    final colors = Theme.of(context).colorScheme;
    final entries = listing == null ? const <FolderEntry>[] : listing.entries.where((e) => e.dir || _showFiles).toList();
    return PopScope(
      canPop: _back.isEmpty,
      onPopInvokedWithResult: (popped, _) {
        if (!popped) _goBack();
      },
      child: Scaffold(
        appBar: AppBar(
          title: const Text('Pick a folder'),
          actions: [
            IconButton(
              tooltip: 'Home folder',
              icon: const Icon(Icons.home_outlined),
              onPressed: () => _open(''),
            ),
            IconButton(
              tooltip: _showFiles ? 'Hide files' : 'Show files',
              icon: Icon(_showFiles ? Icons.insert_drive_file : Icons.insert_drive_file_outlined),
              onPressed: () => setState(() => _showFiles = !_showFiles),
            ),
          ],
          bottom: PreferredSize(
            preferredSize: const Size.fromHeight(44),
            child: SizedBox(
              height: 44,
              child: listing == null
                  ? (_loading ? const LinearProgressIndicator() : const SizedBox.shrink())
                  : Row(children: [
                      IconButton(
                        tooltip: 'Up',
                        icon: const Icon(Icons.arrow_upward),
                        onPressed: listing.parent == null ? null : () => _open(listing.parent!),
                      ),
                      Expanded(
                        child: ListView(
                          scrollDirection: Axis.horizontal,
                          reverse: true,
                          children: [
                            for (final (label, path) in _crumbs(listing).reversed)
                              Padding(
                                padding: const EdgeInsets.symmetric(horizontal: 2, vertical: 6),
                                child: ActionChip(
                                  label: Text(label),
                                  visualDensity: VisualDensity.compact,
                                  onPressed: path == listing.path ? null : () => _open(path),
                                ),
                              ),
                          ],
                        ),
                      ),
                    ]),
            ),
          ),
        ),
        body: Column(children: [
          if (_loading && listing != null) const LinearProgressIndicator(minHeight: 2),
          if (_problem != null)
            Container(
              width: double.infinity,
              color: colors.errorContainer,
              padding: const EdgeInsets.all(12),
              child: Text(_problem!, style: TextStyle(color: colors.onErrorContainer)),
            ),
          Expanded(
            child: listing == null
                ? const SizedBox.shrink()
                : entries.isEmpty
                    ? const EmptyState(icon: Icons.folder_open, text: 'Nothing in this folder.')
                    : ListView.builder(
                        itemCount: entries.length + (listing.more ? 1 : 0),
                        itemBuilder: (context, index) {
                          if (index == entries.length) {
                            return ListTile(
                              dense: true,
                              title: Text('Only the first ${entries.length} are listed',
                                  style: TextStyle(color: colors.outline)),
                            );
                          }
                          final entry = entries[index];
                          final hidden = entry.name.startsWith('.');
                          return ListTile(
                            leading: Icon(entry.dir ? Icons.folder : Icons.insert_drive_file_outlined,
                                color: entry.dir ? colors.primary : colors.outline),
                            title: Text(entry.name,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: TextStyle(color: entry.dir && !hidden ? null : colors.outline)),
                            subtitle: Text(
                              [
                                if (entry.size != null) formatBytes(entry.size!),
                                if (entry.modified != null) formatAgo(entry.modified!),
                              ].join(' · '),
                              style: const TextStyle(fontSize: 12),
                            ),
                            trailing: entry.dir ? const Icon(Icons.chevron_right) : null,
                            // (a file is not a folder to start in: it is listed to find one's way)
                            onTap: entry.dir ? () => _open(listing.pathOf(entry.name)) : null,
                          );
                        },
                      ),
          ),
        ]),
        bottomNavigationBar: SafeArea(
          child: Padding(
            padding: const EdgeInsets.fromLTRB(16, 8, 16, 12),
            child: FilledButton.icon(
              icon: const Icon(Icons.check),
              label: Text(listing == null ? 'Use this folder' : 'Use ${_lastPart(listing.path)}',
                  overflow: TextOverflow.ellipsis),
              onPressed: listing == null ? null : () => Navigator.pop(context, listing.path),
            ),
          ),
        ),
      ),
    );
  }
}

/// A folder's parts, each with its path: `C:\Users\me` is `C:` (`C:\`), `Users` (`C:\Users`),
/// `me`; `/home/me` is `/`, `home` (`/home`), `me`.
List<(String, String)> folderCrumbs(String path, String separator) {
  final parts = path.split(RegExp(r'[\\/]'));
  final root = parts.first.isEmpty ? separator : '${parts.first}$separator';
  final crumbs = <(String, String)>[(parts.first.isEmpty ? separator : parts.first, root)];
  var at = root;
  for (final part in parts.skip(1)) {
    if (part.isEmpty) continue;
    at = at.endsWith(separator) ? '$at$part' : '$at$separator$part';
    crumbs.add((part, at));
  }
  return crumbs;
}

String _lastPart(String path) {
  final parts = path.split(RegExp(r'[\\/]')).where((p) => p.isNotEmpty).toList();
  return parts.isEmpty ? path : parts.last;
}

/// A text field for a folder on the computer: what is typed is completed with the names of the
/// folders that match (a drop-down under it), and its button opens the folder browser.
class FolderField extends StatefulWidget {
  const FolderField({
    super.key,
    required this.client,
    required this.controller,
    this.labelText = 'Folder (optional)',
    this.helperText,
    this.onSubmitted,
    this.autofocus = false,
  });

  final RemoteClient client;
  final TextEditingController controller;
  final String labelText;
  final String? helperText;
  final ValueChanged<String>? onSubmitted;
  final bool autofocus;

  @override
  State<FolderField> createState() => _FolderFieldState();
}

class _FolderFieldState extends State<FolderField> {
  final _focus = FocusNode();

  /// Listings by the folder typed (as typed), while the field is open: typing on in a folder
  /// asks for it once.
  final Map<String, Future<FolderListing?>> _listings = {};

  @override
  void dispose() {
    _focus.dispose();
    super.dispose();
  }

  Future<FolderListing?> _listing(String folder) => _listings.putIfAbsent(folder, () async {
        try {
          return await widget.client.listFolder(folder);
        } catch (_) {
          return null;
        }
      });

  /// The folders that complete what is typed: those in the folder it names whose names start
  /// with what follows the last separator.
  Future<Iterable<String>> _complete(TextEditingValue value) async {
    final text = value.text;
    final cut = text.lastIndexOf(RegExp(r'[\\/]'));
    // (a word alone is in the home folder, as `~` is)
    final folder = cut < 0 ? (text.startsWith('~') ? '~' : '') : text.substring(0, cut + 1);
    final prefix = cut < 0 ? (text.startsWith('~') ? text.substring(1) : text) : text.substring(cut + 1);
    final listing = await _listing(folder.isEmpty ? '' : folder);
    if (listing == null) return const [];
    final typed = prefix.toLowerCase();
    // what is typed stays as it was typed; the folder's name follows it
    final base = cut < 0 ? '~${listing.separator}' : folder;
    return listing.folders
        .where((f) => f.name.toLowerCase().startsWith(typed))
        .where((f) => typed.startsWith('.') || !f.name.startsWith('.'))
        .take(50)
        .map((f) => '$base${f.name}${listing.separator}');
  }

  Future<void> _browse() async {
    final picked = await pickFolder(context, widget.client, start: widget.controller.text.trim());
    if (picked == null || !mounted) return;
    widget.controller.text = picked;
    widget.controller.selection = TextSelection.collapsed(offset: picked.length);
  }

  @override
  Widget build(BuildContext context) {
    return RawAutocomplete<String>(
      textEditingController: widget.controller,
      focusNode: _focus,
      optionsBuilder: _complete,
      onSelected: (folder) {
        // (on into it: its folders come next)
        widget.controller.selection = TextSelection.collapsed(offset: folder.length);
      },
      fieldViewBuilder: (context, controller, focusNode, onSubmit) => TextField(
        controller: controller,
        focusNode: focusNode,
        autofocus: widget.autofocus,
        autocorrect: false,
        enableSuggestions: false,
        keyboardType: TextInputType.url,
        decoration: InputDecoration(
          labelText: widget.labelText,
          helperText: widget.helperText,
          helperMaxLines: 2,
          suffixIcon: IconButton(
            tooltip: 'Browse folders',
            icon: const Icon(Icons.folder_open),
            onPressed: _browse,
          ),
        ),
        onSubmitted: widget.onSubmitted,
      ),
      optionsViewBuilder: (context, onSelected, options) {
        final list = options.toList();
        return Align(
          alignment: Alignment.topLeft,
          child: Material(
            elevation: 4,
            borderRadius: BorderRadius.circular(8),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 240, maxWidth: 320),
              child: ListView.builder(
                padding: EdgeInsets.zero,
                shrinkWrap: true,
                itemCount: list.length,
                itemBuilder: (context, index) {
                  final folder = list[index];
                  return ListTile(
                    dense: true,
                    leading: const Icon(Icons.folder, size: 20),
                    title: Text(_lastPart(folder), maxLines: 1, overflow: TextOverflow.ellipsis),
                    onTap: () => onSelected(folder),
                  );
                },
              ),
            ),
          ),
        );
      },
    );
  }
}
