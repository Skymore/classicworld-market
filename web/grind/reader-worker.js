// The grind tracker's screen reader (Web Worker): loads reader.wasm (server/crates/grind-reader-wasm)
// and reads the status bar of each frame. The frames never leave this worker.
// In:  {type: "frame", buffer, width, height, ts}  (the buffer is transferred and handed back)
//      {type: "track", readable, every}  (a MediaStreamTrackProcessor's frames, read here every
//        `every` ms: no page timer, so a page in the background is not slowed down)
//      {type: "reset"}
//      {type: "snapshot"}  (the last frame read, as PNG: only when the player presses 上传画面)
// Out: {type: "ready"} | {type: "step", step, ms, size, buffer} | {type: "error", message, buffer?}
//      | {type: "snapshot", blob}
const READER_VERSION = '20261214-frame-clock';
let wasm = null;

const ready = fetch(new URL('./reader.wasm?v=' + READER_VERSION, import.meta.url))
  .then((r) => {
    if (!r.ok) throw new Error('HTTP ' + r.status);
    return r.arrayBuffer();
  })
  .then((bytes) => WebAssembly.instantiate(bytes, {}))
  .then(({ instance }) => {
    wasm = instance.exports;
    postMessage({ type: 'ready' });
  })
  .catch((e) => postMessage({ type: 'error', message: 'reader: ' + String((e && e.message) || e) }));

function read(m) {
  const bytes = new Uint8Array(m.buffer);
  if (recording) record(m, bytes);
  const ptr = wasm.frame_buffer(bytes.length);
  new Uint8Array(wasm.memory.buffer, ptr, bytes.length).set(bytes);
  const len = wasm.push(m.width, m.height, m.ts);
  const out = new Uint8Array(wasm.memory.buffer, wasm.result(), len);
  return JSON.parse(new TextDecoder().decode(out));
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
/** Reads the track's frames as they come; one every `every` ms goes to the reader. */
async function pump(readable, every) {
  const [{ frameSampler }] = await Promise.all([import('./frame-clock.js?v=20261214'), ready]);
  const sample = frameSampler(every);
  const reader = readable.getReader();
  for (;;) {
    const { value: frame, done } = await reader.read();
    if (done) break;
    const ts = frame.timestamp / 1000;
    const extra = !sample(ts);
    if ((extra && !recording) || !wasm) { frame.close(); continue; }
    const width = frame.displayWidth, height = frame.displayHeight;
    if (!canvas || canvas.width !== width || canvas.height !== height) canvas = new OffscreenCanvas(width, height);
    const g = canvas.getContext('2d', { willReadFrequently: true });
    g.drawImage(frame, 0, 0);
    frame.close();
    if (extra) {
      record({ width, height, ts: performance.now() }, null, true);
      continue;
    }
    const t0 = performance.now();
    try {
      const step = read({ buffer: g.getImageData(0, 0, width, height).data.buffer, width, height, ts: performance.now() });
      postMessage({ type: 'step', step, ms: performance.now() - t0, size: [width, height] });
    } catch (e) {
      postMessage({ type: 'error', message: String((e && e.message) || e) });
    }
  }
}

onmessage = (ev) => {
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
    const shot = canvas ? canvas.convertToBlob({ type: 'image/png' }) : Promise.resolve(null);
    shot.then((blob) => postMessage({ type: 'snapshot', blob }), () => postMessage({ type: 'snapshot', blob: null }));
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
};

export { ready };
