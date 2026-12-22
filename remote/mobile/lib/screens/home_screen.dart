// The main screen: one tab at a time, the chat with a Claude session first, under round buttons
// floating at the top (the sidebar's, the title, the actions) and over a bar of the tabs' icons
// at the bottom. The sidebar lists the tabs (reordered with a long press) and, below them, the
// conversations; at its bottom, the settings, a search of the conversations and a new session.

import 'dart:async';
import 'dart:math';

import 'package:flutter/material.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../app_settings.dart';
import '../chrome.dart';
import '../notifications.dart';
import '../widgets.dart';
import 'activity_screen.dart';
import 'chat_screen.dart';
import 'computers.dart';
import 'sessions_screen.dart';
import 'settings_screen.dart';
import 'tasks_screen.dart';
import 'zellij_screen.dart';

enum HomeTab {
  chat('Chat', Icons.chat_bubble_outline, Icons.chat_bubble),
  tasks('Tasks', Icons.task_alt_outlined, Icons.task_alt),
  sessions('Claude sessions', Icons.smart_toy_outlined, Icons.smart_toy),
  zellij('Zellij', Icons.terminal_outlined, Icons.terminal),
  activity('Activity', Icons.notifications_outlined, Icons.notifications);

  const HomeTab(this.label, this.icon, this.selectedIcon);
  final String label;
  final IconData icon;
  final IconData selectedIcon;

  /// The tabs in the order saved (see [AppSettings.tabOrder]).
  static List<HomeTab> ordered(List<String> names) {
    final tabs = [
      for (final name in names) ?HomeTab.values.where((t) => t.name == name).firstOrNull,
    ];
    return [...tabs.toSet(), ...HomeTab.values.where((t) => !tabs.contains(t))];
  }
}

const _stateOrder = ['needs_input', 'working', 'idle', 'ended'];

/// The conversations, those waiting for an answer first, then working, then by when they changed.
List<ClaudeSession> conversationsInOrder(Iterable<ClaudeSession> sessions) => [...sessions]
  ..sort((a, b) {
    final byState = _stateOrder.indexOf(a.state).compareTo(_stateOrder.indexOf(b.state));
    if (byState != 0) return byState;
    return (b.updated ?? DateTime(0)).compareTo(a.updated ?? DateTime(0));
  });

class HomeScreen extends StatefulWidget {
  const HomeScreen({super.key, required this.client, required this.notifications, required this.computers});

  final RemoteClient client;
  final Notifications notifications;
  final ComputerActions computers;

  @override
  State<HomeScreen> createState() => _HomeScreenState();
}

class _HomeScreenState extends State<HomeScreen> {
  final _scaffold = GlobalKey<ScaffoldState>();
  final _settings = AppSettings.instance;
  HomeTab _tab = HomeTab.chat;
  StreamSubscription? _taps;

  /// The conversation in the Chat tab, once one is picked (else the one [_defaultChat] finds).
  String? _chatId;

  RemoteClient get client => widget.client;

  @override
  void initState() {
    super.initState();
    _taps = widget.notifications.taps.listen(_open);
    final launch = widget.notifications.launchTarget;
    if (launch != null) {
      widget.notifications.launchTarget = null;
      WidgetsBinding.instance.addPostFrameCallback((_) => _open(launch));
    }
  }

  @override
  void dispose() {
    _taps?.cancel();
    super.dispose();
  }

  /// Opens what a notification is about, once the state is known.
  Future<void> _open(NoticeTarget target) async {
    // (another computer's: opened once connected to it, see main.dart)
    if (target.hostId != null && target.hostId != client.pairing.hostId) return;
    for (var i = 0; i < 50 && client.state == null; i++) {
      await Future.delayed(const Duration(milliseconds: 100));
    }
    if (!mounted) return;
    if (target.taskId != null && client.state?.task(target.taskId!) != null) {
      Navigator.push(context, MaterialPageRoute(builder: (_) => TaskScreen(client: client, taskId: target.taskId!)));
    } else if (target.sessionId != null && client.state?.session(target.sessionId) != null) {
      Navigator.popUntil(context, (route) => route.isFirst);
      _openChat(target.sessionId!);
    }
  }

  void _openChat(String sessionId) => setState(() {
        _chatId = sessionId;
        _tab = HomeTab.chat;
      });

  /// The conversation to show when none was picked (or the one picked is gone): the first live
  /// one, those waiting for an answer first.
  ClaudeSession? _defaultChat() {
    final sessions = conversationsInOrder(client.state?.sessions ?? const []);
    return sessions.where((s) => s.isLive).firstOrNull ?? sessions.firstOrNull;
  }

  ClaudeSession? get _chat => (_chatId == null ? null : client.state?.session(_chatId)) ?? _defaultChat();

  /// Another conversation than the one shown waits for an answer.
  bool _otherWaits(ClaudeSession? shown) =>
      (client.state?.sessions ?? const []).any((s) => s.state == 'needs_input' && s.id != shown?.id);

  void _openSidebar() => _scaffold.currentState?.openDrawer();

  void _select(HomeTab tab) => setState(() => _tab = tab);

  void _openSettings() => Navigator.push(
        context,
        MaterialPageRoute(
          builder: (_) => Scaffold(
            appBar: AppBar(title: const Text('Settings')),
            body: SettingsScreen(client: client, computers: widget.computers),
          ),
        ),
      );

  Future<void> _confirmUnpair() async {
    final pairing = client.pairing;
    if (await confirmUnpair(context, computerName(pairing, client))) await widget.computers.unpair(pairing);
  }

  /// The connection's menu: reconnecting, the computers.
  Widget _linkMenu() => PopupMenuButton<String>(
        tooltip: 'Connection',
        onSelected: (value) {
          if (value == 'unpair') _confirmUnpair();
          if (value == 'computers') showComputers(context, client, widget.computers);
          if (value == 'direct') client.retryDirect();
          if (value == 'reconnect') client.reconnect();
        },
        itemBuilder: (_) => [
          const PopupMenuItem(value: 'reconnect', child: Text('Reconnect')),
          if (client.path != LinkPath.direct) const PopupMenuItem(value: 'direct', child: Text('Try a direct connection')),
          PopupMenuItem(
            enabled: false,
            child: Text(widget.notifications.pushEnabled ? 'Push notifications on' : 'Notifications while the app runs'),
          ),
          const PopupMenuItem(value: 'computers', child: Text('Switch computer')),
          const PopupMenuItem(value: 'unpair', child: Text('Unpair')),
        ],
      );

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: Listenable.merge([client, _settings]),
      builder: (context, _) {
        final tabs = HomeTab.ordered(_settings.tabOrder);
        final chat = _chat;
        final banner = _banner(client);
        return Scaffold(
          key: _scaffold,
          drawer: _Sidebar(
            client: client,
            tabs: tabs,
            tab: _tab,
            chatId: _tab == HomeTab.chat ? chat?.id : null,
            onTab: (tab) {
              Navigator.pop(context);
              _select(tab);
            },
            onChat: (session) {
              Navigator.pop(context);
              _openChat(session.id);
            },
            onReorder: (order) => _settings.update((s) => s.tabOrder = [for (final tab in order) tab.name]),
            onSettings: () {
              Navigator.pop(context);
              _openSettings();
            },
            onNewSession: () {
              Navigator.pop(context);
              openNewAgentSession(context, client, onChat: _openChat);
            },
            title: _hostTitle(),
            menu: _linkMenu(),
          ),
          body: SafeArea(
            bottom: false,
            child: Column(children: [
              ?banner,
              Expanded(
                child: IndexedStack(index: HomeTab.values.indexOf(_tab), children: [
                  for (final tab in HomeTab.values) _page(tab, chat),
                ]),
              ),
            ]),
          ),
          bottomNavigationBar: _TabBar(
            tabs: tabs,
            tab: _tab,
            onTab: _select,
            dots: {
              if (_otherWaits(_tab == HomeTab.chat ? chat : null)) HomeTab.chat,
              if ((client.state?.sessions ?? const []).any((s) => s.state == 'needs_input')) HomeTab.sessions,
            },
          ),
        );
      },
    );
  }

  Widget _page(HomeTab tab, ClaudeSession? chat) {
    if (tab == HomeTab.chat) {
      if (chat == null) {
        return Column(children: [
          FloatingHeader(leading: _menuButton(null), title: const Text('Chat')),
          Expanded(
            child: Center(
              child: Column(mainAxisSize: MainAxisSize.min, children: [
                const EmptyState(
                  icon: Icons.forum_outlined,
                  text: 'No Claude sessions yet. Start one, or turn on "Track Claude sessions" in the '
                      'command palette.',
                ),
                FilledButton.icon(
                  icon: const Icon(Icons.add),
                  label: const Text('New session'),
                  onPressed: () => openNewAgentSession(context, client, onChat: _openChat),
                ),
              ]),
            ),
          ),
        ]);
      }
      return ChatScreen(
        key: ValueKey(chat.id),
        client: client,
        sessionId: chat.id,
        onMenu: _openSidebar,
        menuDot: _otherWaits(chat),
      );
    }
    final Widget body = switch (tab) {
      HomeTab.tasks => TasksScreen(client: client),
      HomeTab.sessions => SessionsScreen(client: client, onOpen: (session) => _openChat(session.id)),
      HomeTab.zellij => ZellijScreen(client: client),
      HomeTab.activity => ActivityScreen(client: client, onOpen: _open),
      HomeTab.chat => const SizedBox.shrink(),
    };
    return Column(children: [
      FloatingHeader(
        leading: _menuButton(null),
        title: Text(tab.label),
        actions: [_linkMenu()],
      ),
      Expanded(child: body),
    ]);
  }

  Widget _menuButton(ClaudeSession? shown) =>
      RoundButton(tooltip: 'Menu', icon: Icons.menu, dot: _otherWaits(shown), onPressed: _openSidebar);

  /// The computer connected to and how (tapped: the paired computers, to switch to another).
  Widget _hostTitle() {
    final hostName = client.state?.hostName ?? client.pairing.hostName;
    return InkWell(
      borderRadius: BorderRadius.circular(8),
      onTap: () => showComputers(context, client, widget.computers),
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 6),
        child: Row(children: [
          _LinkDot(client: client),
          const SizedBox(width: 8),
          Flexible(
            child: Text(
              hostName.isEmpty ? 'Zellij' : hostName,
              overflow: TextOverflow.ellipsis,
              style: Theme.of(context).textTheme.headlineSmall,
            ),
          ),
          const Icon(Icons.arrow_drop_down),
          if (client.path != null) ...[
            const SizedBox(width: 4),
            _PathChip(path: client.path!),
          ],
        ]),
      ),
    );
  }

  Widget? _banner(RemoteClient client) {
    final colors = Theme.of(context).colorScheme;
    String? text;
    var warning = true;
    VoidCallback? action;
    if (client.disconnected) {
      text = 'Disconnected. Tap to connect.';
      action = client.reconnect;
    } else if (client.status == LinkStatus.offline) {
      text = '${client.linkDetail ?? 'Cannot reach the server, retrying…'} Tap to reconnect now.';
      action = client.reconnect;
    } else if (!client.hostOnline && client.status == LinkStatus.connected) {
      text = 'The bridge is not running: showing the last known state. Tap to reconnect.';
      action = client.reconnect;
    } else if (client.stage == 'securing') {
      text = 'Securing the connection (end-to-end encryption)…';
      warning = false;
    } else if (client.stage == 'punching' && client.path == null) {
      text = 'Trying a direct (peer to peer) connection…';
      warning = false;
    } else if (client.path == LinkPath.relay) {
      // the quality downgrade, said plainly - and that the privacy is the same
      final reason = client.linkDetail;
      text = 'Relayed through the server: slower than a direct connection, still end-to-end '
          'encrypted.${reason != null ? ' Why: $reason.' : ''} Tap to try direct again.';
      action = client.retryDirect;
    }
    if (text == null) return null;
    final background = warning ? colors.errorContainer : colors.surfaceContainerHighest;
    final foreground = warning ? colors.onErrorContainer : colors.onSurfaceVariant;
    return InkWell(
      onTap: action,
      child: Container(
        width: double.infinity,
        color: background,
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 6),
        child: Text(text, maxLines: 3, overflow: TextOverflow.ellipsis, style: TextStyle(color: foreground, fontSize: 12)),
      ),
    );
  }
}

/// The tabs' icons, at the bottom.
class _TabBar extends StatelessWidget {
  const _TabBar({required this.tabs, required this.tab, required this.onTab, required this.dots});

  final List<HomeTab> tabs;
  final HomeTab tab;
  final void Function(HomeTab tab) onTab;

  /// The tabs with something waiting for an answer.
  final Set<HomeTab> dots;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    return Material(
      color: colors.surface,
      child: SizedBox(
        height: 60,
        child: Row(children: [
          for (final t in tabs)
            Expanded(
              child: IconButton(
                tooltip: t.label,
                isSelected: t == tab,
                selectedIcon: Badge(
                    isLabelVisible: dots.contains(t), smallSize: 8, backgroundColor: colors.primary, child: Icon(t.selectedIcon)),
                icon: Badge(
                    isLabelVisible: dots.contains(t), smallSize: 8, backgroundColor: colors.primary, child: Icon(t.icon)),
                style: ButtonStyle(
                  foregroundColor: WidgetStateProperty.resolveWith(
                    (states) => states.contains(WidgetState.selected) ? colors.onSurface : colors.onSurfaceVariant,
                  ),
                ),
                onPressed: () => onTab(t),
              ),
            ),
        ]),
      ),
    );
  }
}

/// The sidebar: the computer, the tabs (reordered with a long press), the conversations, and at
/// the bottom the settings, a search of the conversations and a new session.
class _Sidebar extends StatefulWidget {
  const _Sidebar({
    required this.client,
    required this.tabs,
    required this.tab,
    required this.chatId,
    required this.onTab,
    required this.onChat,
    required this.onReorder,
    required this.onSettings,
    required this.onNewSession,
    required this.title,
    required this.menu,
  });

  final RemoteClient client;
  final List<HomeTab> tabs;
  final HomeTab tab;

  /// The conversation shown (in the Chat tab, when it is the one open).
  final String? chatId;
  final void Function(HomeTab tab) onTab;
  final void Function(ClaudeSession session) onChat;
  final void Function(List<HomeTab> order) onReorder;
  final VoidCallback onSettings;
  final VoidCallback onNewSession;
  final Widget title;
  final Widget menu;

  @override
  State<_Sidebar> createState() => _SidebarState();
}

class _SidebarState extends State<_Sidebar> {
  final _search = TextEditingController();
  bool _showEnded = false;

  @override
  void initState() {
    super.initState();
    _search.addListener(() => setState(() {}));
  }

  @override
  void dispose() {
    _search.dispose();
    super.dispose();
  }

  Widget _heading(BuildContext context, String text) {
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 16, 16, 4),
      child: Text(
        text.toUpperCase(),
        style: theme.textTheme.labelMedium?.copyWith(color: theme.colorScheme.outline, letterSpacing: 0.6),
      ),
    );
  }

  /// A row of the sidebar: rounded, highlighted when it is what is shown.
  Widget _row({required Widget leading, required String title, String? subtitle, required bool selected, VoidCallback? onTap, bool dim = false}) {
    final theme = Theme.of(context);
    // (its own Material: a ListTile paints its selected color and ripple on the nearest one, which
    // would otherwise be the drawer's, outside the list - and stay put while the list stretches
    // on overscroll)
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 1),
      child: Material(
        type: MaterialType.transparency,
        child: ListTile(
          dense: subtitle != null,
          selected: selected,
          selectedTileColor: theme.colorScheme.surfaceContainerHighest,
          selectedColor: theme.colorScheme.onSurface,
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(14)),
          leading: leading,
          title: Text(
            title,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: dim ? TextStyle(color: theme.colorScheme.outline) : null,
          ),
          subtitle: subtitle == null ? null : Text(subtitle, maxLines: 1, overflow: TextOverflow.ellipsis),
          onTap: onTap,
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final width = MediaQuery.sizeOf(context).width;
    return Drawer(
      width: min(width * 0.82, 360),
      child: SafeArea(
        child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 8, 4, 0),
            child: Row(children: [Expanded(child: widget.title), widget.menu]),
          ),
          Expanded(
            child: ListenableBuilder(
              listenable: widget.client,
              builder: (context, _) => ListView(padding: EdgeInsets.zero, children: [
                if (_search.text.isEmpty) ...[
                  _heading(context, 'Tabs'),
                  Padding(
                    padding: const EdgeInsets.fromLTRB(16, 0, 16, 4),
                    child: Text('Reorder with a long press',
                        style: theme.textTheme.bodySmall?.copyWith(color: theme.colorScheme.outline)),
                  ),
                  ReorderableListView(
                    shrinkWrap: true,
                    physics: const NeverScrollableScrollPhysics(),
                    buildDefaultDragHandles: false,
                    onReorderItem: (from, to) {
                      final order = [...widget.tabs];
                      order.insert(to, order.removeAt(from));
                      widget.onReorder(order);
                    },
                    children: [
                      for (final (i, tab) in widget.tabs.indexed)
                        ReorderableDelayedDragStartListener(
                          key: ValueKey(tab),
                          index: i,
                          child: _row(
                            leading: Icon(tab == widget.tab ? tab.selectedIcon : tab.icon),
                            title: tab.label,
                            selected: tab == widget.tab,
                            onTap: () => widget.onTab(tab),
                          ),
                        ),
                    ],
                  ),
                ],
                ..._conversations(context),
              ]),
            ),
          ),
          Padding(
            padding: const EdgeInsets.fromLTRB(12, 8, 12, 12),
            child: Row(children: [
              RoundButton(tooltip: 'Settings', icon: Icons.settings_outlined, onPressed: widget.onSettings),
              const SizedBox(width: 8),
              Expanded(
                child: TextField(
                  controller: _search,
                  textInputAction: TextInputAction.search,
                  decoration: InputDecoration(
                    hintText: 'Search',
                    prefixIcon: const Icon(Icons.search),
                    suffixIcon: _search.text.isEmpty
                        ? null
                        : IconButton(tooltip: 'Clear', icon: const Icon(Icons.close), onPressed: _search.clear),
                    filled: true,
                    fillColor: theme.colorScheme.surfaceContainerHigh,
                    isDense: true,
                    contentPadding: const EdgeInsets.symmetric(vertical: 12),
                    border: OutlineInputBorder(borderRadius: BorderRadius.circular(28), borderSide: BorderSide.none),
                  ),
                ),
              ),
              const SizedBox(width: 8),
              RoundButton(tooltip: 'New session', icon: Icons.edit_square, onPressed: widget.onNewSession),
            ]),
          ),
        ]),
      ),
    );
  }

  List<Widget> _conversations(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final query = _search.text.trim().toLowerCase();
    final all = conversationsInOrder(widget.client.state?.sessions ?? const []);
    final matching = query.isEmpty
        ? all
        : [
            for (final s in all)
              if ([s.name, s.cwd, s.lastPrompt ?? '', s.firstPrompt ?? ''].any((t) => t.toLowerCase().contains(query))) s,
          ];
    // (ended ones only when asked for, or searched)
    final ended = matching.where((s) => !s.isLive).length;
    final shown = [for (final s in matching) if (s.isLive || _showEnded || query.isNotEmpty) s];
    return [
      _heading(context, query.isEmpty ? 'Conversations' : 'Found'),
      if (shown.isEmpty)
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 4, 16, 8),
          child: Text(query.isEmpty ? 'No running Claude sessions.' : 'Nothing matches.',
              style: TextStyle(color: colors.outline)),
        ),
      for (final session in shown)
        _row(
          leading: Builder(builder: (context) {
            final look = stateLook(session.state, colors);
            return Icon(look.icon, color: look.color);
          }),
          title: session.name,
          subtitle: [
            // (the Zellij session it runs in)
            if (session.zellijSession case final zellij? when zellij.isNotEmpty) zellij,
            if (session.activity != null && session.isLive) session.activity!,
            if (session.updated != null) formatAgo(session.updated!),
          ].join(' · '),
          selected: session.id == widget.chatId,
          dim: !session.isLive,
          onTap: () => widget.onChat(session),
        ),
      if (query.isEmpty && ended > 0)
        _row(
          leading: Icon(_showEnded ? Icons.expand_less : Icons.expand_more, color: colors.outline),
          title: _showEnded ? 'Hide ended' : 'Ended ($ended)',
          selected: false,
          dim: true,
          onTap: () => setState(() => _showEnded = !_showEnded),
        ),
      const SizedBox(height: 8),
    ];
  }
}

/// How the data travels: peer to peer, or relayed (both end-to-end encrypted).
class _PathChip extends StatelessWidget {
  const _PathChip({required this.path});
  final LinkPath path;

  @override
  Widget build(BuildContext context) {
    final direct = path == LinkPath.direct;
    final color = direct ? Colors.green : Colors.orange;
    return Tooltip(
      message: direct
          ? 'Direct peer to peer connection, end-to-end encrypted'
          : 'Relayed through the server, end-to-end encrypted',
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
        decoration: BoxDecoration(border: Border.all(color: color), borderRadius: BorderRadius.circular(8)),
        child: Row(mainAxisSize: MainAxisSize.min, children: [
          Icon(Icons.lock, size: 12, color: color),
          const SizedBox(width: 3),
          Text(direct ? 'P2P' : 'Relay', style: TextStyle(fontSize: 11, color: color, fontWeight: FontWeight.w600)),
        ]),
      ),
    );
  }
}

class _LinkDot extends StatelessWidget {
  const _LinkDot({required this.client});
  final RemoteClient client;

  @override
  Widget build(BuildContext context) {
    final color = switch (client.status) {
      LinkStatus.connected when client.hostOnline && client.path == LinkPath.direct => Colors.green,
      LinkStatus.connected when client.hostOnline => Colors.orange,
      LinkStatus.connected => Colors.grey,
      LinkStatus.connecting => Colors.grey,
      LinkStatus.offline => Colors.red,
    };
    return Container(width: 10, height: 10, decoration: BoxDecoration(color: color, shape: BoxShape.circle));
  }
}
