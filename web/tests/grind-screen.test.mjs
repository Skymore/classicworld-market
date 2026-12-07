// 网页读屏 (frontend/src/lib/grind-screen.ts): status bar readings to a run summary.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import { startRun, addReading, endRun, summary, GAP_SECONDS } from '../../frontend/src/lib/grind-screen.ts';
import { EXP_TO_NEXT, expToNext } from '../../frontend/src/lib/exp-table.ts';

const feed = (run, t, level, exp_percent, times = 2) => {
  for (let i = 0; i < times; i++) addReading(run, level == null && exp_percent == null ? null : { level, exp_percent }, t + i * 0.5);
  return run;
};

test('the EXP table is grind_data.EXP_TO_NEXT', async () => {
  const py = await readFile(new URL('../../grind_data.py', import.meta.url), 'utf8');
  const body = py.match(/EXP_TO_NEXT = \(([\s\S]*?)\)/)[1];
  assert.deepEqual(EXP_TO_NEXT, body.split(',').map((s) => s.trim()).filter(Boolean).map(Number));
  assert.equal(expToNext(75), 2693603);
  assert.equal(expToNext(0), null);
});

test('a value counts once it is read twice; a one-frame misread never does', () => {
  const run = startRun(1000, 'a'.repeat(32));
  addReading(run, { level: 75, exp_percent: 59.89 }, 1000);
  assert.equal(run.level, null, 'one reading is not enough to start');
  addReading(run, { level: 75, exp_percent: 59.89 }, 1000.5);
  assert.equal(run.level, 75);
  addReading(run, { level: 75, exp_percent: 98.89 }, 1001);   // a blurred 5 read as 9, once
  addReading(run, { level: 75, exp_percent: 59.91 }, 1001.5);
  addReading(run, { level: 75, exp_percent: 59.91 }, 1002);
  assert.equal(run.exp_percent, 59.91);
  assert.equal(Math.round(run.exp), Math.round(0.0002 * 2693603));
});

test('levelling up adds the rest of the old level and the start of the new one', () => {
  const run = feed(startRun(0, 'b'.repeat(32)), 0, 74, 99.5);
  feed(run, 10, 75, 0.5);
  assert.equal(run.level, 75);
  assert.equal(Math.round(run.exp), Math.round(0.005 * expToNext(74) + 0.005 * expToNext(75)));
  assert.equal(run.level_start, 74);
});

test('a death is lost EXP, not negative gain; a big drop or a level jump restarts from the new value', () => {
  const run = feed(startRun(0, 'c'.repeat(32)), 0, 75, 50);
  feed(run, 5, 75, 45);
  assert.equal(run.deaths, 1);
  assert.equal(run.exp, 0);
  assert.equal(Math.round(run.exp_lost), Math.round(0.05 * expToNext(75)));
  feed(run, 10, 40, 10);          // another character: no gain, no loss
  assert.equal(run.exp, 0);
  assert.equal(run.level, 40);
  feed(run, 15, 40, 12);
  assert.ok(run.exp > 0);
});

test('active time stops while nothing is read and the run shows paused', () => {
  const run = feed(startRun(0, 'd'.repeat(32)), 0, 75, 10);
  // Each value is on screen for a second: read twice (frames every 0.5 s).
  for (let t = 1; t <= 600; t++) feed(run, t - 0.5, 75, Math.round((10 + t * 0.01) * 100) / 100);
  const live = summary(run, 600);
  assert.equal(live.status, 'active');
  assert.ok(Math.abs(live.active_seconds - 600) <= 1);
  // 5.99% of level 75 in 10 minutes: about 36% an hour.
  assert.ok(Math.abs(live.percent_per_hour - 35.94) < 0.5, String(live.percent_per_hour));
  assert.ok(live.exp_per_hour_1m > 0 && live.exp_per_hour_5m > 0);
  assert.ok(live.rate_history.length > 10 && live.rate_history.length <= 31);
  assert.equal(summary(run, 600 + GAP_SECONDS + 1).status, 'paused');
  assert.equal(summary(run, 600 + GAP_SECONDS + 1).pause_reason, 'screen');
  addReading(run, null, 700);
  addReading(run, { level: 75, exp_percent: 16.1 }, 1000);
  assert.ok(Math.abs(run.active - 600) <= 1, 'a 400 s gap is not active time');
  const done = summary(endRun(run, 1001), 1001);
  assert.equal(done.status, 'ended');
  assert.equal(done.ended_at, 1001);
  assert.equal(done.exp_per_hour_1m, null);
  assert.ok(done.idle_seconds >= 399);
});
