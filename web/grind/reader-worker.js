// The grind tracker's screen reader (Web Worker): loads reader.wasm (server/crates/grind-reader-wasm)
// and reads the status bar of each frame. The frames never leave this worker.
// In:  {type: "frame", buffer, width, height, ts}  (the buffer is transferred and handed back)
//      {type: "track", readable, every}  (a MediaStreamTrackProcessor's frames, read here every
//        `every` ms: no page timer, so a page in the background is not slowed down)
//      {type: "reset"}
//      {type: "snapshot"}  (the last frame read, as PNG: only when the player presses 上传画面)
// Out: {type: "ready"} | {type: "step", step, ms, size, buffer} | {type: "error", message, buffer?}
//      | {type: "snapshot", blob}
// Share this sampler with the Node replay. Keeping it here avoids a
// second module request on startup, including in the local recorder.
// Deadlines follow the capture clock, independent of how long OCR takes.
// Accept the closest half-period early so a little jitter at 10 fps does
// not turn a 100 ms interval into a dropped frame and a 200 ms gap.
export function frameSampler(every) {
  let next, last;
  return (ts) => {
    if (last === undefined || ts < last || ts >= next + every) {
      // First frame, clock reset (new share source), or a long pause.
      // Rebase instead of trying to catch up with a burst of frames.
      next = ts;
    } else if (ts < next - every / 2 || ts - last < every / 2) {
      return false;
    }
    last = ts;
    next += every;
    return true;
  };
}

const READER_VERSION = '20261214-light-reader';
let wasm = null;

async function initialize() {
  const r = await fetch(new URL('./reader.wasm?v=' + READER_VERSION, import.meta.url));
  if (!r.ok) throw new Error('HTTP ' + r.status);
  const { instance } = WebAssembly.instantiateStreaming && r.headers.get('content-type') === 'application/wasm'
    ? await WebAssembly.instantiateStreaming(r, {})
    : await WebAssembly.instantiate(await r.arrayBuffer(), {});
  wasm = instance.exports;
  postMessage({ type: 'ready' });
}

const decoder = new TextDecoder();
function push({ width, height, ts }) {
  const len = wasm.push(width, height, ts);
  const out = new Uint8Array(wasm.memory.buffer, wasm.result(), len);
  return JSON.parse(decoder.decode(out));
}

function read(m) {
  const bytes = new Uint8Array(m.buffer);
  if (recording) record(m, bytes);
  const ptr = wasm.frame_buffer(bytes.length);
  new Uint8Array(wasm.memory.buffer, ptr, bytes.length).set(bytes);
  lastFrame = { width: m.width, height: m.height, ptr };
  return push(m);
}

// Only the exact RGBA samples passed to WASM, including unreadable frames.
// Keep a bounded queue. A slow disk stops recording, never the reader.
let recording = null;
function finish(rec, failed = false) {
  if (recording === rec) recording = null;
  rec.failed ||= failed;
  rec.closing = true;
  if (!rec.pending) postMessage({ type: 'recorded', count: rec.saved, failed: rec.failed });
}
async function record({ width, height, ts }, bytes, extra = false) {
  const rec = recording;
  if (rec.pending >= 6 || rec.bytes + width * height * 4 > 128 * 1024 * 1024) return finish(rec, true);
  rec.pending++;
  const size = width * height * 4;
  rec.bytes += size;
  try {
    const index = String(rec.next++).padStart(8, '0');
    const name = index + '_' + Math.round((performance.timeOrigin + ts) * 1000) + (extra ? '_extra.png' : '.png');
    // Snapshot before the next draw or transfer back to the page.
    let source = canvas;
    if (!source) {
      source = new OffscreenCanvas(width, height);
      source.getContext('2d').putImageData(new ImageData(new Uint8ClampedArray(bytes.buffer), width, height), 0, 0);
    }
    const blob = await source.convertToBlob({ type: 'image/png' });
    const file = await rec.dir.getFileHandle(name, { create: true });
    const out = await file.createWritable();
    try {
      await out.write(blob);
      await out.close();
    } catch (error) {
      await out.abort().catch(() => {});
      throw error;
    }
    rec.saved++;
  } catch {
    finish(rec, true);
  } finally {
    rec.pending--;
    rec.bytes -= size;
    if (rec.closing && !rec.pending) finish(rec);
  }
}

let canvas = null;
// Let the browser convert limited-range BT.709 video directly into the
// WASM RGBA buffer. Keep canvas for transforms, recording, unsupported
// color spaces and browsers without copyTo format conversion.
const rgba = { format: 'RGBA', colorSpace: 'srgb' };
function canCopy(frame) {
  if (recording || typeof frame.copyTo !== 'function' || frame.flip || frame.rotation ||
      frame.visibleRect?.width !== frame.displayWidth || frame.visibleRect.height !== frame.displayHeight) return false;
  const space = frame.colorSpace;
  if (space?.primaries !== 'bt709') return false;
  if (frame.format === 'NV12' || frame.format === 'I420') {
    return space.matrix === 'bt709' && space.transfer === 'bt709' && space.fullRange === false;
  }
  return (frame.format === 'RGBA' || frame.format === 'BGRA' || frame.format === 'RGBX' || frame.format === 'BGRX') &&
    space.matrix === 'rgb' && space.fullRange && space.transfer === 'iec61966-2-1';
}

let lastFrame = null;
let copying = null;
async function direct(frame, m) {
  const size = m.width * m.height * 4;
  const ptr = wasm.frame_buffer(size);
  lastFrame = null;
  if (ptr % 4) return false;
  const dest = new Uint8Array(wasm.memory.buffer, ptr, size);
  try {
    if (frame.format === 'NV12' || frame.format === 'I420') {
      // Older implementations may silently ignore the format option.
      if (frame.allocationSize(rgba) !== size) return false;
      const planes = await frame.copyTo(dest, rgba);
      if (planes.length !== 1 || planes[0].offset !== 0 || planes[0].stride !== 4 * m.width) return false;
    } else {
      await frame.copyTo(dest);
    }
  } catch {
    return false;
  }
  if (frame.format[0] === 'B') {
    const pixels = new Uint32Array(dest.buffer, ptr, size / 4);
    // Exchange red and blue, leaving green and alpha in place.
    for (let i = 0; i < pixels.length; ++i) {
      const p = pixels[i];
      pixels[i] = (p & 0xff00ff00) | ((p & 255) << 16) | ((p >>> 16) & 255);
    }
  }
  lastFrame = { ...m, ptr, opaque: frame.format.endsWith('X') };
  return true;
}

async function snapshot() {
  if (copying) await copying;
  // Only the latest sample lives in WASM. The recording canvas can already
  // contain an extra, unsampled frame by the time the player requests a PNG.
  if (!lastFrame) return null;
  const { width, height, ptr, opaque } = lastFrame;
  const bytes = new Uint8ClampedArray(wasm.memory.buffer, ptr, width * height * 4);
  if (opaque) for (let i = 3; i < bytes.length; i += 4) bytes[i] = 255;
  const source = new OffscreenCanvas(width, height);
  source.getContext('2d').putImageData(new ImageData(bytes, width, height), 0, 0);
  return source.convertToBlob({ type: 'image/png' });
}

/** Reads the track's frames as they come; one every `every` ms goes to the reader. */
async function pump(readable, every) {
  await ready;
  if (!wasm) return readable.cancel();
  const sample = frameSampler(every);
  const reader = readable.getReader();
  for (;;) {
    const { value: frame, done } = await reader.read();
    if (done) break;
    const ts = frame.timestamp / 1000;
    const extra = !sample(ts);
    if (extra && !recording) { frame.close(); continue; }
    const width = frame.displayWidth, height = frame.displayHeight;
    const t0 = performance.now();
    const m = { width, height, ts: t0 };
    try {
      let step;
      if (canCopy(frame)) copying = direct(frame, m);
      if (copying && await copying) {
        step = push(m);
      } else {
        if (!canvas || canvas.width !== width || canvas.height !== height) canvas = new OffscreenCanvas(width, height);
        const g = canvas.getContext('2d', { willReadFrequently: true });
        g.drawImage(frame, 0, 0);
        if (extra) {
          record(m, null, true);
          continue;
        }
        step = read({ ...m, buffer: g.getImageData(0, 0, width, height).data.buffer });
      }
      postMessage({ type: 'step', step, ms: performance.now() - t0, size: [width, height] });
    } catch (e) {
      postMessage({ type: 'error', message: String((e && e.message) || e) });
    } finally {
      copying = null;
      frame.close();
    }
  }
}

function message(ev) {
  const m = ev.data || {};
  if (m.type === 'record') {
    recording = { dir: m.dir, pending: 0, next: 0, saved: 0, bytes: 0, failed: false };
    return;
  }
  if (m.type === 'finish') {
    if (recording) finish(recording);
    return;
  }
  if (m.type === 'track') {
    pump(m.readable, m.every || 500).catch((e) => postMessage({ type: 'error', message: 'track: ' + String((e && e.message) || e) }));
    return;
  }
  if (m.type === 'snapshot') {
    snapshot().then((blob) => postMessage({ type: 'snapshot', blob }), () => postMessage({ type: 'snapshot', blob: null }));
    return;
  }
  if (m.type === 'reset') {
    if (wasm) wasm.reset();
    return;
  }
  if (m.type !== 'frame') return;
  if (!wasm) {
    postMessage({ type: 'step', step: null, ms: 0, buffer: m.buffer }, [m.buffer]);
    return;
  }
  const t0 = performance.now();
  try {
    const step = read(m);
    postMessage({ type: 'step', step, ms: performance.now() - t0, size: [m.width, m.height], buffer: m.buffer }, [m.buffer]);
  } catch (e) {
    postMessage({ type: 'error', message: String((e && e.message) || e), buffer: m.buffer }, [m.buffer]);
  }
}

export const ready = typeof WorkerGlobalScope === 'undefined' ? null : initialize().catch((e) =>
  postMessage({ type: 'error', message: 'reader: ' + String(e?.message || e) }));
if (ready) self.onmessage = message;
