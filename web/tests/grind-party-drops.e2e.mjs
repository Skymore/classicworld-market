// 刷图「队友打出的掉落也提醒」(drop_party, GRIND_TRACKER.md 队友掉落提醒) in the client: the switch sits in
// 设置 › 高级, on by default, and goes to api.grind('settings', …). The overlay shows and lists only drops the
// tracker marks alert, so a party kill's drop with the switch off neither pops up nor is listed.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_MODULE || 'playwright');
const root = fileURLToPath(new URL('../../desktop_ui/', import.meta.url));
const server = createServer(async (req, res) => {
  try {
    const p = new URL(req.url, 'http://localhost').pathname;
    const file = path.join(root, p === '/' ? 'index.html' : p);
    res.setHeader('Content-Type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html');
    res.end(await readFile(file));
  } catch { res.writeHead(404).end(); }
});
await new Promise(r => server.listen(0, '127.0.0.1', r));
const base = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ channel: process.env.PLAYWRIGHT_CHANNEL || undefined });
const run = {
  id: 'test', status: 'active', character: { name: 'Tester', level: 68, job: 310 }, level: 68,
  map_id: 10004141, map_name: '第2军营', job_name: '猎人', active_seconds: 600, idle_seconds: 0,
  exp: 10000, exp_per_hour: 60000, exp_percent: 25, percent_per_hour: 20, eta_seconds: 3600,
  net: 3000, net_per_hour: 18000, mesos: 1000, item_value: 3000, consume_cost: 1000, mesos_spent: 0,
  kills: 24, kills_per_hour: 144, deaths: 0, gaps: 0, pending_prices: 0, rate_history: [],
  attacks: [], casts: [], buffs: [], mobs: [], recent: [], drops: [], combat: [], loot: [], consumables: [],
};
async function bridge(page, extra = {}) {
  await page.addInitScript(({ run, extra }) => {
    window.saved = []; window.testDrops = [];
    const settings = { buff_warn_seconds: 10, buff_sound: false, hotkeys: {}, exclude_enabled: false, exclude_loot: [], exclude_used: [],
      ...extra.settings,
      overlay: { enabled: true, layout: 'slim', theme: 'dark', opacity: .92, scale: 1, fields: ['time', 'exp_rate', 'profit'] } };
    const live = () => ({ alive_at: Date.now() / 1000, stale: false, runs: [structuredClone(run)], finished: [], calibration: [],
      characters: [{ name: 'Me', level: 70, job: 230, map_id: 1, buffs: [], drops: window.testDrops }] });
    const state = { version: '0.8.23', phase: 'idle', mode: 'scan', message: '', room: null, channel: null, visited: 0,
      uploaded: 0, capture: 'connected', upload: 'ready', updates: 'up_to_date', selected: 12,
      windows: [{ id: 12, title: 'MapleStory', pid: 42 }], theme: 'light', language: 'zh', activities: [], maximized: false };
    window.pywebview = { api: { ready: async () => state, workspace: async () => ({ linked: false }), command: async () => true,
      state: async () => ({ live: live(), settings, editing: false, language: 'zh', update: null }),
      grind: async (name, value) => {
        if (name === 'settings') { window.saved.push(structuredClone(value)); Object.assign(settings, value); return structuredClone(settings); }
        if (name === 'history') return [];
        return { live: live(), settings: structuredClone(settings), editing: false, calibrating: false, calibration: null };
      },
    } };
  }, { run, extra });
}

try {
  // 设置 › 高级 (folded): 队友打出的掉落也提醒, on by default, saved as drop_party.
  {
    const page = await browser.newPage({ viewport: { width: 880, height: 900 } });
    const errors = []; page.on('pageerror', e => errors.push(e.message));
    await bridge(page);
    await page.goto(base);
    await page.getByRole('button', { name: '刷图', exact: true }).click();
    await page.getByRole('navigation', { name: '刷图' }).getByRole('button', { name: '设置' }).click();
    const advanced = page.locator('details.grind-advanced');
    await advanced.waitFor();
    assert.equal(await advanced.evaluate(e => e.open), false, '高级 starts folded');
    await advanced.locator('summary').click();
    const party = advanced.getByLabel('队友打出的掉落也提醒');
    assert.equal(await party.isChecked(), true, 'on by default');
    await party.uncheck();
    assert.deepEqual(await page.evaluate(() => window.saved), [{ drop_party: false }]);
    assert.equal(await party.isChecked(), false);
    assert.deepEqual(errors, []);
    await page.close();
  }
  // The overlay: a drop marked alert: false (a party kill with the setting off) neither pops up nor
  // joins the list on the ground; one without the field (an older client) shows as before.
  {
    const page = await browser.newPage({ viewport: { width: 296, height: 620 } });
    const errors = []; page.on('pageerror', e => errors.push(e.message));
    await bridge(page);
    await page.goto(base + '/overlay.html');
    await page.locator('.ov-slim').waitFor();
    const drop = d => page.evaluate(d => window.testDrops.push({ t: Date.now() / 1000, value: 100, ...d }), d);
    await drop({ object: 1, item_id: 1302004, name: '九龙刀', by: 'party', by_name: '小明', alert: false });
    await page.waitForTimeout(1500);
    assert.equal(await page.locator('.ov-drop').count(), 0, 'no pop-up for a quiet party drop');
    assert.equal(await page.locator('.ov-ground-row').count(), 0, 'and not on the ground list');
    await drop({ object: 2, item_id: 2070005, name: '金钱镖', by: 'me', alert: true });
    await page.locator('.ov-drop').waitFor();
    assert.match(await page.locator('.ov-drop').innerText(), /金钱镖/);
    assert.equal(await page.locator('.ov-ground-row').count(), 1);
    await drop({ object: 3, item_id: 2040001, name: '头盔命中率卷轴', by: 'party' });   // an older client: no alert field
    await page.locator('.ov-ground-row').nth(1).waitFor();
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log('grind party drops: 高级 switch on by default and saved, quiet party drops neither pop up nor list on the overlay');
} finally {
  await browser.close();
  server.close();
}
