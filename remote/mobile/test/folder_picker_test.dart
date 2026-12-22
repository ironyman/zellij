import 'package:flutter_test/flutter_test.dart';
import 'package:zellij_remote/api/models.dart';
import 'package:zellij_remote/screens/folder_picker.dart';

void main() {
  test('a Windows folder is cut into the folders it is in', () {
    expect(folderCrumbs(r'C:\Users\me', r'\'), [
      ('C:', r'C:\'),
      ('Users', r'C:\Users'),
      ('me', r'C:\Users\me'),
    ]);
    expect(folderCrumbs(r'C:\', r'\'), [('C:', r'C:\')]);
  });

  test('a Unix folder is cut into the folders it is in', () {
    expect(folderCrumbs('/home/me', '/'), [
      ('/', '/'),
      ('home', '/home'),
      ('me', '/home/me'),
    ]);
    expect(folderCrumbs('/', '/'), [('/', '/')]);
  });

  test('a listing is read, with the paths of what is in it', () {
    final listing = FolderListing.fromJson({
      'path': r'C:\src',
      'parent': r'C:\',
      'separator': r'\',
      'home': r'C:\Users\me',
      'entries': [
        {'name': 'zellij', 'dir': true, 'size': null, 'modified': 1797700000},
        {'name': 'notes.txt', 'dir': false, 'size': 12, 'modified': null},
      ],
      'more': false,
    });
    expect(listing.folders.map((f) => f.name), ['zellij']);
    expect(listing.pathOf('zellij'), r'C:\src\zellij');
    expect(listing.entries[1].size, 12);
    expect(listing.entries[0].modified, DateTime.fromMillisecondsSinceEpoch(1797700000 * 1000));
    final root = FolderListing.fromJson({'path': r'C:\', 'separator': r'\', 'entries': []});
    expect(root.pathOf('src'), r'C:\src');
    expect(root.parent, null);
  });
}
