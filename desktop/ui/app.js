// Ferry's window: talks to the Rust side through Tauri commands and events.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { open } = window.__TAURI__.dialog;

const $ = (id) => document.getElementById(id);
const show = (el, on) => { el.hidden = !on; };

function el(tag, props = {}, ...kids) {
  const e = document.createElement(tag);
  Object.assign(e, props);
  for (const k of kids) e.append(k);
  return e;
}

function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
  use.setAttribute('href', `#i-${name}`);
  svg.append(use);
  svg.setAttribute('aria-hidden', 'true');
  return svg;
}

function bytes(n) {
  const u = ['KB', 'MB', 'GB', 'TB'];
  if (n < 1000) return `${n} bytes`;
  let v = n / 1000, i = 0;
  while (v >= 1000 && i < u.length - 1) { v /= 1000; i++; }
  return `${v < 10 ? v.toFixed(1) : v.toFixed(0)} ${u[i]}`;
}

// Errors stay up longer than other notes; a new note replaces the old one and its timer.
let noticeTimer = null;
function notice(text, ms = 8000) {
  clearTimeout(noticeTimer);
  $('notice').textContent = text;
  show($('notice'), !!text);
  if (text) noticeTimer = setTimeout(() => show($('notice'), false), ms);
}

async function call(cmd, args) {
  try { return await invoke(cmd, args); }
  catch (e) { notice(String(e), 20000); throw e; }
}

// --- pages ---
// Every page is about one device: the one picked in the sidebar, else the first connected one.
let peers = [];
let picked = null; // the picked device's id
const device = () => peers.find((p) => p.id === picked) ?? peers.find((p) => p.connected) ?? peers[0];

function openPage(id) {
  for (const page of document.querySelectorAll('.page')) show(page, page.id === id);
  for (const b of $('nav').querySelectorAll('button')) {
    if (b.dataset.open === id) b.setAttribute('aria-current', 'page'); else b.removeAttribute('aria-current');
  }
  $('main').scrollTop = 0;
  if (id === 'messages' && !openThread) textsPeer = null; // ask again
  if (id === 'photosPage') photosPeer = null;
  fillPage();
}
for (const b of $('nav').querySelectorAll('button')) b.onclick = () => openPage(b.dataset.open);
$('welcomePair').onclick = () => { openPage('devices'); $('showQr').onclick(); };

// Messages, Files and Photos ask the phone when their page opens. A phone that drops out for a
// moment keeps its page, so a half-written text isn't lost.
function fillPage() {
  const p = device();
  const ready = !!(p?.phone && p.connected);
  if (textsPeer && textsPeer.id !== p?.id) { textsPeer = null; openThread = null; }
  if (filesPeer && filesPeer.id !== p?.id) filesPeer = null;
  if (photosPeer && photosPeer.id !== p?.id) photosPeer = null;
  if (ready && !textsPeer && !$('messages').hidden) openTexts(p);
  if (ready && !filesPeer && !$('filesPage').hidden) openFiles(p);
  if (p?.platform === 'android' && p.connected && !photosPeer && !$('photosPage').hidden) openPhotos(p);
  for (const [box, none, on] of [['texts', 'textsNone', textsPeer], ['files', 'filesNone', filesPeer], ['photos', 'photosNone', photosPeer]]) {
    show($(box), !!on);
    show($(none), !on);
  }
}

// What the search finds: words people look for, and the page that has it.
const FEATURES = [
  ['Send files', 'home'], ['Send clipboard', 'home'], ['Ring phone', 'home'], ['Take photo', 'home'], ['Scan document', 'home'],
  ['Phone hotspot', 'home'], ['Do Not Disturb', 'home'], ['Phone notifications', 'home'], ['Transfers', 'home'],
  ['Texts', 'messages'], ['Browse phone files', 'filesPage'], ['Recent photos', 'photosPage'],
  ['Phone camera', 'camera'], ['Play phone sound here', 'camera'],
  ['Share mouse and keyboard', 'control'], ['Phone as a touchpad', 'control'], ['Use phone screen', 'control'], ['Saved commands', 'control'],
  ['Receive from anyone', 'nearbyPage'], ['Share files by link', 'nearbyPage'], ['Send to someone nearby', 'nearbyPage'],
  ['Pair a device', 'devices'], ['Show QR code', 'devices'], ['Forget a device', 'devices'], ['Phone Link', 'devices'],
  ['Clipboard sharing', 'settings'], ['Open links from phone', 'settings'], ['Automatic hotspot', 'settings'],
  ['Unlock with phone', 'settings'], ['Check for updates', 'settings'], ['Downloads folder', 'settings'],
];
$('search').oninput = () => {
  const q = $('search').value.trim().toLowerCase();
  const found = q ? FEATURES.filter(([name]) => name.toLowerCase().includes(q)) : [];
  $('found').replaceChildren(...found.map(([name, page]) => {
    const b = el('button', { type: 'button', textContent: name });
    b.onclick = () => { $('search').value = ''; $('search').oninput(); openPage(page); $('main').focus(); };
    return el('li', {}, b);
  }));
  if (q && !found.length) $('found').append(el('li', { className: 'muted', textContent: 'Nothing found' }));
  show($('found'), !!q);
  show($('nav'), !q);
};
$('search').onkeydown = (e) => {
  if (e.key === 'Enter') $('found').querySelector('button')?.click();
  if (e.key === 'Escape') { $('search').value = ''; $('search').oninput(); }
};

// --- devices ---
// Redrawn only when something changed, so keyboard focus and open menus stay put.
let lastPeers = '';

function action(p, key, text, onclick, title, image) {
  const b = el('button', { className: 'quiet', type: 'button' }, ...(image ? [icon(image)] : []), text);
  if (title) b.title = title;
  b.dataset.key = `${p.id}:${key}`;
  b.onclick = onclick;
  return b;
}

/** A row with a switch. `change` gets the box. */
function toggle(p, key, checked, change, text, sub) {
  const box = el('input', { type: 'checkbox', checked });
  box.dataset.key = `${p.id}:${key}`;
  box.onchange = () => change(box);
  return el('label', {}, box, el('span', { className: 'grow' }, text, ...(sub ? [el('span', { className: 'sub', textContent: sub })] : [])));
}

/** A row with a button or a menu at its end. */
const line = (text, sub, end) => el('div', { className: 'row' }, el('span', { className: 'grow' }, text, el('span', { className: 'sub', textContent: sub })), end);

const isPhone = (p) => ['android', 'ios', 'ipados'].includes(p.platform);

async function sendTo(p) {
  const files = await open({ multiple: true, directory: false });
  if (!files) return;
  await call('send_files', { peer: p.id, paths: Array.isArray(files) ? files : [files] });
}

// Phone extras (Android): battery, what's playing, Do Not Disturb, notifications, by phone id.
const phoneStates = new Map();

async function refreshPeers(force = false) {
  let list = [];
  try { list = await invoke('peers'); } catch { return; }
  for (const p of list) {
    if (p.platform === 'android' && p.connected) phoneStates.set(p.id, await invoke('phone_state', { peer: p.id }).catch(() => null));
    else phoneStates.delete(p.id);
  }
  peers = list;
  // settle on a device, so another one connecting doesn't switch the page
  if (!peers.some((p) => p.id === picked)) picked = peers.find((p) => p.connected)?.id ?? null;
  drawNotifications(peers);
  const snapshot = JSON.stringify([peers, picked, [...phoneStates]]);
  if (!force && snapshot === lastPeers) return;
  lastPeers = snapshot;
  const focused = document.activeElement?.dataset.key;
  const p = device();
  drawPicker(p);
  drawPeers();
  show($('welcome'), !p);
  show($('homeDevice'), !!p);
  if (p) drawHome(p, phoneStates.get(p.id));
  drawCamera(p);
  drawControl(p);
  fillPage();
  if (focused) document.querySelector(`[data-key="${CSS.escape(focused)}"]`)?.focus();
}

function pick(id) {
  picked = id;
  refreshPeers(true);
}

function drawPicker(p) {
  show($('device'), peers.length > 1);
  $('device').replaceChildren(...peers.map((o) => el('option', { value: o.id, textContent: o.name, selected: o.id === p.id })));
}
$('device').onchange = () => pick($('device').value);

function drawPeers() {
  show($('nopeers'), peers.length === 0);
  $('peers').replaceChildren(...peers.map((p) => {
    const use = action(p, 'use', 'Open', () => { pick(p.id); openPage('home'); });
    use.setAttribute('aria-label', `Open ${p.name}`);
    const forget = action(p, 'forget', 'Forget', async () => {
      if (await ask(`Forget ${p.name}?`, 'It will need to pair again to send anything here.', 'Forget', 'Cancel')) {
        await call('forget', { id: p.id });
        refreshPeers(true);
      }
    });
    forget.classList.add('danger');
    forget.setAttribute('aria-label', `Forget ${p.name}`);
    const name = el('span', { className: 'grow' }, p.name, el('span', { className: 'sub', textContent: p.connected ? 'Connected' : 'Not connected' }));
    // P8.4 (Windows): Phone Link shows this phone's notifications, texts and calls instead of Ferry
    if (p.phone_link !== null && p.phone_link !== undefined) {
      name.append(toggle(p, 'phonelink', p.phone_link, (box) => call('set_phone_link', { peer: p.id, linked: box.checked }), 'Phone Link shows its notifications, texts and calls'));
    }
    return el('li', {}, el('div', { className: `art small ${isPhone(p) ? 'phone' : 'laptop'}` }, el('i')), name, use, forget);
  }));
}

function drawHome(p, ps) {
  $('devName').textContent = p.name;
  const status = [p.connected ? 'Connected' : 'Not connected'];
  if (ps?.battery) status.push(`battery ${ps.battery}`);
  if (ps?.state.dnd) status.push('Do Not Disturb on');
  $('devState').textContent = status.join(', ');
  $('devState').classList.toggle('on', p.connected);
  $('devArt').className = `art ${isPhone(p) ? 'phone' : 'laptop'}`;
  const send = action(p, 'send', 'Send files…', () => sendTo(p));
  send.className = '';
  send.setAttribute('aria-label', `Send files to ${p.name}`);
  $('devSend').replaceChildren(send);

  const acts = [action(p, 'continue', 'Send clipboard', async () => notice(await call('continue_on', { peer: p.id })),
    'Send the link or text on the clipboard', 'clipboard')];
  if (p.phone && p.connected) {
    acts.push(action(p, 'ring', 'Ring phone', async () => {
      await call('ring', { peer: p.id, start: true });
      if (await ask(`${p.name} is ringing`, 'It rings at full volume, even on silent, until you stop it here or on the phone.', 'Stop ringing', 'Keep ringing')) {
        await call('ring', { peer: p.id, start: false });
      }
    }, 'Find my phone: ring it at full volume', 'bell'));
  }
  // Photos and scans from an Android phone (allowed per computer in Ferry on the phone)
  if (p.platform === 'android' && p.connected) {
    acts.push(action(p, 'photo', 'Take photo', () => takeCapture(p, false), 'Take a photo on the phone; it opens here', 'camera'));
    acts.push(action(p, 'scan', 'Scan document', () => takeCapture(p, true), 'Scan a document on the phone; the PDF opens here', 'scan'));
  }
  // the phone's Do Not Disturb; the tile changes when the phone reports back
  if (p.platform === 'android' && p.connected && ps?.state.dnd !== null && ps?.state.dnd !== undefined) {
    const dnd = action(p, 'dnd', 'Do Not Disturb', () => call('set_phone_dnd', { peer: p.id, on: !ps.state.dnd }), `Do Not Disturb on ${p.name}`, 'moon');
    dnd.setAttribute('aria-pressed', String(ps.state.dnd));
    acts.push(dnd);
  }
  // Instant hotspot: the phone shared its hotspot with this computer
  if (p.hotspot) {
    acts.push(action(p, 'hotspot', 'Use phone hotspot', async () => {
      await call('use_hotspot', { peer: p.id });
      notice(`Joining ${p.name}'s hotspot. If the phone asks, tap Turn on hotspot there.`);
      refreshHotspot();
    }, "Join this phone's hotspot (Android asks you to turn it on with one tap)", 'hotspot'));
  }
  $('actions').replaceChildren(...acts);

  // what the phone is playing, with its controls
  const playing = ps?.state.playing;
  show($('playing'), !!playing);
  if (playing) {
    const ctl = (key, image, label, cmd) => {
      const b = action(p, key, '', () => call('media', { peer: p.id, cmd }), label, image);
      b.setAttribute('aria-label', label);
      return b;
    };
    $('playing').replaceChildren(
      el('span', { className: 'grow' }, playing.title || playing.app, el('span', { className: 'sub', textContent: playing.title ? playing.artist || playing.app : '' })),
      ctl('prev', 'previous', 'Previous', 'previous'),
      ctl('pp', playing.playing ? 'pause' : 'play', playing.playing ? 'Pause' : 'Play', 'play_pause'),
      ctl('next', 'next', 'Next', 'next'));
  }
}

function drawCamera(p) {
  const rows = [];
  // P11: any phone (Android, iPhone) as a camera here
  if (p && isPhone(p) && p.connected) {
    rows.push(line(`Use ${p.name} as a camera`, 'Turn on Camera in Ferry on the phone first',
      action(p, 'camera', 'Open', () => call('open_camera', { peer: p.id }), 'Use this phone as a camera')));
  }
  // the phone's music and video sound, played here (Android asks on the phone first)
  if (p?.phone && p.connected) {
    const on = FerrySound.isPlaying(p.id);
    const sound = action(p, 'sound', on ? 'Stop' : 'Play', async () => {
      if (FerrySound.isPlaying(p.id)) { await FerrySound.stop(p.id); refreshPeers(true); return; }
      notice(`Allow it on ${p.name}: Android asks before sharing its sound.`, 60000);
      try {
        await FerrySound.start(p.id, (why) => { notice(why); refreshPeers(true); });
        notice(`Playing ${p.name}'s sound here`);
      } catch (e) {
        notice(String(e), 20000);
      }
      refreshPeers(true);
    }, on ? 'Stop phone sound' : 'Play phone sound here');
    sound.setAttribute('aria-pressed', String(on));
    rows.push(line("Play the phone's sound here", 'Turn on Sound for this computer in Ferry on the phone first', sound));
  }
  $('cameraRows').replaceChildren(...rows);
  show($('cameraRows'), rows.length > 0);
  show($('cameraNone'), rows.length === 0);
}

function drawControl(p) {
  const rows = [];
  const allow = (text) => toggle(p, 'input', p.remote_input, (box) => call('set_remote_input', { peer: p.id, allowed: box.checked }), text, 'Ctrl+Alt+Esc stops it');
  // P9: a computer beside this one shares the mouse and keyboard
  if (p?.computer) {
    const side = el('select', {});
    side.dataset.key = `${p.id}:side`;
    side.setAttribute('aria-label', `Where ${p.name} sits`);
    for (const [v, t] of [['', 'Not beside this one'], ['left', 'On the left'], ['right', 'On the right'], ['above', 'Above'], ['below', 'Below']]) {
      side.append(el('option', { value: v, textContent: t, selected: (p.side ?? '') === v }));
    }
    side.onchange = async () => { await call('set_layout', { peer: p.id, side: side.value }); refreshPeers(); };
    rows.push(line(`Where ${p.name} sits`, 'Move the pointer past that edge to use it there', side), allow(`${p.name} can use my mouse and keyboard`));
  }
  // the phone as a remote: its touchpad and keyboard here, and the commands saved here
  if (p?.phone) {
    rows.push(allow(`${p.name} can be a touchpad and keyboard for this computer`),
      toggle(p, 'commands', p.run_commands, (box) => call('set_command_peer', { peer: p.id, allowed: box.checked }), `${p.name} can run my saved commands`));
    if (p.connected) {
      rows.push(line("Use the phone's screen here", 'Needs developer mode with wireless debugging, and Remote phone on in Ferry on the phone',
        action(p, 'remote', 'Open', () => call('open_remote', { peer: p.id }))));
    }
  }
  $('controlRows').replaceChildren(...rows);
  show($('controlRows'), rows.length > 0);
  show($('controlNone'), rows.length === 0);
  $('controlNone').textContent = p ? `${p.name} can't share a mouse or keyboard with this computer.` : 'Add a device first.';
}

// Files dropped on the window go to the device that's open.
window.__TAURI__.webview.getCurrentWebview().onDragDropEvent((e) => {
  if (e.payload.type !== 'drop' || !e.payload.paths.length) return;
  const p = device();
  if (!p) return notice('Add a device first, then drop files here to send them.');
  call('send_files', { peer: p.id, paths: e.payload.paths });
});

// --- pairing ---
// Only one way of pairing shows at a time.
function closePairing(except) {
  if (except !== 'qr' && !$('qrBox').hidden) $('closeQr').onclick();
  if (except !== 'code' && !$('codeBox').hidden) $('closeCode').onclick();
  if (except !== 'type' && !$('typeBox').hidden) $('closeType').onclick();
}

$('showQr').onclick = async () => {
  closePairing('qr');
  const t = await call('new_ticket');
  $('qr').innerHTML = t.svg;
  show($('qrBox'), true);
};
$('closeQr').onclick = () => { show($('qrBox'), false); invoke('cancel_ticket'); };

$('showCode').onclick = async () => {
  closePairing('code');
  const c = await call('start_code');
  $('code').textContent = c.slice(0, 4) + ' ' + c.slice(4);
  show($('codeBox'), true);
};
$('closeCode').onclick = () => { show($('codeBox'), false); invoke('stop_code'); };

let pairWith = null;
let scan = null;
let lastNearby = '';
$('typeCode').onclick = () => {
  closePairing('type');
  show($('typeBox'), true);
  pairWith = null;
  lastNearby = '';
  const tick = async () => {
    const list = await invoke('pairing_devices').catch(() => []);
    // redraw only on a change, so the focused device keeps its focus
    const snapshot = JSON.stringify([list, pairWith?.id]);
    if (snapshot === lastNearby) return;
    lastNearby = snapshot;
    const ul = $('nearby');
    const hadFocus = ul.contains(document.activeElement) ? document.activeElement.dataset.key : null;
    ul.replaceChildren();
    show($('nonearby'), list.length === 0);
    for (const d of list) {
      const chosen = pairWith?.id === d.id;
      const b = el('button', { type: 'button', className: `pick${chosen ? ' selected' : ''}`, textContent: d.name });
      b.setAttribute('aria-pressed', String(chosen));
      b.dataset.key = d.id;
      b.onclick = () => { pairWith = d; $('codeInput').disabled = false; $('pairCode').disabled = false; $('codeInput').focus(); tick(); };
      ul.append(el('li', {}, b));
    }
    if (hadFocus) ul.querySelector(`[data-key="${CSS.escape(hadFocus)}"]`)?.focus();
  };
  tick();
  scan = setInterval(tick, 2000);
};
$('closeType').onclick = () => {
  show($('typeBox'), false);
  clearInterval(scan);
  pairWith = null;
  $('codeInput').disabled = true;
  $('pairCode').disabled = true;
};
$('pairCode').onclick = async () => {
  if (!pairWith) return;
  const name = await call('pair_code', { id: pairWith.id, addrs: pairWith.addrs, code: $('codeInput').value });
  notice(`Paired with ${name}`);
  $('codeInput').value = '';
  $('closeType').onclick();
  refreshPeers(true);
};
$('pairTicket').onclick = async () => {
  const name = await call('pair_ticket', { ticket: $('ticketInput').value });
  notice(`Paired with ${name}`);
  $('ticketInput').value = '';
  refreshPeers(true);
};

// --- phone notifications: the phone's buttons, a reply box, Dismiss (dismissed on the phone too) ---
let replying = null; // { peer, key, button } while a reply box is open
let lastNotifs = '';
function drawNotifications(peers) {
  const names = new Map(peers.map((p) => [p.id, p.name]));
  const items = [];
  for (const [peer, ps] of phoneStates) for (const n of ps?.state.notifications ?? []) items.push({ peer, n });
  const snapshot = JSON.stringify([items, replying]);
  if (snapshot === lastNotifs) return;
  lastNotifs = snapshot;
  const ul = $('notifList');
  const focused = ul.contains(document.activeElement) ? document.activeElement.dataset.key : null;
  const typed = ul.querySelector('input')?.value ?? '';
  ul.replaceChildren();
  show($('notifs'), items.length > 0);
  for (const { peer, n } of items) {
    const head = [n.title || n.app, n.title ? n.app : '', phoneStates.size > 1 ? names.get(peer) : ''].filter(Boolean);
    const body = el('span', { className: 'grow' }, head[0], el('span', { className: 'sub', textContent: [head.slice(1).join(', '), n.text].filter(Boolean).join(': ') }));
    const btn = (key, text, onclick) => {
      const b = el('button', { className: 'quiet', type: 'button', textContent: text });
      b.dataset.key = `${peer}:${n.key}:${key}`;
      b.onclick = onclick;
      return b;
    };
    const li = el('li', { className: 'notif' }, el('div', { className: 'head' }, body));
    const acts = el('div', { className: 'row' });
    for (const b of n.buttons) {
      acts.append(btn(`b:${b.id}`, b.title, async () => {
        if (b.reply) { replying = { peer, key: n.key, button: b.id, title: b.title }; lastNotifs = ''; drawNotifications(peers); return; }
        await call('notification_action', { peer, key: n.key, button: b.id, reply: '' });
        refreshPeers(true);
      }));
    }
    acts.append(btn('dismiss', 'Dismiss', async () => { await call('notification_dismiss', { peer, key: n.key }); refreshPeers(true); }));
    li.append(acts);
    if (replying && replying.peer === peer && replying.key === n.key) {
      const input = el('input', { placeholder: replying.title, value: typed });
      input.setAttribute('aria-label', `${replying.title} to ${n.title || n.app}`);
      input.dataset.key = `${peer}:${n.key}:reply`;
      const send = async () => {
        await call('notification_action', { peer, key: n.key, button: replying.button, reply: input.value });
        replying = null;
        notice('Reply sent');
        refreshPeers(true);
      };
      input.onkeydown = (e) => { if (e.key === 'Enter') send(); if (e.key === 'Escape') { replying = null; lastNotifs = ''; drawNotifications(peers); } };
      li.append(el('div', { className: 'row' }, input, btn('send', 'Send', send)));
      setTimeout(() => input.focus());
    }
    ul.append(li);
  }
  if (focused) ul.querySelector(`[data-key="${CSS.escape(focused)}"]`)?.focus();
}
listen('phone', () => refreshPeers());
listen('notification-reply', async (e) => {
  const { peer, key, button } = e.payload;
  const n = phoneStates.get(peer)?.state.notifications.find((x) => x.key === key);
  const b = n?.buttons.find((x) => x.id === button);
  if (!b) return;
  replying = { peer, key, button, title: b.title };
  lastNotifs = '';
  refreshPeers(true);
});

// --- the phone's files: one folder at a time, as the phone last listed it ---
let filesPeer = null;
let filesPath = '';
let filesPicked = new Set();
async function openFiles(p) {
  filesPeer = p;
  $('filesTitle').textContent = `On ${p.name}`;
  await listFolder('');
}
async function listFolder(path) {
  filesPath = path;
  filesPicked = new Set();
  $('fileList').replaceChildren();
  $('filesDownload').disabled = true;
  $('filesNote').textContent = 'Asking the phone…';
  drawCrumbs([]);
  const asked = path;
  await call('fs_list', { peer: filesPeer.id, path });
  setTimeout(() => {
    if (filesPeer && filesPath === asked && $('filesNote').textContent === 'Asking the phone…') {
      $('filesNote').textContent = 'The phone didn\'t answer. Open Ferry on the phone and check that Files is on for this computer.';
    }
  }, 5000);
}
function drawCrumbs(crumbs) {
  const nav = $('crumbs');
  const root = el('button', { className: 'quiet', type: 'button', textContent: filesPeer?.name ?? 'Phone' });
  root.onclick = () => listFolder('');
  nav.replaceChildren(root);
  for (const c of crumbs) {
    const b = el('button', { className: 'quiet', type: 'button', textContent: c.name });
    b.onclick = () => listFolder(c.path);
    nav.append(' › ', b);
  }
}
listen('fs-list', (e) => {
  const { peer, path, crumbs, entries, error } = e.payload;
  if (!filesPeer || peer !== filesPeer.id || path !== filesPath) return;
  drawCrumbs(crumbs);
  $('filesNote').textContent = error || (entries.length ? '' : 'This folder is empty.');
  const ul = $('fileList');
  ul.replaceChildren();
  for (const f of entries) {
    const sub = f.dir ? 'Folder' : [bytes(f.size), f.modified_ms ? when(f.modified_ms) : ''].filter(Boolean).join(', ');
    const pick = el('input', { type: 'checkbox' });
    pick.setAttribute('aria-label', `Select ${f.name}`);
    pick.onchange = () => {
      if (pick.checked) filesPicked.add(f.name); else filesPicked.delete(f.name);
      $('filesDownload').disabled = filesPicked.size === 0;
    };
    const name = f.dir
      ? el('button', { className: 'link', type: 'button', onclick: () => listFolder(path ? `${path}/${f.name}` : f.name) }, icon('folder'), f.name)
      : el('span', { textContent: f.name });
    ul.append(el('li', {}, pick, el('span', { className: 'grow' }, name, el('span', { className: 'sub', textContent: sub }))));
  }
});
$('filesDownload').onclick = async () => {
  const names = [...filesPicked];
  if (!names.length) return;
  await call('fs_get', { peer: filesPeer.id, dir: filesPath, names });
  $('filesNote').textContent = `Downloading ${names.length === 1 ? names[0] : `${names.length} items`} to ${$('dlDir').textContent}…`;
};
$('filesUpload').onclick = async () => {
  const picked = await open({ multiple: true, directory: false });
  if (!picked || !filesPeer) return;
  const paths = Array.isArray(picked) ? picked : [picked];
  await call('send_files', { peer: filesPeer.id, paths });
  $('filesNote').textContent = 'Sending to Download/Ferry on the phone…';
};

// --- texts (from an Android phone) ---
let textsPeer = null;
let openThread = null;
function when(ms) {
  const d = new Date(ms);
  return d.toDateString() === new Date().toDateString() ? d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }) : d.toLocaleDateString();
}
// --- Photos and scans from the phone ---
let photosPeer = null;
const pickedPhotos = new Set();
async function openPhotos(p) {
  photosPeer = p;
  pickedPhotos.clear();
  $('photosTitle').textContent = `Recent photos on ${p.name}`;
  $('photosNote').textContent = 'Asking the phone…';
  show($('photosNote'), true);
  $('photoGrid').replaceChildren();
  $('photosGet').disabled = true;
  await call('photos_list', { peer: p.id });
}
async function takeCapture(p, scan) {
  const time = new Date().toLocaleTimeString([], { hour12: false }).replace(/:/g, '.');
  notice(await call('capture', { peer: p.id, scan, time }));
}
$('photosGet').onclick = async () => {
  if (!photosPeer || pickedPhotos.size === 0) return;
  await call('photos_get', { peer: photosPeer.id, ids: [...pickedPhotos] });
  notice(`Copying ${pickedPhotos.size === 1 ? 'the photo' : `${pickedPhotos.size} photos`} to your downloads folder.`);
};
listen('photo-list', (e) => {
  if (!photosPeer || e.payload.peer !== photosPeer.id) return;
  const { photos, note } = e.payload;
  $('photosNote').textContent = note || (photos.length ? '' : 'No photos on the phone.');
  show($('photosNote'), !!$('photosNote').textContent);
  const ul = $('photoGrid');
  ul.replaceChildren();
  for (const ph of photos) {
    const box = el('input', { type: 'checkbox' });
    box.setAttribute('aria-label', ph.name);
    box.onchange = () => {
      if (box.checked) pickedPhotos.add(ph.id); else pickedPhotos.delete(ph.id);
      $('photosGet').disabled = pickedPhotos.size === 0;
    };
    const pic = ph.preview ? el('img', { src: ph.preview, alt: '' }) : el('span', {});
    ul.append(el('li', {}, el('label', { title: `${ph.name}${ph.taken_ms ? ` · ${when(ph.taken_ms)}` : ''}` }, pic, box, el('span', { className: 'name', textContent: ph.name }))));
  }
});

async function openTexts(p) {
  textsPeer = p;
  openThread = null;
  $('textsTitle').textContent = `Texts on ${p.name}`;
  show($('threadsBox'), true);
  show($('convBox'), false);
  $('threads').replaceChildren();
  show($('nothreads'), true);
  await call('sms_threads', { peer: p.id });
}
$('backThreads').onclick = () => { openThread = null; show($('convBox'), false); show($('threadsBox'), true); call('sms_threads', { peer: textsPeer.id }); };
listen('sms-threads', (e) => {
  if (!textsPeer || e.payload.peer !== textsPeer.id) return;
  show($('nothreads'), false);
  const ul = $('threads');
  ul.replaceChildren();
  for (const t of e.payload.threads) {
    const b = el('button', { type: 'button', className: `link${t.unread > 0 ? ' unread' : ''}` },
      el('span', { className: 'grow' }, t.who, el('span', { className: 'sub', textContent: t.snippet })), el('span', { className: 'sub', textContent: when(t.date_ms) }));
    b.onclick = async () => {
      openThread = t;
      $('convTitle').textContent = t.who;
      $('conv').replaceChildren();
      show($('threadsBox'), false);
      show($('convBox'), true);
      await call('sms_messages', { peer: textsPeer.id, thread: t.id });
    };
    ul.append(el('li', {}, b));
  }
});
listen('sms-messages', (e) => {
  // conversation numbers are each phone's own: another phone may have the same one
  if (!openThread || e.payload.peer !== textsPeer?.id || e.payload.thread !== openThread.id) return;
  const ul = $('conv');
  ul.replaceChildren(...e.payload.texts.map((m) => el('li', { className: m.outgoing ? 'out' : '', textContent: m.body, title: when(m.date_ms) })));
  ul.scrollTop = ul.scrollHeight;
});
listen('sms-new', (e) => {
  if (!textsPeer || e.payload.peer !== textsPeer.id) return;
  if (openThread && e.payload.thread === openThread.id) call('sms_messages', { peer: textsPeer.id, thread: openThread.id });
  else if (!openThread) call('sms_threads', { peer: textsPeer.id });
});
$('replySend').onclick = async () => {
  const body = $('replyInput').value;
  if (!openThread || !body.trim()) return;
  await call('sms_send', { peer: textsPeer.id, address: openThread.address, body });
  $('replyInput').value = '';
  $('conv').append(el('li', { className: 'out', textContent: body }));
};
$('replyInput').onkeydown = (e) => { if (e.key === 'Enter') $('replySend').onclick(); };

// --- codes from texts (P8.2): never stored; gone after expire_s ---
listen('code', (e) => {
  const { code, sender, expire_s } = e.payload;
  const copy = el('button', { textContent: 'Copy' });
  const li = el('li', {}, el('span', { className: 'grow' }, code, el('span', { className: 'sub', textContent: sender ? `From ${sender}` : 'From a text' })), copy);
  copy.onclick = async () => { await call('copy_code', { code }); copy.textContent = 'Copied'; };
  $('codeList').prepend(li);
  show($('codes'), true);
  setTimeout(() => { li.remove(); show($('codes'), $('codeList').children.length > 0); }, expire_s * 1000);
});

// --- calls (P8.1): Windows without Phone Link, and Linux ---
let ringing = null;
listen('call', (e) => {
  const c = e.payload;
  if (c.state === 'idle') { if (ringing?.peer === c.peer) { ringing = null; show($('callBox'), false); } return; }
  ringing = c;
  $('callTitle').textContent = c.state === 'ringing' ? `${c.who} is calling` : `On a call with ${c.who}`;
  $('callSub').textContent = c.state === 'ringing' ? 'The call stays on your phone; answer to talk there.' : 'Talk on your phone.';
  show($('callRing'), c.state === 'ringing');
  show($('callReplyRow'), c.state === 'ringing' && !!c.number);
  show($('callHang'), c.state === 'active');
  show($('callBox'), true);
});
$('callAnswer').onclick = () => ringing && call('call_command', { peer: ringing.peer, answer: true });
$('callDecline').onclick = () => ringing && call('call_command', { peer: ringing.peer, answer: false });
$('callHang').onclick = $('callDecline').onclick;
$('callReplySend').onclick = async () => {
  const body = $('callReply').value;
  if (!ringing || !body.trim()) return;
  await call('call_reply', { peer: ringing.peer, number: ringing.number, body });
  $('callReply').value = '';
};

// --- cursor and keyboard (P9) ---
listen('control-controlled', (e) => {
  const who = e.payload;
  $('controlledText').textContent = who ? `${who} is using this computer's mouse and keyboard. Ctrl+Alt+Esc stops it.` : '';
  show($('controlled'), !!who);
});
listen('control-using', (e) => {
  $('using').textContent = e.payload ? 'Your mouse and keyboard are on the other computer. Ctrl+Alt+Esc brings them back.' : '';
  show($('using'), !!e.payload);
});
$('controlledStop').onclick = () => invoke('stop_remote_input');

// --- sharing with anyone nearby (P13.3) ---
let dropTimer = null;
function drawDrop(w) {
  clearInterval(dropTimer);
  show($('dropBox'), !!w);
  $('dropOpen').textContent = w ? 'Receive for 10 more minutes' : 'Receive from anyone for 10 minutes';
  if (!w) return;
  $('dropQr').innerHTML = w.qr;
  $('dropLinks').replaceChildren(...w.urls.map((u) => el('li', {}, el('span', { className: 'grow', textContent: u }))));
  show($('dropSharedBox'), w.shared.length > 0);
  $('dropShared').replaceChildren(...w.shared.map((n) => el('li', { textContent: n })));
  const tick = () => {
    const left = Math.max(0, Math.round((w.until_unix_ms - Date.now()) / 60000));
    $('dropUntil').textContent = left > 0 ? `Receiving from anyone for ${left} more minute${left === 1 ? '' : 's'}.` : 'Closing…';
  };
  tick();
  dropTimer = setInterval(tick, 15000);
}
$('dropOpen').onclick = async () => drawDrop(await call('drop_open'));
$('dropClose').onclick = async () => { await call('drop_close'); drawDrop(null); };
$('dropShare').onclick = async () => {
  const picked = await open({ multiple: true, directory: false });
  if (!picked) return;
  drawDrop(await call('drop_share', { paths: Array.isArray(picked) ? picked : [picked] }));
  notice('Anyone with the link can download these until the window closes.');
};
listen('drop-window', async () => drawDrop(await invoke('drop_window').catch(() => null)));
listen('drop-saved', (e) => notice(`Received ${e.payload.name} from ${e.payload.from}`));

let dropScan = null;
let lastTargets = '';
$('dropSend').onclick = () => {
  show($('dropSendBox'), true);
  lastTargets = '';
  const tick = async () => {
    const list = await invoke('drop_targets').catch(() => []);
    const snapshot = JSON.stringify(list);
    if (snapshot === lastTargets) return;
    lastTargets = snapshot;
    show($('noDropTargets'), list.length === 0);
    $('dropTargets').replaceChildren(...list.map((d) => {
      const b = el('button', { type: 'button', className: 'pick', textContent: `Send to ${d.name}…` });
      b.onclick = async () => {
        const picked = await open({ multiple: true, directory: false });
        if (!picked) return;
        notice(`Waiting for ${d.name} to accept…`, 130000);
        const saved = await call('drop_send', { id: d.id, addrs: d.addrs, paths: Array.isArray(picked) ? picked : [picked] });
        notice(`${d.name} accepted and saved ${saved.length === 1 ? saved[0] : `${saved.length} files`}.`);
      };
      return el('li', {}, b);
    }));
  };
  tick();
  clearInterval(dropScan);
  dropScan = setInterval(tick, 2000);
};
$('dropSendClose').onclick = () => { show($('dropSendBox'), false); clearInterval(dropScan); };

// --- transfers ---
function drawTransfers(rows) {
  const ul = $('transfers');
  ul.replaceChildren();
  show($('notransfers'), rows.length === 0);
  for (const r of rows) {
    const sub = r.state === 'running' ? `${bytes(r.done)} of ${bytes(r.total)}` : (r.detail || (r.state === 'done' ? 'Done' : r.state));
    const body = el('span', { className: 'grow' }, r.title, el('span', { className: 'sub', textContent: sub }));
    if (r.state === 'running') body.append(el('progress', { max: Math.max(r.total, 1), value: r.done }));
    const li = el('li', {}, body);
    if (r.state === 'running') {
      const c = el('button', { textContent: 'Cancel', className: 'quiet' });
      c.onclick = () => invoke('cancel_transfer', { id: r.id });
      li.append(c);
    } else if (r.saved) {
      const s = el('button', { textContent: 'Show', className: 'quiet' });
      s.onclick = () => window.__TAURI__.opener.revealItemInDir(r.saved);
      li.append(s);
    }
    ul.append(li);
  }
}

// --- settings ---
async function loadSettings() {
  const s = await invoke('get_settings');
  $('setClip').checked = s.clipboard_sync;
  $('setLinks').checked = s.open_links;
  $('setNotif').checked = s.phone_notifications;
  $('setHotspot').checked = s.instant_hotspot;
  $('setUnlock').checked = s.unlock;
  $('setUpdates').checked = s.auto_update_check;
  $('setDnd').checked = s.dnd_sync;
  const dnd = await invoke('dnd_mechanism').catch(() => '');
  const where = { gnome: 'GNOME', kde: 'Plasma', focus: 'Windows' }[dnd];
  show($('dndRow'), !!where);
  $('dndText').textContent = dnd === 'focus'
    ? 'Do Not Disturb follows my phone (a Windows Focus session), and my phone follows this computer'
    : `Do Not Disturb in ${where} follows my phone, and my phone follows this computer`;
  $('dlDir').textContent = await invoke('download_dir');
  const save = async () => {
    s.clipboard_sync = $('setClip').checked;
    s.open_links = $('setLinks').checked;
    s.phone_notifications = $('setNotif').checked;
    s.instant_hotspot = $('setHotspot').checked;
    s.unlock = $('setUnlock').checked;
    s.auto_update_check = $('setUpdates').checked;
    s.dnd_sync = $('setDnd').checked;
    await call('set_settings', { settings: s });
  };
  for (const id of ['setClip', 'setLinks', 'setNotif', 'setHotspot', 'setUpdates', 'setDnd']) $(id).onchange = save;
  $('setUnlock').onchange = async () => { await save(); refreshUnlock(); };
  refreshUnlock();
  // commands a phone may run (by name; the command line stays here)
  const drawCommands = () => {
    $('cmdList').replaceChildren(...s.commands.map((c, i) => {
      const rm = el('button', { className: 'quiet', type: 'button', textContent: 'Remove' });
      rm.setAttribute('aria-label', `Remove ${c.name}`);
      rm.onclick = async () => { s.commands.splice(i, 1); await save(); drawCommands(); };
      return el('li', {}, el('span', { className: 'grow' }, c.name, el('span', { className: 'sub', textContent: c.command })), rm);
    }));
  };
  drawCommands();
  $('cmdAdd').onclick = async () => {
    const name = $('cmdName').value.trim();
    const command = $('cmdLine').value.trim();
    if (!name || !command) return notice('Give the command a name and the command line to run.');
    s.commands.push({ id: crypto.randomUUID(), name, command });
    await save();
    $('cmdName').value = '';
    $('cmdLine').value = '';
    drawCommands();
  };
}

// --- Unlocking the lock screen with the phone (Linux) ---
async function refreshUnlock() {
  let linux = false, phone = null, code = null;
  try { [linux, phone, code] = await invoke('unlock_state'); } catch { return; }
  show($('unlockBox'), linux);
  const on = $('setUnlock').checked;
  $('unlockState').textContent = !on
    ? 'Your phone asks for its fingerprint, face or screen lock each time. Your password always works too.'
    : phone
      ? `${phone} can unlock this computer (code ${code}). Add Ferry's line to your screen locker's PAM file as the README shows, if you haven't.`
      : 'Now turn on Unlock for this computer in Ferry on your Android phone, and check that both show the same code.';
  show($('unlockForget'), !!phone);
}
$('unlockForget').onclick = async () => { await call('unlock_forget'); refreshUnlock(); };

// --- Check for Updates (GitHub releases; the download itself happens on the release page) ---
function showUpdate(info) {
  const offer = !!(info && info.newer && info.latest);
  show($('getUpdate'), offer);
  if (offer) $('getUpdate').textContent = `Download Ferry ${info.latest}`;
}
async function setUpUpdates() {
  $('version').textContent = `Ferry ${await invoke('app_version')}`;
  $('getUpdate').onclick = () => invoke('open_update');
  $('checkUpdates').onclick = async () => {
    const out = $('updateResult');
    $('checkUpdates').disabled = true;
    out.textContent = 'Checking…';
    show(out, true);
    try {
      const info = await invoke('check_updates');
      out.textContent = info.newer
        ? `Ferry ${info.latest} is available. You have ${info.current}.`
        : info.latest ? `Ferry ${info.current} is the newest version.` : 'No release of Ferry has been published yet.';
      showUpdate(info);
    } catch (e) {
      out.textContent = `Couldn't check for updates: ${e}`;
    } finally {
      $('checkUpdates').disabled = false;
    }
  };
  listen('update-found', (e) => showUpdate(e.payload));
  showUpdate(await invoke('update_found')); // a daily check may have found one before the window opened
}

// --- questions from the Rust side (pairing codes, direct Wi-Fi link) ---
const prompts = promptQueue({
  show: (q) => {
    $('promptTitle').textContent = q.title;
    $('promptText').textContent = q.text;
    $('promptYes').textContent = q.yes;
    $('promptNo').textContent = q.no;
    $('prompt').showModal();
  },
  close: () => $('prompt').close(),
});
$('promptYes').onclick = () => prompts.answer(true);
$('promptNo').onclick = () => prompts.answer(false);
$('prompt').oncancel = (e) => { e.preventDefault(); prompts.dismiss(); }; // it closes the dialog itself
$('prompt').onclose = () => { if (!$('prompt').open) prompts.dismiss(); };

const ask = (title, text, yes, no, life) => prompts.ask({ title, text, yes, no }, life);

listen('prompt', async (e) => {
  const p = e.payload;
  const yes = await ask(p.title, p.text, p.yes, p.no, PROMPT_LIFE);
  invoke('answer', { id: p.id, yes });
});
listen('transfers', (e) => drawTransfers(e.payload));
listen('notice', (e) => notice(e.payload));
listen('ticket', (e) => { $('qr').innerHTML = e.payload.svg; });
listen('status', (e) => { $('status').textContent = e.payload; });
listen('ready', start);

async function start() {
  $('status').textContent = await invoke('status');
  try { $('me').textContent = await invoke('device_name'); } catch { return; }
  await loadSettings();
  const off = await invoke('control_unavailable');
  $('controlOff').textContent = off;
  show($('controlOff'), !!off);
  drawTransfers(await invoke('transfers'));
  drawDrop(await invoke('drop_window').catch(() => null));
  refreshPeers(true);
}

openPage('home');
setUpUpdates();
start();
setInterval(() => refreshPeers(), 3000);

// --- Instant hotspot: joined or joining a phone's hotspot ---
async function refreshHotspot() {
  let joined = false;
  let trying = false;
  try { [joined, trying] = await invoke('hotspot_state'); } catch { return; }
  show($('hotspotBar'), joined || trying);
  show($('leaveHotspot'), joined || trying);
  $('hotspotText').textContent = joined ? "Using your phone's hotspot." : "Joining your phone's hotspot…";
}
$('leaveHotspot').onclick = async () => { await call('leave_hotspot'); refreshHotspot(); };
listen('hotspot', () => refreshHotspot());
setInterval(() => refreshHotspot(), 5000);
