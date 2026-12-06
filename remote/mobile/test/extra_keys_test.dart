import 'package:flutter_test/flutter_test.dart';
import 'package:zellij_remote/terminal/extra_keys.dart';
import 'package:zellij_remote/terminal/view_settings.dart';

void main() {
  group('custom key text', () {
    test('escapes and carets are read', () {
      expect(parseKeyText(r'git status\r'), 'git status\r');
      expect(parseKeyText(r'\e[A\t\n\\'), '\x1b[A\t\n\\');
      expect(parseKeyText(r'^C^c^[^?'), '\x03\x03\x1b\x7f');
      expect(parseKeyText(r'\x1bx\x7'), '\x1bxx7');
      expect(parseKeyText('a^^b ^ c'), 'a^b ^ c');
    });

    test('written back as it is read', () {
      for (final text in ['ls -la\r', '\x1b[1;5A', '\x03', 'a\\b^c', 'tab\there']) {
        expect(parseKeyText(describeText(text)), text);
      }
    });
  });

  group('keys send', () {
    test('function and navigation keys, with modifiers', () {
      final modifiers = Modifiers();
      expect(modifiers.encode(keyById['f1']!), '\x1bOP');
      expect(modifiers.encode(keyById['f5']!), '\x1b[15~');
      expect(modifiers.encode(keyById['up']!), '\x1b[A');
      modifiers.tap(keyById['ctrl']!);
      expect(modifiers.encode(keyById['f1']!), '\x1b[1;5P');
      // (used once: off again)
      expect(modifiers.encode(keyById['pageup']!), '\x1b[5~');
      modifiers.tap(keyById['alt']!);
      expect(modifiers.encode(keyById['pageup']!), '\x1b[5;3~');
    });

    test('actions and modifiers send nothing', () {
      final modifiers = Modifiers();
      expect(modifiers.encode(keyById['keyboard']!), '');
      expect(modifiers.encode(keyById['ctrl']!), '');
    });

    test('a custom key sends its text, with ALT', () {
      final modifiers = Modifiers()..tap(keyById['alt']!);
      expect(modifiers.encode(const ExtraKey.custom('x', 'x')), '\x1bx');
    });
  });

  test('every catalog key has its own id', () {
    final ids = [for (final keys in keyCatalog.values) ...keys.map((k) => k.id)];
    expect(ids.toSet().length, ids.length);
    expect(ids.every((id) => id.isNotEmpty), isTrue);
  });

  test('groups are laid out in pages of rows', () {
    final groups = [for (var i = 0; i < 5; i++) KeyGroup([KeySlot(keyById['esc']!)])];
    final twoByTwo = keyPages(groups, 2, 2);
    expect([for (final page in twoByTwo) [for (final row in page) row.length]], [
      [2, 2],
      [1],
    ]);
    expect(keyPages(groups, 1, 3).length, 2);
    expect(keyPages(groups, 0, 2), isEmpty);
    expect(keyPages(const [], 2, 2), isEmpty);
  });

  test('groups are stored and read back', () {
    final group = KeyGroup([
      KeySlot(keyById['esc']!, keyById['ctrl_c']),
      const KeySlot(ExtraKey.custom('gs', 'git status\r')),
    ]);
    final read = KeyGroup.fromJson(group.toJson())!;
    expect(read.keys.length, 2);
    expect(read.keys[0].key, keyById['esc']);
    expect(read.keys[0].up, keyById['ctrl_c']);
    expect(read.keys[1].key.label, 'gs');
    expect(read.keys[1].key.value, 'git status\r');
    // (an unknown key is left out, and a group of none is no group)
    expect(KeyGroup.fromJson([{'key': 'no-such-key'}]), isNull);
  });

  test('gesture actions are read back, or fall back', () {
    expect(GestureAction.parse('tab', GestureAction.none).key, keyById['tab']);
    expect(GestureAction.parse('zoom', GestureAction.none), GestureAction.zoom);
    expect(GestureAction.parse('nope', GestureAction.zoom), GestureAction.zoom);
    expect(GestureAction.parse(3, GestureAction.none), GestureAction.none);
  });
}
