// 网页读屏's buffs (frontend/src/lib/grind-buffs.ts): minutes and seconds read from the tray to
// seconds left, the cast's length and its share, and one warning per cast.
import assert from 'node:assert/strict';
import test from 'node:test';
import { BuffBoard, buffClock } from '../../frontend/src/lib/grind-buffs.ts';

const noIcon = () => null;
/** Frames 0.1 s apart from `from` to `to`, each showing `read` for buff 1 (and any others). */
const feed = (board, from, to, read, others = []) => {
  for (let t = from; t < to - 1e-9; t += 0.1) board.push([{ id: 1, ...read }, ...others], t, noIcon);
};

test('a cast seen from its start: exact once the minutes tick', () => {
  const board = new BuffBoard(() => 3);
  board.push([{ id: 9, minutes: 1 }], 0, noIcon); // on before the run: a first frame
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
  const board = new BuffBoard(() => 3);
  board.push([], 0, noIcon);
  feed(board, 0.1, 5, { seconds: 30 });
  board.push([{ id: 1, minutes: 9 }], 5, noIcon); // a misread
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
  const board = new BuffBoard(() => 3);
  board.onWarn = (b) => warned.push(b.id);
  board.push([], 0, noIcon);
  for (let s = 10; s >= 1; s--) feed(board, 11 - s, 12 - s, { seconds: s });
  assert.deepEqual(warned, [1]);
  assert.equal(board.list()[0].warn, true);
  board.push([], 15, noIcon);
  assert.equal(board.list().length, 0);
});

test('time left reads like the game', () => {
  assert.equal(buffClock(185), '3:05');
  assert.equal(buffClock(41.2), '42s');
});
