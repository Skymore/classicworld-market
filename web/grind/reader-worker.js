// The grind tracker's screen reader (Web Worker): loads reader.wasm (server/crates/grind-reader-wasm)
// and reads the status bar of each frame. The frames never leave this worker.
// In:  {type: "frame", buffer, width, height, ts}  (the buffer is transferred and handed back)
//      {type: "track", readable, every}  (a MediaStreamTrackProcessor's frames, read here every
//        `every` ms: no page timer, so a page in the background is not slowed down)
//      {type: "reset"}
//      {type: "snapshot"}  (the last frame read, as PNG: only when the player presses 上传画面)
// Out: {type: "ready"} | {type: "step", step, ms, size, buffer} | {type: "error", message, buffer?}
//      | {type: "snapshot", blob}
const READER_VERSION = '20261210-buffs-1';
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
  const ptr = wasm.frame_buffer(bytes.length);
  new Uint8Array(wasm.memory.buffer, ptr, bytes.length).set(bytes);
  const len = wasm.push(m.width, m.height, m.ts);
  const out = new Uint8Array(wasm.memory.buffer, wasm.result(), len);
  return JSON.parse(new TextDecoder().decode(out));
}

let canvas = null;
/** Reads the track's frames as they come; one every `every` ms goes to the reader. */
async function pump(readable, every) {
  await ready;
  const reader = readable.getReader();
  let next = 0;
  for (;;) {
    const { value: frame, done } = await reader.read();
    if (done) break;
    const ts = frame.timestamp / 1000;
    if (ts < next || !wasm) { frame.close(); continue; }
    next = ts + every;
    const width = frame.displayWidth, height = frame.displayHeight;
    if (!canvas || canvas.width !== width || canvas.height !== height) canvas = new OffscreenCanvas(width, height);
    const g = canvas.getContext('2d', { willReadFrequently: true });
    g.drawImage(frame, 0, 0);
    frame.close();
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
