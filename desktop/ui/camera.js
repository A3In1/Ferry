// P11: a phone's camera in this window, and optionally as a camera other apps can pick (Linux).
// Video arrives as media records (core/src/media.rs) over a Tauri channel and is decoded with
// WebCodecs. When the phone stops (locked iPhone, Camera turned off) the last frame stays.
const { invoke, Channel } = window.__TAURI__.core;
const peer = new URLSearchParams(location.search).get('peer');
const $ = (id) => document.getElementById(id);
const canvas = $('screen');
const ctx2d = canvas.getContext('2d');
const say = (t) => { $('say').textContent = t; $('say').hidden = !t; };
if (!navigator.userAgent.includes('Linux')) $('vcamRow').hidden = true;

let decoder = null;
let configured = false;
let config = null;
let rotation = 0;
let pending = new Uint8Array(0);
let running = false;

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

/** Draws `frame` turned upright by the header's rotation (degrees clockwise). */
function draw(frame) {
  const w = frame.displayWidth, h = frame.displayHeight;
  const sideways = rotation === 90 || rotation === 270;
  const cw = sideways ? h : w, ch = sideways ? w : h;
  if (canvas.width !== cw || canvas.height !== ch) { canvas.width = cw; canvas.height = ch; }
  ctx2d.save();
  ctx2d.translate(cw / 2, ch / 2);
  ctx2d.rotate((rotation * Math.PI) / 180);
  ctx2d.drawImage(frame, -w / 2, -h / 2);
  ctx2d.restore();
}

function newDecoder() {
  decoder = new VideoDecoder({
    output: (frame) => { draw(frame); frame.close(); },
    error: (e) => {
      console.warn('decoder', e);
      configured = false;
      newDecoder();
      invoke('camera_keyframe', { peer }).catch(() => {});
    },
  });
}

function onRecord(kind, view, off) {
  if (kind === 0) {
    rotation = view.getUint16(off + 7); // kind, codec, width, height, fps, rotation
    return;
  }
  const len = view.getUint32(off);
  const pts = Number(view.getBigUint64(off + 4));
  const flags = view.getUint8(off + 12);
  const data = new Uint8Array(view.buffer, view.byteOffset + off + 13, len);
  if (flags & 2) { config = data.slice(); configured = false; return; }
  if (!configured) {
    if (!(flags & 1) || !config) return;
    decoder.configure({ codec: avcCodec(config), optimizeForLatency: true });
    configured = true;
  }
  let chunk = data;
  if (flags & 1) {
    chunk = new Uint8Array(config.length + data.length);
    chunk.set(config);
    chunk.set(data, config.length);
  }
  decoder.decode(new EncodedVideoChunk({ type: flags & 1 ? 'key' : 'delta', timestamp: pts, data: chunk }));
}

/** Splits the byte stream into records: kind 0 = header (9 bytes), kind 1 = frame. */
function push(bytes) {
  const all = new Uint8Array(pending.length + bytes.length);
  all.set(pending);
  all.set(bytes, pending.length);
  const view = new DataView(all.buffer);
  let at = 0;
  if (!push.magic) {
    if (all.length < 4) { pending = all; return; }
    at = 4; // FMF1
    push.magic = true;
  }
  while (at < all.length) {
    const kind = all[at];
    if (kind === 0) {
      if (all.length - at < 9) break;
      onRecord(0, view, at);
      at += 9;
    } else {
      if (all.length - at < 14) break;
      const len = view.getUint32(at + 1);
      if (all.length - at < 14 + len) break;
      onRecord(1, view, at + 1);
      at += 14 + len;
    }
  }
  pending = all.slice(at);
}

async function start() {
  newDecoder();
  configured = false; config = null; pending = new Uint8Array(0); push.magic = true;
  const video = new Channel();
  video.onmessage = (m) => push(new Uint8Array(m));
  const ended = new Channel();
  ended.onmessage = (why) => { running = false; $('go').textContent = 'Start'; say(`${why}. The last picture stays until you start again.`); };
  say('Starting the phone\'s camera…');
  try {
    const note = await invoke('camera_start', {
      peer, lens: Number($('lens').value), height: Number($('quality').value),
      virtualCamera: !$('vcamRow').hidden && $('vcam').checked, video, ended,
    });
    running = true;
    $('go').textContent = 'Stop';
    say(note || '');
  } catch (e) {
    say(String(e));
  }
}

async function stop() {
  running = false;
  $('go').textContent = 'Start';
  await invoke('camera_stop', { peer }).catch(() => {});
  say('Stopped.');
}

$('go').onclick = () => (running ? stop() : start());
window.addEventListener('beforeunload', () => { invoke('camera_stop', { peer }); });
