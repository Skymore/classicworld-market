import test from 'node:test';
import assert from 'node:assert/strict';
import { adoptAccount, userStorage, flush, getSyncState } from '../js/lib/user-data.js';

for (const fixture of [
  { label: 'mute and restore buff sound', key: 'grind.settings', old: '{"buff_sound":true}', next: '{"buff_sound":false}' },
  { label: 'add and remove a watch', key: 'watchlist', old: '[]', next: '[2000002]' },
]) {
  test(fixture.label + ' while the first write is still in flight', async (t) => {
    const { key, old, next } = fixture;
    const start = key === 'watchlist' ? [] : [{ kind: 'pref', key, value: old, version: 1 }];
    let records = start;
    const calls = [];
    const gate = Promise.withResolvers();
    const storage = new Map();
    const previous = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
      getItem: k => storage.get(k) ?? null,
      setItem: (k, v) => storage.set(k, v),
      removeItem: k => storage.delete(k),
    } });
    t.after(async () => {
      await adoptAccount(null);
      if (previous) Object.defineProperty(globalThis, 'localStorage', previous);
      else delete globalThis.localStorage;
    });
    t.mock.method(globalThis, 'fetch', async (_, options) => {
      if (options.body) {
        const { operations } = JSON.parse(options.body);
        calls.push(operations);
        if (calls.length === 1) await gate.promise;
        records = operations.map(r => ({ ...r, version: r.version + 1 }));
      }
      return Response.json({ records });
    });
    await adoptAccount({ signed_in: true, public_id: 'one' });
    userStorage.setItem(key, next);
    const saving = flush();
    userStorage.setItem(key, old);
    gate.resolve();
    await saving;
    assert.equal(userStorage.getItem(key), old);
    assert.equal(getSyncState().pending, 1);
    await flush();
    assert.equal(calls.length, 2);
    assert.equal(calls[1][0].version, calls[0][0].version + 1);
    assert.equal(calls[1][0].value, key === 'watchlist' ? null : old);
    assert.equal(getSyncState().pending, 0);
    assert.equal(getSyncState().conflicts, 0);
  });
}
