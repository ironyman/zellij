// The Settings tab.

import 'package:flutter/material.dart';

import '../app_settings.dart';

class SettingsScreen extends StatelessWidget {
  const SettingsScreen({super.key});

  @override
  Widget build(BuildContext context) {
    final settings = AppSettings.instance;
    return ListenableBuilder(
      listenable: settings,
      builder: (context, _) => ListView(children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 16, 16, 4),
          child: Text('Zellij', style: Theme.of(context).textTheme.labelLarge),
        ),
        SwitchListTile(
          title: const Text('Hide system panes'),
          subtitle: const Text('List only terminal panes. Plugin panes such as the status bar, '
              'command palette and AI menu are left out.'),
          value: settings.hideSystemPanes,
          onChanged: (on) => settings.update((s) => s.hideSystemPanes = on),
        ),
      ]),
    );
  }
}
