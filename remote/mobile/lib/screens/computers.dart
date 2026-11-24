// The computers this phone is paired with: the one it is connected to, switching to another,
// pairing another, unpairing. In the Settings tab, and in a sheet from the title bar.

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../api/pairing.dart';

/// What can be done with the paired computers (see main.dart).
class ComputerActions {
  const ComputerActions({required this.switchTo, required this.pairAnother, required this.unpair});

  final void Function(Pairing pairing) switchTo;
  final VoidCallback pairAnother;
  final Future<void> Function(Pairing pairing) unpair;
}

/// A computer's name: what the bridge calls itself, once connected; else what it was paired as.
String computerName(Pairing pairing, RemoteClient? client) {
  final live = client != null && client.pairing.id == pairing.id ? client.state?.hostName : null;
  final name = live ?? pairing.hostName;
  return name.isEmpty ? 'Computer' : name;
}

Future<bool> confirmUnpair(BuildContext context, String name) async {
  final yes = await showDialog<bool>(
    context: context,
    builder: (context) => AlertDialog(
      title: Text('Unpair $name?'),
      content: Text('This device stops getting the tasks and notifications of $name. Pair it again '
          'from Zellij to come back.'),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Cancel')),
        FilledButton(onPressed: () => Navigator.pop(context, true), child: const Text('Unpair')),
      ],
    ),
  );
  return yes == true;
}

/// The paired computers, as list tiles: tap one to connect to it.
class ComputerTiles extends StatelessWidget {
  const ComputerTiles({super.key, required this.client, required this.actions, this.onChosen});

  final RemoteClient client;
  final ComputerActions actions;

  /// After a tap (eg. to close the sheet the tiles are in).
  final VoidCallback? onChosen;

  @override
  Widget build(BuildContext context) {
    final pairings = Pairings.instance;
    return ListenableBuilder(
      listenable: Listenable.merge([pairings, client]),
      builder: (context, _) {
        final colors = Theme.of(context).colorScheme;
        return Column(mainAxisSize: MainAxisSize.min, children: [
          for (final pairing in pairings.all)
            Builder(builder: (context) {
              final current = pairing.id == client.pairing.id;
              final name = computerName(pairing, client);
              final status = current
                  ? switch (client.status) {
                      LinkStatus.connected when !client.hostOnline => 'Connected · the bridge is not running',
                      LinkStatus.connected when client.path == LinkPath.direct => 'Connected, peer to peer',
                      LinkStatus.connected => 'Connected, relayed',
                      LinkStatus.connecting => 'Connecting…',
                      LinkStatus.offline => 'Offline, retrying',
                    }
                  : Uri.tryParse(pairing.server)?.host ?? pairing.server;
              return ListTile(
                leading: Icon(current ? Icons.computer : Icons.computer_outlined,
                    color: current ? colors.primary : null),
                title: Text(name, overflow: TextOverflow.ellipsis),
                subtitle: Text(status, overflow: TextOverflow.ellipsis),
                selected: current,
                onTap: () {
                  onChosen?.call();
                  if (!current) actions.switchTo(pairing);
                },
                trailing: PopupMenuButton<String>(
                  onSelected: (action) async {
                    if (action == 'switch') {
                      onChosen?.call();
                      actions.switchTo(pairing);
                    } else if (action == 'unpair' && await confirmUnpair(context, name)) {
                      onChosen?.call();
                      await actions.unpair(pairing);
                    }
                  },
                  itemBuilder: (_) => [
                    if (!current) const PopupMenuItem(value: 'switch', child: Text('Connect')),
                    const PopupMenuItem(value: 'unpair', child: Text('Unpair')),
                  ],
                ),
              );
            }),
          ListTile(
            leading: const Icon(Icons.add),
            title: const Text('Pair another computer'),
            onTap: () {
              onChosen?.call();
              actions.pairAnother();
            },
          ),
        ]);
      },
    );
  }
}

/// The computers, in a sheet (from the title bar).
void showComputers(BuildContext context, RemoteClient client, ComputerActions actions) {
  showModalBottomSheet<void>(
    context: context,
    showDragHandle: true,
    builder: (sheet) => SafeArea(
      child: SingleChildScrollView(
        child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
            child: Text('Computers', style: Theme.of(sheet).textTheme.titleMedium),
          ),
          ComputerTiles(client: client, actions: actions, onChosen: () => Navigator.pop(sheet)),
        ]),
      ),
    ),
  );
}
