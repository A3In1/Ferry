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
    ul.append(el('li', {}, el('span', { className: 'grow' }, p.name, el('span', { className: 'sub', textContent: state })), send, cont, forget));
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
  $('dlDir').textContent = await invoke('download_dir');
  const save = async () => {
    s.clipboard_sync = $('setClip').checked;
    s.open_links = $('setLinks').checked;
    s.phone_notifications = $('setNotif').checked;
    await call('set_settings', { settings: s });
  };
  for (const id of ['setClip', 'setLinks', 'setNotif']) $(id).onchange = save;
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
  drawTransfers(await invoke('transfers'));
  refreshPeers();
}

start();
setInterval(refreshPeers, 3000);
