// The app's native library (remote/mobile/native, the zellij-remote device client): end-to-end
// encryption, TCP hole punching and the relay fallback all happen there. This is its dart:ffi
// binding, behind `Link`, which the client talks to (and tests replace).

import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';

import 'package:ffi/ffi.dart';

typedef _PairC = Pointer<Utf8> Function(Pointer<Utf8>);
typedef _ConnectC = Uint64 Function(Pointer<Utf8>);
typedef _ConnectDart = int Function(Pointer<Utf8>);
typedef _SendC = Int32 Function(Uint64, Pointer<Utf8>);
typedef _SendDart = int Function(int, Pointer<Utf8>);
typedef _RetryC = Int32 Function(Uint64);
typedef _RetryDart = int Function(int);
typedef _PollC = Pointer<Utf8> Function(Uint64, Uint32);
typedef _PollDart = Pointer<Utf8> Function(int, int);
typedef _CloseC = Void Function(Uint64);
typedef _CloseDart = void Function(int);
typedef _FreeC = Void Function(Pointer<Utf8>);
typedef _FreeDart = void Function(Pointer<Utf8>);

class _Native {
  _Native(DynamicLibrary library)
      : pair = library.lookupFunction<_PairC, _PairC>('zr_pair'),
        connect = library.lookupFunction<_ConnectC, _ConnectDart>('zr_connect'),
        send = library.lookupFunction<_SendC, _SendDart>('zr_send'),
        retryDirect = library.lookupFunction<_RetryC, _RetryDart>('zr_retry_direct'),
        reconnect = library.lookupFunction<_RetryC, _RetryDart>('zr_reconnect'),
        forwards = library.lookupFunction<_SendC, _SendDart>('zr_forwards'),
        poll = library.lookupFunction<_PollC, _PollDart>('zr_poll'),
        close = library.lookupFunction<_CloseC, _CloseDart>('zr_close'),
        free = library.lookupFunction<_FreeC, _FreeDart>('zr_free');

  final _PairC pair;
  final _ConnectDart connect;
  final _SendDart send;
  final _RetryDart retryDirect;
  final _RetryDart reconnect;
  final _SendDart forwards;
  final _PollDart poll;
  final _CloseDart close;
  final _FreeDart free;

  static _Native? _instance;

  static _Native get instance => _instance ??= _Native(
        // (on iOS the static library is linked into the app)
        Platform.isIOS ? DynamicLibrary.process() : DynamicLibrary.open('libzellij_remote_ffi.so'),
      );

  /// Calls a function taking a JSON string and returning one (freed here).
  String call(Pointer<Utf8> Function(Pointer<Utf8>) function, String argument) {
    final input = argument.toNativeUtf8();
    try {
      final output = function(input);
      if (output == nullptr) return '';
      try {
        return output.toDartString();
      } finally {
        free(output);
      }
    } finally {
      malloc.free(input);
    }
  }
}

/// Pairs with the bridge showing `code` (in a background isolate: it blocks). Returns the
/// pairing to keep, or throws the reason it failed.
Future<Map<String, dynamic>> nativePair(Map<String, dynamic> request) async {
  final answer = await Isolate.run(() => _Native.instance.call(_Native.instance.pair, jsonEncode(request)));
  final decoded = jsonDecode(answer) as Map<String, dynamic>;
  if (decoded['ok'] != true) throw Exception(decoded['error'] ?? 'pairing failed');
  return Map<String, dynamic>.from(decoded['pairing'] as Map);
}

/// A session with the bridge: messages to it, events from it (what it sends, and `link`,
/// `presence`, `forwards`, `unpaired` and `closed`).
abstract class Link {
  Stream<Map<String, dynamic>> get events;
  void send(Map<String, dynamic> message);
  void retryDirect();

  /// Starts over: a new connection to the server and a new session with the bridge, which
  /// forgets what it had for this device (eg. a direct path that stopped working).
  void reconnect();

  /// The ports to forward (`[{local_port, host, port}]`), replacing the ones before.
  void setForwards(List<Map<String, dynamic>> forwards);
  void close();
}

/// The native client's link.
class NativeLink implements Link {
  NativeLink._(this._handle);

  final int _handle;
  final _events = StreamController<Map<String, dynamic>>.broadcast();
  ReceivePort? _port;

  static Future<NativeLink> connect(Map<String, dynamic> pairing) async {
    final native = _Native.instance;
    final input = jsonEncode(pairing).toNativeUtf8();
    final handle = native.connect(input);
    malloc.free(input);
    if (handle == 0) throw Exception('could not start the connection');
    final link = NativeLink._(handle);
    // events are polled for in a background isolate (polling blocks)
    final port = ReceivePort();
    link._port = port;
    port.listen((message) {
      if (message is! String) return;
      final event = jsonDecode(message) as Map<String, dynamic>;
      link._events.add(event);
      if (event['t'] == 'closed') port.close();
    });
    await Isolate.spawn(_pollEvents, (handle, port.sendPort));
    return link;
  }

  static void _pollEvents((int, SendPort) arguments) {
    final (handle, port) = arguments;
    final native = _Native.instance;
    while (true) {
      final event = native.poll(handle, 1000);
      if (event == nullptr) continue;
      final text = event.toDartString();
      native.free(event);
      port.send(text);
      if (text.contains('"t":"closed"')) return;
    }
  }

  @override
  Stream<Map<String, dynamic>> get events => _events.stream;

  @override
  void send(Map<String, dynamic> message) {
    final input = jsonEncode(message).toNativeUtf8();
    _Native.instance.send(_handle, input);
    malloc.free(input);
  }

  @override
  void retryDirect() => _Native.instance.retryDirect(_handle);

  @override
  void reconnect() => _Native.instance.reconnect(_handle);

  @override
  void setForwards(List<Map<String, dynamic>> forwards) {
    final input = jsonEncode(forwards).toNativeUtf8();
    _Native.instance.forwards(_handle, input);
    malloc.free(input);
  }

  @override
  void close() {
    _Native.instance.close(_handle);
    _port?.close();
  }
}
