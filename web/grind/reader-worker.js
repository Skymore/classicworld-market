// The grind tracker's screen reader (Web Worker): loads reader.wasm (server/crates/grind-reader-wasm)
// and reads the status bar of each frame. The frames never leave this worker.
// In:  {type: "frame", buffer, width, height, ts}  (the buffer is transferred and handed back)
//      {type: "reset"}
// Out: {type: "ready"} | {type: "step", step, ms, buffer} | {type: "error", message, buffer?}
const READER_VERSION = '20261207-status-3';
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

onmessage = (ev) => {
  const m = ev.data || {};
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
    postMessage({ type: 'step', step, ms: performance.now() - t0, buffer: m.buffer }, [m.buffer]);
  } catch (e) {
    postMessage({ type: 'error', message: String((e && e.message) || e), buffer: m.buffer }, [m.buffer]);
  }
};

export { ready };
