import assert from 'node:assert/strict';
import test from 'node:test';
import { frameSampler } from '../grind/reader-worker.js';

test('a slightly early game frame stays in its own sampling period', () => {
  const samples = Array.from({length: 1000}, (_, i) => i * 100 + 4 * Math.sin(i));
  assert.deepEqual(samples.filter(frameSampler(100)), samples);
});

test('stable cadence across display frame rates without back-to-back samples', () => {
  for (const fps of [5, 9, 10, 11, 12, 15, 24, 25, 30, 60, 120]) {
    const input = Array.from({length: 60 * fps}, (_, i) => Math.round(i * 1e6 / fps) / 1000);
    const kept = input.filter(frameSampler(100));
    assert.ok(Math.abs(kept.length - Math.min(10, fps) * 60) <= 1, String(fps));
    for (let i = 1; i < kept.length; i++) {
      assert.ok(kept[i] - kept[i-1] >= 50, String(fps));
    }
  }
});

test('source switch and long stalls rebase immediately without a burst', () => {
  const frames = [5000, 5000, 5099, 5120, 20000, 20001, 20100, 0, 20, 98, 101];
  assert.deepEqual(frames.filter(frameSampler(100)), [5000, 5099, 20000, 20100, 0, 98]);
});
