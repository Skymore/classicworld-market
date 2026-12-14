// Node 24+. Input: RGBA frames from grind_screen_parity.py, in capture order.
import { readFileSync, readSync } from 'node:fs';
import { startRun, addReading, addEvents, addQuickslot, addMapTitle, summary } from '../frontend/src/lib/grind-screen.ts';

const wasm = new WebAssembly.Instance(new WebAssembly.Module(readFileSync(new URL('../web/grind/reader.wasm', import.meta.url)))).exports;
function fill(buf) {
  let offset = 0;
  while (offset < buf.length) {
    const n = readSync(0, buf, offset, buf.length - offset);
    if (!n) throw Error('Incomplete frame');
    offset += n;
  }
}
const header = Buffer.alloc(16);
const trace = process.argv.includes("--trace") ? [] : null;
let run, now, count = 0, readable = 0;
while (true) {
  fill(header);
  const width = header.readUInt32LE(), height = header.readUInt32LE(4);
  if (!width) break;
  now = header.readDoubleLE(8);
  run ??= startRun(now);
  const size = width * height * 4;
  const ptr = wasm.frame_buffer(size);
  fill(Buffer.from(wasm.memory.buffer, ptr, size));
  const len = wasm.push(width, height, now * 1000);
  const step = JSON.parse(Buffer.from(wasm.memory.buffer, wasm.result(), len).toString());
  if (trace && (step.events.length || step.blocked)) trace.push([now, step.events, !!step.blocked]);
  count++;
  if (step.status) readable++;
  addReading(run, step.status, now);
  addEvents(run, step.events, now);
  addQuickslot(run, step.quickslot, now);
  addMapTitle(run, step.map_title);
}
const r = summary(run, now);
console.log(JSON.stringify({ trace: trace ?? undefined, count, readable, level: r.level, maps: r.map_titles, exp: r.exp, mesos: r.mesos,
  loot: r.loot, used: r.consumables, vitals: r.vitals }));
