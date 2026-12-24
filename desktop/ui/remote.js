// P10: the remote-phone viewer. Video arrives as media records (core/src/media.rs) over a
// Tauri channel and is decoded with WebCodecs; mouse, wheel and keys go back as input.
const { invoke, Channel } = window.__TAURI__.core;
const peer = new URLSearchParams(location.search).get('peer');
const $ = (id) => document.getElementById(id);
const canvas = $('screen');
const ctx2d = canvas.getContext('2d');
const say = (t) => { $('say').textContent = t; $('say').hidden = !t; };

let decoder = null;
let configured = false;
let pending = new Uint8Array(0);
let size = { w: 0, h: 0 };

/** 'avc1.PPCCLL' from the SPS NAL unit in Annex-B data. */
function avcCodec(data) {
  for (let i = 0; i + 7 < data.length; i++) {
    const start = data[i] === 0 && data[i + 1] === 0 && (data[i + 2] === 1 || (data[i + 2] === 0 && data[i + 3] === 1));
    if (!start) continue;
    const n = data[i + 2] === 1 ? i + 3 : i + 4;
    if ((data[n] & 0x1f) === 7) {
      const hex = (b) => b.toString(16).padStart(2, '0');
      return `avc1.${hex(data[n + 1])}${hex(data[n + 2])}${hex(data[n + 3])}`;
    }
  }
  return 'avc1.42E01F';
}

function newDecoder() {
  decoder = new VideoDecoder({
    output: (frame) => {
      if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
        canvas.width = frame.displayWidth;
        canvas.height = frame.displayHeight;
      }
      ctx2d.drawImage(frame, 0, 0);
      frame.close();
    },
    error: (e) => {
      // start over at the next keyframe
      console.warn('decoder', e);
      configured = false;
      newDecoder();
      input({ kind: 'keyframe' });
    },
  });
}

let config = null; // the latest SPS/PPS, sent with every keyframe after a restart
function onRecord(kind, view, off) {
  if (kind === 0) {
    size = { w: view.getUint16(off + 2), h: view.getUint16(off + 4) }; // after kind and codec
    return;
  }
  const len = view.getUint32(off);
  const pts = Number(view.getBigUint64(off + 4));
  const flags = view.getUint8(off + 12);
  const data = new Uint8Array(view.buffer, view.byteOffset + off + 13, len);
  if (flags & 2) {
    // new SPS/PPS: configure again at the next keyframe
    config = data.slice();
    configured = false;
    return;
  }
  if (!configured) {
    if (!(flags & 1) || !config) return; // wait for a keyframe
    decoder.configure({ codec: avcCodec(config), optimizeForLatency: true });
    configured = true;
  }
  let chunkData = data;
  if (flags & 1) {
    // Annex-B keyframes carry the parameter sets in front, as WebCodecs expects
    chunkData = new Uint8Array(config.length + data.length);
    chunkData.set(config);
    chunkData.set(data, config.length);
  }
  decoder.decode(new EncodedVideoChunk({ type: flags & 1 ? 'key' : 'delta', timestamp: pts, data: chunkData }));
}

/** Splits the byte stream into records: kind 0 = header (9 bytes), kind 1 = frame. */
function onBytes(buf) {
  const add = new Uint8Array(buf);
  const all = new Uint8Array(pending.length + add.length);
  all.set(pending);
  all.set(add, pending.length);
  const view = new DataView(all.buffer);
  let i = 0;
  while (i < all.length) {
    const kind = all[i];
    if (kind === 0) {
      if (all.length - i < 9) break;
      onRecord(0, view, i);
      i += 9;
    } else {
      if (all.length - i < 14) break;
      const len = view.getUint32(i + 1);
      if (all.length - i < 14 + len) break;
      onRecord(1, view, i + 1);
      i += 14 + len;
    }
  }
  pending = all.slice(i);
}

function input(i) {
  return invoke('remote_input', { peer, input: i }).catch((e) => say(String(e)));
}

function at(e) {
  const r = canvas.getBoundingClientRect();
  return { x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height };
}
let down = false;
canvas.onpointerdown = (e) => { canvas.focus(); canvas.setPointerCapture(e.pointerId); down = true; input({ kind: 'touch', action: 0, ...at(e) }); };
canvas.onpointermove = (e) => { if (down) input({ kind: 'touch', action: 2, ...at(e) }); };
canvas.onpointerup = (e) => { down = false; input({ kind: 'touch', action: 1, ...at(e) }); };
canvas.onwheel = (e) => {
  e.preventDefault();
  const lines = (d) => (e.deltaMode === 1 ? d : d / 40);
  input({ kind: 'scroll', ...at(e), dx: -lines(e.deltaX), dy: -lines(e.deltaY) });
};
const mods = (e) => (e.ctrlKey ? 1 : 0) | (e.shiftKey ? 2 : 0) | (e.altKey ? 4 : 0) | (e.metaKey ? 8 : 0);
canvas.onkeydown = (e) => { e.preventDefault(); if (!e.repeat) input({ kind: 'key', code: e.code, down: true, mods: mods(e) }); };
canvas.onkeyup = (e) => { e.preventDefault(); input({ kind: 'key', code: e.code, down: false, mods: mods(e) }); };
canvas.addEventListener('paste', (e) => {
  const t = e.clipboardData?.getData('text');
  if (t) input({ kind: 'text', text: t });
});

$('back').onclick = () => input({ kind: 'button', button: 0 });
$('home').onclick = () => input({ kind: 'button', button: 1 });
$('recents').onclick = () => input({ kind: 'button', button: 2 });
$('power').onclick = () => input({ kind: 'button', button: 3 });
$('screenOff').onchange = () => input({ kind: 'screen', on: !$('screenOff').checked });
$('sound').onchange = async () => {
  const box = $('sound');
  if (!box.checked) return FerrySound.stop(peer);
  say('Allow it on the phone: Android asks before sharing its sound.');
  try {
    await FerrySound.start(peer, (why) => { box.checked = false; say(why); });
    say('');
  } catch (e) {
    box.checked = false;
    say(String(e));
  }
};
$('end').onclick = async () => {
  $('sound').checked = false;
  await FerrySound.stop(peer);
  await invoke('remote_stop', { peer });
  say('Session ended. Wireless debugging is off on the phone.');
};

async function start() {
  if (typeof VideoDecoder === 'undefined') {
    say("This computer's web view can't decode video (WebCodecs is missing). Update it and try again.");
    return;
  }
  newDecoder();
  const ch = new Channel();
  ch.onmessage = onBytes;
  try {
    await invoke('remote_start', { peer, screenOff: false, video: ch });
    say('');
    canvas.focus();
  } catch (e) {
    say(String(e));
  }
}
start();
