// Speaking into a text field: the phone's speech recognizer (Android's, or iOS's), its words
// put in at the cursor as they are heard, and replaced as it changes its mind.

import 'package:flutter/material.dart';
import 'package:speech_to_text/speech_recognition_error.dart';
import 'package:speech_to_text/speech_recognition_result.dart';
import 'package:speech_to_text/speech_to_text.dart';

class VoiceInput extends ChangeNotifier {
  VoiceInput(this.field, {this.onProblem});

  /// Where the words go.
  final TextEditingController field;

  /// Told why it cannot listen (no recognizer, the microphone not allowed), or why it stopped.
  final void Function(String problem)? onProblem;

  final _speech = SpeechToText();
  bool _ready = false;
  bool _listening = false;

  /// What the field had before and after the cursor when listening started.
  String _before = '';
  String _after = '';

  bool get listening => _listening;

  Future<void> toggle() => _listening ? stop() : start();

  Future<void> start() async {
    if (!_ready) {
      String? problem;
      try {
        _ready = await _speech.initialize(onStatus: _onStatus, onError: _onError);
      } catch (e) {
        _ready = false;
        problem = '$e';
      }
      if (!_ready) {
        onProblem?.call(problem ?? 'Speech recognition is not available, or the microphone is not allowed');
        return;
      }
    }
    final text = field.text;
    final selection = field.selection;
    final at = selection.isValid ? selection.end : text.length;
    _before = text.substring(0, at);
    _after = text.substring(at);
    // (a space between what was typed and what is said)
    if (_before.isNotEmpty && !_before.endsWith(' ') && !_before.endsWith('\n')) _before += ' ';
    _listening = true;
    notifyListeners();
    await _speech.listen(
      onResult: _onResult,
      listenOptions: SpeechListenOptions(
        partialResults: true,
        listenMode: ListenMode.dictation,
        cancelOnError: true,
        pauseFor: const Duration(seconds: 4),
      ),
    );
  }

  Future<void> stop() async {
    await _speech.stop();
    _listening = false;
    notifyListeners();
  }

  void _onResult(SpeechRecognitionResult result) {
    final words = result.recognizedWords;
    final text = '$_before$words$_after';
    field.value = TextEditingValue(
      text: text,
      selection: TextSelection.collapsed(offset: _before.length + words.length),
    );
  }

  void _onStatus(String status) {
    if (status == SpeechToText.doneStatus || status == SpeechToText.notListeningStatus) {
      if (_listening) {
        _listening = false;
        notifyListeners();
      }
    }
  }

  void _onError(SpeechRecognitionError error) {
    _listening = false;
    // (silence is not a problem worth telling)
    if (error.errorMsg != 'error_no_match' && error.errorMsg != 'error_speech_timeout') {
      onProblem?.call('Speech recognition failed: ${error.errorMsg}');
    }
    notifyListeners();
  }

  @override
  void dispose() {
    if (_listening) _speech.cancel();
    super.dispose();
  }
}
