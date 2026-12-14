// 网页读屏 (frontend/src/lib/grind-screen.ts): status bar readings to a run summary.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import { startRun, addReading, addEvents, addQuickslot, addMapTitle, endRun, summary, GAP_SECONDS, holdRun, screenFighting } from '../../frontend/src/lib/grind-screen.ts';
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

test('mesos and pickups add up from the messages; before the first reading nothing counts', () => {
  const run = startRun(0, 'e'.repeat(32));
  addEvents(run, [{ kind: 'mesos', amount: 999 }], 0);
  assert.equal(run.mesos, 0, 'not yet reading the status bar');
  feed(run, 0, 75, 10);
  addEvents(run, [{ kind: 'mesos', amount: 147 }, { kind: 'item', name: 'Pelvic Bone', quantity: 1, tab: 'Etc' }], 1);
  addEvents(run, [{ kind: 'item', name: 'Pelvic Bone', quantity: 2, tab: 'Etc' }, { kind: 'mesos', amount: 113 }], 2);
  const s = summary(run, 3);
  assert.equal(s.mesos, 260);
  assert.deepEqual(s.loot.map((r) => [r.name, r.quantity]), [['Pelvic Bone', 3]]);
});

test('shortened item labels stay separate by bag tab and summaries are snapshots', () => {
  const run = feed(startRun(0, 'f'.repeat(32)), 0, 75, 10);
  const item = { kind: 'item', name: 'Ancient Fairy...', quantity: 1 };
  addEvents(run, [{ ...item, tab: 'Equip' }, { ...item, tab: 'Etc' }], 2);
  const first = summary(run, 2);
  addEvents(run, [{ ...item, tab: 'Etc' }], 3);
  assert.deepEqual(first.loot.map(r => [r.tab, r.quantity]), [['Equip', 1], ['Etc', 1]]);
  assert.deepEqual(summary(run, 3).loot.map(r => [r.name, r.tab, r.quantity]),
    [[item.name, 'Equip', 1], [item.name, 'Etc', 2]]);
});

test('quickslot: a count read twice counts; down is used, up is restocked, another item starts over', () => {
  const run = feed(startRun(0, 'f'.repeat(32)), 0, 75, 10);
  const slots = (c6, c7, id7 = 2010005) => Array.from({ length: 8 }, (_, i) =>
    i === 6 ? { count: c6, item_id: 2000002 } : i === 7 ? { count: c7, item_id: id7 } : { count: null, item_id: null });
  for (const [c6, c7] of [[316, 1053], [316, 1053], [314, 1053], [314, 1053], [999, 1053], [313, 1053], [313, 1053], [313, 1050], [313, 1050]])
    addQuickslot(run, slots(c6, c7), 1);
  let used = Object.fromEntries(summary(run, 2).consumables.map((r) => [r.item_id, r.used]));
  // 316 -> 314 -> 313 (a one-off 999 is a misread); 1053 -> 1050.
  assert.deepEqual(used, { 2000002: 3, 2010005: 3 });
  addQuickslot(run, slots(400, 1050), 2); addQuickslot(run, slots(400, 1050), 2);
  assert.equal(summary(run, 3).consumables.find((r) => r.item_id === 2000002).used, 3, 'buying more is not using');
  addQuickslot(run, slots(400, 20, 2000003), 3); addQuickslot(run, slots(400, 20, 2000003), 3);
  addQuickslot(run, slots(400, 18, 2000003), 3); addQuickslot(run, slots(400, 18, 2000003), 3);
  used = Object.fromEntries(summary(run, 4).consumables.map((r) => [r.item_id, r.used]));
  assert.deepEqual(used, { 2000002: 3, 2010005: 3, 2000003: 2 });
});

test('HP and MP are kept as last read', () => {
  const run = startRun(0, '0'.repeat(32));
  addReading(run, { level: 75, exp_percent: 10, hp: [1468, 2124], mp: [573, 1718] }, 0);
  assert.deepEqual(summary(run, 1).vitals, { hp: 1468, max_hp: 2124, mp: 573, max_mp: 1718 });
});

test('minimap titles: each spelling counted, most read first, at most 8', () => {
  const run = feed(startRun(0, '1'.repeat(32)), 0, 75, 10);
  for (const [street, name, n] of [['Victoria Road', 'Camp 2', 3], ['VicteHa Road', 'Canqr 2', 2], ['Deep Passage', 'Dilapidated Tomb', 4]])
    for (let i = 0; i < n; i++) addMapTitle(run, { street, name });
  addMapTitle(run, null);
  const titles = summary(run, 1).map_titles;
  assert.deepEqual(titles.map((t) => [t.name, t.count]), [['Dilapidated Tomb', 4], ['Camp 2', 3], ['Canqr 2', 2]]);
});

test('screen combat follows confirmed EXP and clears on pause', () => {
  const run = feed(startRun(0, 'f'.repeat(32)), 0, 77, 42.45);
  assert.equal(screenFighting(run, 1), false);
  feed(run, 1, 77, 42.46);
  assert.equal(screenFighting(run, 11.5), true);
  assert.equal(screenFighting(run, 11.6), false);
  holdRun(run, true);
  holdRun(run, false);
  assert.equal(screenFighting(run, 2), false);
});

test('idle timeout credits only ten seconds after gain and resumes on confirmed EXP', () => {
  const r = feed(startRun(0), 0, 77, 42.45);
  r.idleSeconds = 60;
  feed(r, 10, 77, 42.46);
  for (let t = 11; t <= 450; t++) feed(r, t, 77, 42.46);
  assert.equal(summary(r, 451).pause_reason, 'idle');
  assert.equal(summary(r, 451).active_seconds, 20);
  feed(r, 452, 77, 42.47);
  assert.equal(summary(r, 453).status, 'active');
  assert.equal(summary(r, 453).active_seconds, 20);
});

test('confirmed EXP resolves only the rounding uncertainty in the bar', () => {
  const r = feed(startRun(0), 0, 77, 40);
  feed(r, 1, 77, 40.01);
  addEvents(r, [{ kind: 'exp', amount: 242, party: false }], 2);
  assert.equal(summary(r, 2).exp, 242);
  addEvents(r, [{ kind: 'exp', amount: 9999, party: false }], 3);
  assert.equal(summary(r, 3).exp, Math.round(expToNext(77) / 10000));
});

test('off-bar MP inference needs repeated full restores and a learned cost, never doubles a visible slot', () => {
  const r = feed(startRun(0), 0, 77, 40);
  let t = 0.5;
  const mp = n => addReading(r, { level: 77, exp_percent: 40, hp: [1300, 2168], mp: [n, 1752] }, t += 0.1);
  [600, 586, 572, 558, 544, 530, 666, 816].forEach(mp);
  assert.deepEqual(summary(r, t).consumables, []);
  mp(966);
  const [row] = summary(r, t).consumables;
  assert.equal(row.item_id, 2010005);
  assert.equal(row.used, 3);
  assert.equal(row.estimated, true);
  addQuickslot(r, [{ item_id: 2010005, count: 88 }], t);
  assert.deepEqual(summary(r, t).consumables, []);
});
