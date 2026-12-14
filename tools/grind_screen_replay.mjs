// Node 24+. Input: RGBA frames from grind_screen_parity.py, in capture order.
import { createHash } from 'node:crypto';
import { readFileSync, readSync } from 'node:fs';
import { frameSampler } from '../web/grind/reader-worker.js';
import { FRAME_MS, startRun, addReading, addEvents, addQuickslot, addMapTitle, summary } from '../frontend/src/lib/grind-screen.ts';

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
const sample = process.argv.includes('--simulate-live') ? frameSampler(FRAME_MS) : null;
let inputFrames = 0, longGaps = 0, previous;
const profile = process.argv.includes('--profile');
const digest = profile ? createHash('sha256') : null;
const readings = profile ? createHash('sha256') : null;
const times = [];
let peakBytes = 0;
function metrics() {
  const first = times[0];
  const sorted = times.slice(1).sort((a, b) => a - b);
  const percentile = q => sorted[Math.ceil(sorted.length * q) - 1] ?? null;
  return { frames: times.length, first, median: percentile(.5), p95: percentile(.95), p99: percentile(.99),
    total: times.reduce((a,b) => a + b, 0), over100ms: times.filter(t => t > 100).length,
    peakBytes, sha256: digest.digest('hex'), readingsSha256: readings.digest('hex') };
}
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
  if (sample) {
    inputFrames++;
    const ms = now * 1000;
    if (!sample(ms)) continue;
    if (previous != null && ms - previous > 1.5 * FRAME_MS) longGaps++;
    previous = ms;
  }
  const before = profile ? performance.now() : 0;
  const len = wasm.push(width, height, now * 1000);
  const raw = Buffer.from(wasm.memory.buffer, wasm.result(), len);
  if (profile) {
    times.push(performance.now() - before);
    peakBytes = Math.max(peakBytes, wasm.memory.buffer.byteLength);
    digest.update(raw).update('\n');
  }
  const step = JSON.parse(raw.toString());
  if (profile) {
    // Changing the origin of an integral image can change the confidence
    // of a match by roundoff. Retain positions, scale, time and every reading.
    const label = step.status?.label;
    const status = label ? { ...step.status, label: { ...label, score: undefined } } : step.status;
    readings.update(JSON.stringify([now, { ...step, status }])).update('\n');
  }
  if (trace && (step.events.length || step.blocked)) trace.push([now, step.events, !!step.blocked]);
  count++;
  if (step.status) readable++;
  addReading(run, step.status, now);
  addEvents(run, step.events, now);
  addQuickslot(run, step.quickslot, now);
  addMapTitle(run, step.map_title);
}
const r = summary(run, now);
const cadence = sample ? { inputFrames, sampled: count, longGaps, everyMs: FRAME_MS } : undefined;
if (sample) console.error('Cadence', cadence);
console.log(JSON.stringify({ cadence, profile: profile ? metrics() : undefined, trace: trace ?? undefined, count, readable, level: r.level, maps: r.map_titles, exp: r.exp, mesos: r.mesos,
  loot: r.loot, used: r.consumables, vitals: r.vitals }));
