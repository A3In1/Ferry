// Phone sound on this computer: audio records (core/src/audio.rs) over a Tauri channel, played
// with Web Audio. Plain 16-bit PCM, so no decoder is needed. Shared by the main window and the
// remote-phone viewer.
const FerrySound = (() => {
  const { invoke, Channel } = window.__TAURI__.core;
  const playing = new Map(); // phone id → { ctx, next, rate, channels }
  const LEAD = 0.06; // seconds of sound kept ahead of the clock
  const MAX_AHEAD = 0.35; // more than this queued = behind: skip ahead

  function parse(bytes, p) {
    const v = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    if (bytes[0] === 0) {
      p.rate = v.getUint32(1);
      p.channels = bytes[5];
      return;
    }
    if (bytes[0] !== 1 || !p.rate) return;
    const len = v.getUint32(1);
    const frames = Math.floor(len / 2 / p.channels);
    if (!frames) return;
    const buf = p.ctx.createBuffer(p.channels, frames, p.rate);
    for (let c = 0; c < p.channels; c++) {
      const out = buf.getChannelData(c);
      for (let i = 0; i < frames; i++) out[i] = v.getInt16(13 + (i * p.channels + c) * 2, true) / 32768;
    }
    const now = p.ctx.currentTime;
    if (p.next < now + 0.01 || p.next > now + MAX_AHEAD) p.next = now + LEAD;
    const src = p.ctx.createBufferSource();
    src.buffer = buf;
    src.connect(p.ctx.destination);
    src.start(p.next);
    p.next += frames / p.rate;
  }

  /** Starts playing `peer`'s sound; `onEnd(reason)` when the phone stops it. Throws the reason it couldn't start. */
  async function start(peer, onEnd) {
    await stop(peer);
    const p = { ctx: new AudioContext({ latencyHint: 'interactive' }), next: 0, rate: 0, channels: 2 };
    playing.set(peer, p);
    const audio = new Channel();
    audio.onmessage = (m) => parse(new Uint8Array(m), p);
    const ended = new Channel();
    ended.onmessage = (why) => { close(peer); onEnd?.(why); };
    try {
      await invoke('sound_start', { peer, audio, ended });
    } catch (e) {
      close(peer);
      throw e;
    }
  }

  function close(peer) {
    playing.get(peer)?.ctx.close();
    playing.delete(peer);
  }

  async function stop(peer) {
    if (!playing.has(peer)) return;
    close(peer);
    await invoke('sound_stop', { peer }).catch(() => {});
  }

  return { start, stop, isPlaying: (peer) => playing.has(peer) };
})();
