// Pairing with a bridge: scan the QR code Zellij shows ("Zellij Remote: Pair a device" in the
// command palette), or type the server and the code.

import 'dart:io';

import 'package:flutter/material.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

import '../api/pairing.dart';

class PairScreen extends StatefulWidget {
  const PairScreen({super.key, required this.platform, required this.pushToken, required this.onPaired});

  final String platform;
  final Future<Map<String, String>?> Function() pushToken;
  final void Function(Pairing pairing) onPaired;

  @override
  State<PairScreen> createState() => _PairScreenState();
}

class _PairScreenState extends State<PairScreen> {
  final _server = TextEditingController();
  final _code = TextEditingController();
  final _name = TextEditingController(text: _defaultName());
  bool _busy = false;
  String? _error;

  static String _defaultName() {
    try {
      final host = Platform.localHostname;
      if (host.isNotEmpty && host != 'localhost') return host;
    } catch (_) {}
    return Platform.isIOS ? 'iPhone' : 'Android phone';
  }

  Future<void> _pair() async {
    final server = _server.text.trim();
    final code = _code.text.trim();
    if (server.isEmpty || code.isEmpty) {
      setState(() => _error = 'Enter the server and the code that Zellij shows.');
      return;
    }
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final pairing = await pair(
        server: server,
        code: code,
        deviceName: _name.text.trim().isEmpty ? _defaultName() : _name.text.trim(),
        platform: widget.platform,
        push: await widget.pushToken(),
      );
      widget.onPaired(pairing);
    } on PairingError catch (e) {
      setState(() => _error = e.message);
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _scan() async {
    final link = await Navigator.push<({String server, String code})>(
      context,
      MaterialPageRoute(builder: (_) => const _ScanScreen()),
    );
    if (link == null) return;
    _server.text = link.server;
    _code.text = link.code;
    await _pair();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Scaffold(
      appBar: AppBar(
          title: Text(Pairings.instance.all.isEmpty ? 'Pair with Zellij' : 'Pair another computer')),
      body: SafeArea(
        child: ListView(padding: const EdgeInsets.all(16), children: [
          Text(
            'In Zellij, open the command palette and run\n\n    Zellij Remote: Pair a device\n\n'
            'then scan the QR code it shows, or type the server and code. Everything between this '
            'phone and Zellij is end-to-end encrypted; the secret part of the code never goes to the server.',
            style: theme.textTheme.bodyMedium,
          ),
          const SizedBox(height: 16),
          FilledButton.icon(
            onPressed: _busy ? null : _scan,
            icon: const Icon(Icons.qr_code_scanner),
            label: const Text('Scan QR code'),
          ),
          const SizedBox(height: 24),
          TextField(
            controller: _server,
            keyboardType: TextInputType.url,
            autocorrect: false,
            decoration: const InputDecoration(
              labelText: 'Server',
              hintText: 'https://34.27.220.175:8443',
              border: OutlineInputBorder(),
            ),
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _code,
            textCapitalization: TextCapitalization.characters,
            autocorrect: false,
            decoration: const InputDecoration(labelText: 'Code', hintText: 'ABCD-EFGH-JKMN-PQRS-TVWX-YZ23', border: OutlineInputBorder()),
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _name,
            decoration: const InputDecoration(labelText: 'This device\'s name', border: OutlineInputBorder()),
          ),
          const SizedBox(height: 16),
          if (_error != null)
            Padding(
              padding: const EdgeInsets.only(bottom: 12),
              child: Text(_error!, style: TextStyle(color: theme.colorScheme.error)),
            ),
          OutlinedButton(
            onPressed: _busy ? null : _pair,
            child: _busy
                ? const SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2))
                : const Text('Pair'),
          ),
        ]),
      ),
    );
  }
}

class _ScanScreen extends StatefulWidget {
  const _ScanScreen();

  @override
  State<_ScanScreen> createState() => _ScanScreenState();
}

class _ScanScreenState extends State<_ScanScreen> {
  bool _done = false;

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('Scan the pairing code')),
      body: MobileScanner(
        onDetect: (capture) {
          if (_done) return;
          for (final barcode in capture.barcodes) {
            final link = barcode.rawValue == null ? null : parsePairingLink(barcode.rawValue!);
            if (link != null) {
              _done = true;
              Navigator.pop(context, link);
              return;
            }
          }
        },
      ),
    );
  }
}
