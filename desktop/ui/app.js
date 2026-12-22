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

function bytes(n) {
  const u = ['KB', 'MB', 'GB', 'TB'];
  if (n < 1000) return `${n} bytes`;
  let v = n / 1000, i = 0;
  while (v >= 1000 && i < u.length - 1) { v /= 1000; i++; }
  return `${v < 10 ? v.toFixed(1) : v.toFixed(0)} ${u[i]}`;
}

function notice(text) {
  $('notice').textContent = text;
  show($('notice'), !!text);
  if (text) setTimeout(() => show($('notice'), false), 8000);
}

async function call(cmd, args) {
  try { return await invoke(cmd, args); }
  catch (e) { notice(String(e)); throw e; }
}

// --- devices ---
async function refreshPeers() {
  let peers = [];
  try { peers = await invoke('peers'); } catch { return; }
  const ul = $('peers');
  ul.replaceChildren();
  show($('nopeers'), peers.length === 0);
  for (const p of peers) {
    const send = el('button', { textContent: 'Send files…' });
    send.onclick = async () => {
      const picked = await open({ multiple: true, directory: false });
      if (!picked) return;
      const paths = Array.isArray(picked) ? picked : [picked];
      await call('send_files', { peer: p.id, paths });
    };
    const remote = el('button', { textContent: 'Use phone', className: 'quiet', title: 'Show and use this phone here (developer mode: wireless debugging on, Remote phone on in Ferry on the phone)' });
    remote.onclick = () => call('open_remote', { peer: p.id });
    const texts = el('button', { textContent: 'Texts', className: 'quiet' });
    texts.onclick = () => openTexts(p);
    const cont = el('button', { textContent: 'Continue on', className: 'quiet', title: 'Send the link or text on the clipboard' });
    cont.onclick = async () => notice(await call('continue_on', { peer: p.id }));
    const forget = el('button', { textContent: 'Forget', className: 'quiet' });
    forget.onclick = async () => {
      if (await ask(`Forget ${p.name}?`, 'It will need to pair again to send anything here.', 'Forget', 'Cancel')) {
        await call('forget', { id: p.id });
        refreshPeers();
      }
    };
    const state = p.connected ? 'Connected' : 'Not connected';
    const row = el('li', {}, el('span', { className: 'grow' }, p.name, el('span', { className: 'sub', textContent: state })), send);
    if (p.phone && p.connected) row.append(texts, remote);
    // P11: any phone (Android, iPhone) as a camera here
    if ((p.platform === 'android' || p.platform === 'ios' || p.platform === 'ipados') && p.connected) {
      const cam = el('button', { textContent: 'Camera', className: 'quiet', title: 'Use this phone as a camera (turn on Camera in Ferry on the phone)' });
      cam.onclick = () => call('open_camera', { peer: p.id });
      row.append(cam);
    }
    row.append(cont, forget);
    // P9: a computer beside this one shares the mouse and keyboard
    if (p.computer) {
      const side = el('select', { title: `Where ${p.name} sits beside this computer` });
      for (const [v, t] of [['', 'Not beside'], ['left', 'On the left'], ['right', 'On the right'], ['above', 'Above'], ['below', 'Below']]) {
        side.append(el('option', { value: v, textContent: t, selected: p.side === v }));
      }
      side.onchange = async () => { await call('set_layout', { peer: p.id, side: side.value }); refreshPeers(); };
      const allow = el('input', { type: 'checkbox', checked: p.remote_input });
      allow.onchange = () => call('set_remote_input', { peer: p.id, allowed: allow.checked });
      row.append(side, el('label', { className: 'sub', title: `${p.name} can use this computer's mouse and keyboard; Ctrl+Alt+Esc stops it` }, allow, ' Can use my mouse and keyboard'));
    }
    // P8.4 (Windows): Phone Link shows this phone's notifications, texts and calls instead of Ferry
    if (p.phone_link !== null && p.phone_link !== undefined) {
      const box = el('input', { type: 'checkbox', checked: p.phone_link });
      box.onchange = () => call('set_phone_link', { peer: p.id, linked: box.checked });
      row.append(el('label', { className: 'sub', title: 'Phone Link shows its notifications, texts and calls' }, box, ' Phone Link'));
    }
    ul.append(row);
  }
}

// --- pairing ---
$('showQr').onclick = async () => {
  const t = await call('new_ticket');
  $('qr').innerHTML = t.svg;
  show($('qrBox'), true);
};
$('closeQr').onclick = () => { show($('qrBox'), false); invoke('cancel_ticket'); };

$('showCode').onclick = async () => {
  const c = await call('start_code');
  $('code').textContent = c.slice(0, 4) + ' ' + c.slice(4);
  show($('codeBox'), true);
};
$('closeCode').onclick = () => { show($('codeBox'), false); invoke('stop_code'); };

let picked = null;
let scan = null;
$('typeCode').onclick = () => {
  show($('typeBox'), true);
  picked = null;
  const tick = async () => {
    const list = await invoke('pairing_devices').catch(() => []);
    const ul = $('nearby');
    ul.replaceChildren();
    show($('nonearby'), list.length === 0);
    for (const d of list) {
      const li = el('li', { className: picked?.id === d.id ? 'selected' : '' }, el('span', { className: 'grow', textContent: d.name }));
      li.onclick = () => { picked = d; $('codeInput').disabled = false; $('pairCode').disabled = false; $('codeInput').focus(); tick(); };
      ul.append(li);
    }
  };
  tick();
  scan = setInterval(tick, 2000);
};
$('closeType').onclick = () => { show($('typeBox'), false); clearInterval(scan); };
$('pairCode').onclick = async () => {
  if (!picked) return;
  const name = await call('pair_code', { id: picked.id, addrs: picked.addrs, code: $('codeInput').value });
  notice(`Paired with ${name}`);
  $('codeInput').value = '';
  $('closeType').onclick();
  refreshPeers();
};
$('pairTicket').onclick = async () => {
  const name = await call('pair_ticket', { ticket: $('ticketInput').value });
  notice(`Paired with ${name}`);
  $('ticketInput').value = '';
  refreshPeers();
};

// --- texts (from an Android phone) ---
let textsPeer = null;
let openThread = null;
function when(ms) {
  const d = new Date(ms);
  return d.toDateString() === new Date().toDateString() ? d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }) : d.toLocaleDateString();
}
async function openTexts(p) {
  textsPeer = p;
  openThread = null;
  $('textsTitle').textContent = `Texts on ${p.name}`;
  show($('texts'), true);
  show($('threadsBox'), true);
  show($('convBox'), false);
  $('threads').replaceChildren();
  show($('nothreads'), true);
  await call('sms_threads', { peer: p.id });
}
$('closeTexts').onclick = () => { show($('texts'), false); textsPeer = null; };
$('backThreads').onclick = () => { openThread = null; show($('convBox'), false); show($('threadsBox'), true); call('sms_threads', { peer: textsPeer.id }); };
listen('sms-threads', (e) => {
  if (!textsPeer || e.payload.peer !== textsPeer.id) return;
  show($('nothreads'), false);
  const ul = $('threads');
  ul.replaceChildren();
  for (const t of e.payload.threads) {
    const li = el('li', { className: t.unread > 0 ? 'unread' : '' },
      el('span', { className: 'grow' }, t.who, el('span', { className: 'sub', textContent: `${t.snippet} · ${when(t.date_ms)}` })));
    li.onclick = async () => {
      openThread = t;
      $('convTitle').textContent = t.who;
      $('conv').replaceChildren();
      show($('threadsBox'), false);
      show($('convBox'), true);
      await call('sms_messages', { peer: textsPeer.id, thread: t.id });
    };
    ul.append(li);
  }
});
listen('sms-messages', (e) => {
  if (!openThread || e.payload.thread !== openThread.id) return;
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
  $('setUpdates').checked = s.auto_update_check;
  $('dlDir').textContent = await invoke('download_dir');
  const save = async () => {
    s.clipboard_sync = $('setClip').checked;
    s.open_links = $('setLinks').checked;
    s.phone_notifications = $('setNotif').checked;
    s.auto_update_check = $('setUpdates').checked;
    await call('set_settings', { settings: s });
  };
  for (const id of ['setClip', 'setLinks', 'setNotif', 'setUpdates']) $(id).onchange = save;
}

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
function ask(title, text, yes, no) {
  return new Promise((resolve) => {
    $('promptTitle').textContent = title;
    $('promptText').textContent = text;
    $('promptYes').textContent = yes;
    $('promptNo').textContent = no;
    $('promptYes').onclick = () => { $('prompt').close(); resolve(true); };
    $('promptNo').onclick = () => { $('prompt').close(); resolve(false); };
    $('prompt').oncancel = () => resolve(false);
    $('prompt').showModal();
  });
}

listen('prompt', async (e) => {
  const p = e.payload;
  const yes = await ask(p.title, p.text, p.yes, p.no);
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
  refreshPeers();
}

setUpUpdates();
start();
setInterval(refreshPeers, 3000);
