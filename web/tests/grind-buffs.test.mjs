// 网页读屏's buffs (frontend/src/lib/grind-buffs.ts): minutes and seconds read from the tray to
// seconds left, the cast's length and its share, one warning per cast, pictures kept by id, and
// the same cast across a while out of the tray.
import assert from 'node:assert/strict';
import test from 'node:test';
import { BuffBoard, buffClock } from '../../frontend/src/lib/grind-buffs.ts';

const noIcon = () => null;
const board3 = () => new BuffBoard(() => 3, noIcon);
/** Frames 0.1 s apart from `from` to `to`, each showing `read` for buff 1 (and any others). */
const feed = (board, from, to, read, others = []) => {
  for (let t = from; t < to - 1e-9; t += 0.1) board.push([{ id: 1, ...read }, ...others], t);
};

test('a cast seen from its start: exact once the minutes tick', () => {
  const board = board3();
  board.push([{ id: 9, minutes: 1 }], 0); // on before the run: a first frame
  feed(board, 0.1, 10, { minutes: 4 }); // cast at 0.1 s: shows 4 (240-299 s left)
  let [b] = board.list().filter((x) => x.id === 1);
  assert.ok(b.left >= 240 && b.left < 300);
  feed(board, 10, 50, { minutes: 3 }); // ticks to 3 at 10 s: 240 s left then
  [b] = board.list().filter((x) => x.id === 1);
  assert.ok(Math.abs(b.left - (240 - (49.9 - 10.1))) < 0.5, String(b.left));
  // Its length: 240 s at the tick, 10 s after the cast.
  assert.ok(Math.abs(b.total - 250) < 0.5, String(b.total));
  assert.ok(Math.abs(b.share - b.left / b.total) < 1e-9);
});

test('one misread frame changes nothing; a cast again starts over', () => {
  const board = board3();
  board.push([], 0);
  feed(board, 0.1, 5, { seconds: 30 });
  board.push([{ id: 1, minutes: 9 }], 5); // a misread
  feed(board, 5.1, 6, { seconds: 25 });
  let [b] = board.list();
  assert.ok(b.left <= 25, String(b.left));
  feed(board, 6, 8, { minutes: 4 }); // cast again
  [b] = board.list();
  assert.ok(b.left >= 240);
  assert.ok(b.total >= 240 && b.total < 300);
});

test('a buff under the warning line warns once per cast, and is gone when it leaves', () => {
  const warned = [];
  const board = board3();
  board.onWarn = (b) => warned.push(b.id);
  board.push([], 0);
  for (let s = 10; s >= 1; s--) feed(board, 11 - s, 12 - s, { seconds: s });
  assert.deepEqual(warned, [1]);
  assert.equal(board.list()[0].warn, true);
  board.push([], 15);
  assert.equal(board.list().length, 0);
});

test('the seconds not read under a minute: it counts on down and still warns', () => {
  const warned = [];
  const board = board3();
  board.onWarn = (b) => warned.push(b.id);
  board.push([], 0);
  feed(board, 0.1, 10, { minutes: 2 });
  feed(board, 10, 70, { minutes: 1 }); // ticks to 1 at 10 s: 120 s left then
  feed(board, 70, 128, {}); // the yellow seconds not read
  const [b] = board.list();
  assert.ok(Math.abs(b.left - (120 - (127.9 - 10.1))) < 0.5, String(b.left));
  assert.deepEqual(warned, [1]);
});

test('out of the tray for a while and back: the same cast and its picture', () => {
  const board = new BuffBoard(() => 3, (b64) => 'data:' + b64);
  board.push([], 0);
  board.push([{ id: 1, minutes: 4, icon: 'A' }], 0.1);
  feed(board, 0.2, 10, { minutes: 4 });
  feed(board, 10, 30, { minutes: 3 }); // tick: exact from here
  const total = board.list()[0].total;
  for (let t = 30; t < 33; t += 0.1) board.push(null, t); // the tray not read: no change
  assert.equal(board.list().length, 1);
  for (let t = 33; t < 40; t += 0.1) board.push([], t); // a loading screen
  assert.equal(board.list().length, 0);
  feed(board, 40, 41, { minutes: 3 }); // back, without its picture
  const [b] = board.list();
  assert.equal(b.icon, 'data:A');
  assert.equal(b.total, total, 'not a new cast');
  assert.ok(Math.abs(b.left - (240 - (40.9 - 10.1))) < 0.5, String(b.left));
});

test('time left reads like the game', () => {
  assert.equal(buffClock(185), '3:05');
  assert.equal(buffClock(41.2), '42s');
});

test('voice is silent out of combat, at zero, on missing frames and at expiry', () => {
  let threshold = 0;
  const board = new BuffBoard(() => threshold, noIcon);
  const warned = [];
  board.onWarn = b => warned.push(b.id);
  feed(board, 0, 0.5, { seconds: 3 });
  threshold = 3;
  board.push([{ id: 1, seconds: 3 }], 0.6, false);
  board.push(null, 1);
  board.push([], 2);
  board.push([{ id: 1, seconds: 3 }], 4);
  assert.deepEqual(warned, []);
});

test('simultaneous and rediscovered icons do not queue identical voice lines', () => {
  const board = board3(), warned = [];
  board.onWarn = b => warned.push(b.id);
  feed(board, 0, 1, { seconds: 3 }, [{ id: 2, seconds: 2 }]);
  for (const t of [1, 1.1]) board.push([{ id: 3, seconds: 1 }], t);
  assert.deepEqual(warned, [1]);
  feed(board, 12, 14, { seconds: 35 });
  feed(board, 44, 45, { seconds: 3 });
  assert.deepEqual(warned, [1, 1]);
});

import { BuffAlerts } from '../../frontend/desktop/buff-alerts.ts';

test('a missing tens digit for many frames cannot trigger an early alarm', () => {
  const board = board3();
  const calls = [];
  board.onWarn = b => calls.push(b.id);
  feed(board, 0, 1, { seconds: 42 });
  feed(board, 1, 2, { seconds: 1 });
  assert.ok(board.list()[0].left >= 40);
  feed(board, 2, 3, { seconds: 40 });
  assert.deepEqual(calls, []);
});

function audioRun() {
  const alerts = new BuffAlerts(), calls = [];
  const push = (now, buffs, enabled = true, threshold = 3) =>
    alerts.push(buffs, now, threshold, enabled, id => calls.push(id), id => calls.push('+' + id));
  return { calls, push };
}
const skill = { source: 7, name: 'skill', left: 3, item_id: null };

test('combat warnings respect settings, suppress uncertain times and cancel repeats on recast', () => {
  const { calls, push } = audioRun();
  push(1, [skill], false);
  push(2, [skill], true, 0);
  push(3, [{ ...skill, uncertain: true }]);
  assert.deepEqual(calls, []);
  push(4, [skill, { ...skill, source: 8 }]);
  push(5, [{ ...skill, left: 2 }]);
  push(7, [{ ...skill, left: 240 }]);
  push(13, []);
  assert.deepEqual(calls, [7, 8]);
  push(14, []);
  push(25, []);
  assert.deepEqual(calls, [7, 8, 8]);
});

test('potion speech waits for removal and repeats only once', () => {
  const { calls, push } = audioRun();
  const item = { ...skill, source: -9, item_id: 9 };
  push(1, [item]);
  push(4, [{ ...item, left: 0, ending: true }]);
  push(4.9, []);
  assert.deepEqual(calls, []);
  push(5, []);
  push(15, []);
  push(30, []);
  assert.deepEqual(calls, [-9, -9]);
});

test('passive audio only on activation during combat, never on refresh or expiry', () => {
  const { calls, push } = audioRun();
  const proc = { ...skill, proc: true, on: 1 };
  push(1, [proc]);
  push(2, [{ ...proc, on: 2 }], false);
  push(3, [{ ...proc, on: 2 }]);
  push(4, [{ ...proc, on: 4 }]);
  push(5, [{ ...proc, on: 4, left: 59 }]);
  push(65, []);
  assert.deepEqual(calls, ['+7']);
});

import catalogue from '../../frontend/src/lib/buff-signatures.ts';

// Reconstruct just the sampled pixels from the shipped item sprites.
function bottle(source) {
  const samples = Buffer.from(catalogue.find(row => row.source === source).pixels, 'base64');
  const image = Buffer.alloc(30 * 30 * 4);
  let i = 0;
  for (let y = 1; y < 30; y += 2) for (let x = 1; x < 30; x += 2) {
    if (x < 13 && y >= 15) continue;
    samples.copy(image, 4 * (30 * y + x), i, i + 4);
    i += 4;
  }
  return image.toString('base64');
}

test('reused tray ids follow the new potion in both directions, including its clock and image', () => {
  for (const [old, next] of [[-2002004, -2002000], [-2002000, -2002004]]) {
    const board = new BuffBoard(() => 3, icon => icon);
    const show = (at, source, minutes) => {
      board.push([{ id: 7, minutes, icon: bottle(source) }], at);
      board.push([{ id: 7, minutes }], at + 0.1);
      return board.list()[0];
    };
    assert.equal(show(0, old, 1).identity.source, old);
    board.push([], 2);
    const current = show(9, next, 9);
    assert.equal(current.identity.source, next);
    assert.equal(current.icon, bottle(next));
    assert.ok(current.left > 599);
    assert.equal(board.list().length, 1);
  }
});
