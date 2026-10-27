// The phone side of Zellij Remote for Pebble: pairs with a bridge (the settings page takes the
// server and the code Zellij shows - "Zellij Remote: Pair a device" in the command palette), keeps
// an end-to-end encrypted session with it while the watchapp is open, and sends the watch what to
// show (see the protocol at the top of src/c/main.c, and remote/docs/PROTOCOL.md).
//
// PebbleKit JS cannot open raw sockets, so it cannot punch a hole for a direct connection like the
// phone app does: its frames always go through the server's relay - which only ever sees them
// encrypted (see e2e.js). The watch says so.
//
// While the watchapp is closed, the server pushes timeline pins instead (with the timeline token
// registered when pairing), which the watch shows as notifications.

var Clay = require('pebble-clay');
var clayConfig = require('./config');
var clay = new Clay(clayConfig, null, { autoHandleEvents: false });
var e2e = require('./e2e');

var CMD_STATUS = 1;
var CMD_BEGIN = 2;
var CMD_ITEM = 3;
var CMD_NOTIFY = 4;
var CMD_RESULT = 5;
var CMD_REFRESH = 10;
var CMD_ACTION = 11;

var KIND_TASK = 0;
var KIND_SESSION = 1;

var STATES = {
  not_started: 0, scheduled: 1, missed: 2, waiting_usage: 3, running: 4, idle: 5, ended: 6,
  needs_input: 7, working: 8
};

var ACTION_RUN_NOW = 1;
var ACTION_MESSAGE = 2;
var ACTION_SNOOZE = 3;
var ACTION_UNSCHEDULE = 4;
var ACTION_YES = 5;
var ACTION_YES_ALWAYS = 6;
var ACTION_NO = 7;
var ACTION_CONTINUE = 8;

var MAX_ITEMS = 24;
/** What the watch's header says while all is well: the link is relayed, and encrypted. */
var LINK_STATUS = 'Relayed, encrypted';

var socket = null;
var state = null;
var retryTimer = null;
var retryDelay = 1000;
var nextId = 1;
var pending = {};
var hostOnline = false;
// the end-to-end encrypted session with the bridge, and its handshake while it is being made
var link = null;
var handshake = null;

// AppMessages go one at a time: each waits for the last one to be acknowledged.
var outbox = [];
var sending = false;

function send(message) {
  outbox.push(message);
  pump();
}

function pump() {
  if (sending || outbox.length === 0) return;
  sending = true;
  var message = outbox.shift();
  Pebble.sendAppMessage(message, function () {
    sending = false;
    pump();
  }, function () {
    // once more, then give up on it
    if (!message._retried) {
      message._retried = true;
      outbox.unshift(message);
    }
    sending = false;
    setTimeout(pump, 200);
  });
}

function status(text) {
  send({ Cmd: CMD_STATUS, Status: text });
}

function pairing() {
  try {
    var p = JSON.parse(localStorage.getItem('pairing') || 'null');
    // (a pairing from before end-to-end encryption has no keys: pair again)
    return p && p.device_secret && p.host_public ? p : null;
  } catch (e) {
    return null;
  }
}

function clip(text, length) {
  text = (text || '').replace(/\s+/g, ' ').trim();
  return text.length > length ? text.slice(0, length - 1) + '…' : text;
}

function clock(seconds) {
  var date = new Date(seconds * 1000);
  var now = new Date();
  var hm = ('0' + date.getHours()).slice(-2) + ':' + ('0' + date.getMinutes()).slice(-2);
  if (date.toDateString() === now.toDateString()) return hm;
  return (date.getMonth() + 1) + '/' + date.getDate() + ' ' + hm;
}

var STATE_LABELS = {
  not_started: 'Not started', scheduled: 'Scheduled', missed: 'Missed', waiting_usage: 'Waits for usage',
  running: 'Running', idle: 'Done', ended: 'Ended', needs_input: 'Needs input', working: 'Working'
};

// What the watch lists: Claude sessions that need input, then tasks by how urgent, then the other
// live sessions.
function items() {
  if (!state) return [];
  var list = [];
  var rank = { needs_input: 0, running: 1, working: 1, idle: 2, missed: 3, scheduled: 4, waiting_usage: 5, not_started: 6, ended: 7 };
  state.sessions.forEach(function (s) {
    if (s.state === 'needs_input') {
      list.push({ id: s.id, kind: KIND_SESSION, state: s.state, rank: 0,
        title: s.title || s.first_prompt || s.cwd, subtitle: 'Needs input' + (s.activity ? ': ' + s.activity : '') });
    }
  });
  state.tasks.forEach(function (t) {
    var when = t.at && (t.state === 'scheduled' || t.state === 'missed') ? ' ' + clock(t.at) : '';
    list.push({ id: t.id, kind: KIND_TASK, state: t.state, rank: rank[t.state] === undefined ? 6 : rank[t.state],
      title: t.prompt, subtitle: (STATE_LABELS[t.state] || t.state) + when });
  });
  state.sessions.forEach(function (s) {
    if (s.state !== 'needs_input' && s.state !== 'ended' && !s.task_id) {
      list.push({ id: s.id, kind: KIND_SESSION, state: s.state === 'idle' ? 'idle' : s.state, rank: 8,
        title: s.title || s.first_prompt || s.cwd, subtitle: 'Claude: ' + (STATE_LABELS[s.state] || s.state) });
    }
  });
  list.sort(function (a, b) { return a.rank - b.rank; });
  return list.slice(0, MAX_ITEMS);
}

var lastSent = '';

function sendItems(force) {
  var list = items();
  var key = JSON.stringify(list);
  if (!force && key === lastSent) return;
  lastSent = key;
  send({ Cmd: CMD_BEGIN, Count: list.length });
  list.forEach(function (item, index) {
    send({
      Cmd: CMD_ITEM, Index: index, Id: item.id, Kind: item.kind,
      Title: clip(item.title, 60), Subtitle: clip(item.subtitle, 44), State: STATES[item.state] || 0
    });
  });
}

// Sends a message to the bridge, sealed: the server relays it without being able to read it.
function sendSealed(message) {
  var frames = link.sealMessage(message);
  for (var i = 0; i < frames.length; i++) {
    socket.send(JSON.stringify({ t: 'relay', d: e2e.toBase64(frames[i]) }));
  }
}

// Asks the bridge something; `done(error, result)`. (Callbacks rather than promises: older
// PebbleKit JS runtimes do not have them.)
function request(method, params, done) {
  if (!socket || socket.readyState !== 1 || !link) {
    done('not connected');
    return;
  }
  var id = nextId++;
  pending[id] = done;
  sendSealed({ t: 'req', id: id, method: method, params: params || {} });
  setTimeout(function () {
    if (pending[id]) {
      delete pending[id];
      done('no answer');
    }
  }, 30000);
}

// Starts a handshake with the bridge: each connection gets fresh session keys.
function startHandshake(p) {
  link = null;
  handshake = new e2e.DeviceHandshake(
    e2e.identityFromSecret(e2e.fromBase64(p.device_secret)), e2e.fromBase64(p.host_public));
  socket.send(JSON.stringify({ t: 'relay', hs: 'init', e: e2e.toBase64(handshake.ephemeral.publicKey) }));
  status('Securing...');
}

// A message from the bridge (decrypted).
function fromBridge(message) {
  switch (message.t) {
    case 'state':
      state = message.state;
      sendItems(false);
      break;
    case 'notify':
      send({ Cmd: CMD_NOTIFY, Title: clip(message.notification.title, 60), Text: clip(message.notification.body, 150) });
      break;
    case 'res':
      var waiting = pending[message.id];
      if (waiting) {
        delete pending[message.id];
        if (message.ok) waiting(null, message.result);
        else waiting(message.error || 'failed');
      }
      break;
  }
}

function connect() {
  clearTimeout(retryTimer);
  var p = pairing();
  if (!p) {
    status('Not paired: open settings');
    return;
  }
  status('Connecting...');
  var url = p.server.replace(/^http/, 'ws') + '/v1/ws?token=' + encodeURIComponent(p.token);
  try {
    socket = new WebSocket(url);
  } catch (e) {
    retry();
    return;
  }
  socket.onmessage = function (event) {
    var message;
    try {
      message = JSON.parse(event.data);
    } catch (e) {
      return;
    }
    switch (message.t) {
      case 'welcome':
        retryDelay = 1000;
        hostOnline = message.host.online;
        if (hostOnline) startHandshake(p);
        else status('Bridge offline');
        break;
      case 'presence':
        hostOnline = message.online;
        link = null;
        if (hostOnline) startHandshake(p);
        else status('Bridge offline');
        break;
      case 'relay':
        try {
          if (message.hs === 'resp' && handshake) {
            link = handshake.finish(e2e.fromBase64(message.e), e2e.fromBase64(message.c));
            handshake = null;
            status(LINK_STATUS);
            sendSealed({ t: 'hello' });
          } else if (message.d && link) {
            var whole = link.openMessage(e2e.fromBase64(message.d));
            if (whole) fromBridge(whole);
          }
        } catch (e) {
          // a frame that does not open is dropped; a handshake that fails is said
          if (message.hs) status('Bridge not trusted');
        }
        break;
    }
  };
  socket.onclose = function (event) {
    socket = null;
    link = null;
    if (event && event.code === 4001) {
      localStorage.removeItem('pairing');
      status('Unpaired: open settings');
      return;
    }
    retry();
  };
  socket.onerror = function () {};
}

function retry() {
  status('Offline, retrying...');
  retryTimer = setTimeout(connect, retryDelay);
  retryDelay = Math.min(retryDelay * 2, 60000);
}

function findTask(id) {
  return state && state.tasks.filter(function (t) { return t.id === id; })[0];
}

function findSession(id) {
  return state && state.sessions.filter(function (s) { return s.id === id; })[0];
}

// Changes a task's schedule, keeping the rest of it.
function reschedule(task, at, done) {
  request('task.upsert', { task: {
    id: task.id, prompt: task.prompt, cwd: task.cwd, agent: task.agent, at: at,
    usage_below: at === null ? null : task.usage_below, notify_every_turn: task.notify_every_turn
  } }, done);
}

function act(id, kind, action, text) {
  var task = kind === KIND_TASK ? findTask(id) : null;
  var claude = kind === KIND_SESSION ? findSession(id) : null;
  // a task's open run is reached through its Claude session when there is one
  if (task && !claude && task.session_id) claude = findSession(task.session_id);
  var report = function (doneText) {
    return function (error) {
      send({ Cmd: CMD_RESULT, Text: error ? 'Failed: ' + error : doneText });
    };
  };
  var say = function (words, doneText) {
    var method = kind === KIND_TASK ? 'task.send' : 'session.send';
    request(method, { id: id, text: words }, report(doneText));
  };
  switch (action) {
    case ACTION_RUN_NOW: request('task.run', { id: id }, report('Starting')); break;
    case ACTION_MESSAGE: say(text, 'Sent'); break;
    case ACTION_CONTINUE: say('continue', 'Sent'); break;
    case ACTION_YES: say('1', 'Approved'); break;
    case ACTION_YES_ALWAYS: say('2', 'Approved'); break;
    case ACTION_NO:
      if (!claude || !claude.zellij_session || claude.pane === null) {
        report('')('no pane');
      } else {
        request('pane.keys', { session: claude.zellij_session, pane: 'terminal_' + claude.pane, keys: ['Esc'] },
          report('Declined'));
      }
      break;
    case ACTION_SNOOZE:
      if (!task) return report('')('no task');
      var at = Math.max(Math.floor(Date.now() / 1000), task.at || 0) + 3600;
      reschedule(task, at, report('Moved to ' + clock(at)));
      break;
    case ACTION_UNSCHEDULE:
      if (!task) return report('')('no task');
      reschedule(task, null, report('Unscheduled'));
      break;
  }
}

Pebble.addEventListener('ready', function () {
  connect();
});

Pebble.addEventListener('appmessage', function (event) {
  var p = event.payload;
  if (p.Cmd === CMD_REFRESH) {
    if (!socket) connect();
    sendItems(true);
  } else if (p.Cmd === CMD_ACTION) {
    act(p.Id, p.Kind, p.Action, p.Text);
  }
});

// Settings: the server and a pairing code

Pebble.addEventListener('showConfiguration', function () {
  Pebble.openURL(clay.generateUrl());
});

Pebble.addEventListener('webviewclosed', function (event) {
  if (!event || !event.response) return;
  var settings = clay.getSettings(event.response, false);
  var value = function (key) {
    var entry = settings[key];
    return entry && entry.value !== undefined ? String(entry.value).trim() : '';
  };
  if (value('Unpair') === 'true') {
    unpair();
    return;
  }
  var server = value('Server').replace(/\/+$/, '');
  var code = value('Code').replace(/[\s-]/g, '').toUpperCase();
  if (!server || !code) return;
  if (server.indexOf('://') < 0) server = 'http://' + server;
  if (code.length !== 24) {
    send({ Cmd: CMD_RESULT, Text: 'A pairing code is 24 characters' });
    return;
  }
  // the first 8 characters name the pairing; the rest is the secret, which stays here
  var codeId = code.slice(0, 8);
  var secret = code.slice(8);
  var identity = e2e.generateIdentity();
  status('Pairing...');
  var finish = function (timelineToken) {
    var body = {
      code_id: codeId, name: 'Pebble', platform: 'pebble',
      device_public: e2e.toBase64(identity.publicKey),
      device_proof: e2e.toBase64(e2e.pairingProof(secret, 'zr-pair-device', [identity.publicKey]))
    };
    if (timelineToken) body.push = { kind: 'pebble_timeline', token: timelineToken };
    var xhr = new XMLHttpRequest();
    xhr.open('POST', server + '/v1/pair');
    xhr.setRequestHeader('content-type', 'application/json');
    xhr.onload = function () {
      var answer = {};
      try { answer = JSON.parse(xhr.responseText); } catch (e) {}
      if (xhr.status !== 200) {
        status('Pairing failed');
        send({ Cmd: CMD_RESULT, Text: 'Pairing failed: ' + (answer.error || xhr.status) });
        return;
      }
      // the bridge proves it saw the same secret: no one in the middle swapped the keys
      var hostPublic = e2e.fromBase64(answer.host_public || '');
      var expected = e2e.pairingProof(secret, 'zr-pair-host', [hostPublic, identity.publicKey]);
      if (hostPublic.length !== 32 || !e2e.same(expected, e2e.fromBase64(answer.host_proof || ''))) {
        status('Pairing refused');
        send({ Cmd: CMD_RESULT, Text: 'The answer does not match the code: pairing refused' });
        return;
      }
      localStorage.setItem('pairing', JSON.stringify({
        server: server, token: answer.token, host: answer.host.name,
        host_public: answer.host_public, device_secret: e2e.toBase64(identity.secretKey)
      }));
      send({ Cmd: CMD_RESULT, Text: 'Paired with ' + answer.host.name });
      if (socket) socket.close();
      connect();
    };
    xhr.onerror = function () {
      status('Pairing failed');
      send({ Cmd: CMD_RESULT, Text: 'Could not reach ' + server });
    };
    xhr.send(JSON.stringify(body));
  };
  // (timeline pins are how notifications arrive while the app is closed)
  if (Pebble.getTimelineToken) {
    Pebble.getTimelineToken(finish, function () { finish(null); });
  } else {
    finish(null);
  }
});

function unpair() {
  var p = pairing();
  localStorage.removeItem('pairing');
  if (socket) socket.close();
  state = null;
  sendItems(true);
  status('Not paired: open settings');
  if (!p) return;
  var xhr = new XMLHttpRequest();
  xhr.open('DELETE', p.server + '/v1/devices/me');
  xhr.setRequestHeader('authorization', 'Bearer ' + p.token);
  xhr.send();
}
