// 刷图 物品排除（GRIND_ITEM_EXCLUSION.md）in the client. Off by default: no eye buttons until
// 设置 › 高级 turns it on (exclude_enabled). Then the eye button on a loot or consumable row adds
// the item to exclude_loot / exclude_used through api.grind('settings', …); the row shows 不计入 and
// goes last; 高级 lists the item and its × button takes it out again.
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
  attacks: [], casts: [], buffs: [], mobs: [], recent: [], drops: [], combat: [],
  loot: [
    { t: 1, item_id: 2000002, name: '白色药水', quantity: 20, value: 2000, unit: 100, priced: true },
    { t: 2, item_id: 4000021, name: '皮革', quantity: 10, value: 1000, unit: 100, priced: true },
  ],
  consumables: [
    { item_id: 2000002, name: '白色药水', used: 10, cost: 1000, remaining: 10, minutes_left: 60 },
    { item_id: 2002001, name: '速度药丸', used: 2, cost: 0, remaining: 5, minutes_left: 300 },
  ],
  item_names: { 2000002: '白色药水' },
};
const settings = { buff_warn_seconds: 10, buff_sound: false, hotkeys: {}, exclude_enabled: false, exclude_loot: [], exclude_used: [],
  overlay: { enabled: false, layout: 'standard', theme: 'dark', opacity: .92, scale: 1, fields: ['time'] } };

try {
  const page = await browser.newPage({ viewport: { width: 880, height: 900 } });
  const errors = []; page.on('pageerror', e => errors.push(e.message));
  await page.addInitScript(({ run, settings }) => {
    window.saved = [];
    // What grind_tracker.summarize() reports for the lists in settings: excluded rows at 0, flagged, last.
    const summary = () => {
      const on = settings.exclude_enabled === true, r = structuredClone(run);
      const out = new Set(on ? settings.exclude_loot : []), used = new Set(on ? settings.exclude_used : []);
      r.loot = r.loot.map(row => out.has(row.item_id) ? { ...row, value: 0, unit: 0, priced: false, excluded: true } : row);
      r.consumables = r.consumables.map(row => used.has(row.item_id) ? { ...row, cost: 0, excluded: true } : row);
      r.excluded = { loot: [...out], used: [...used] };
      r.item_value = r.loot.reduce((n, row) => n + row.value, 0);
      r.consume_cost = r.consumables.reduce((n, row) => n + (row.cost ?? 0), 0);
      return r;
    };
    const live = () => ({ alive_at: Date.now() / 1000, stale: false, runs: [summary()], finished: [], calibration: [], characters: [] });
    const state = { version: '0.8.22', phase: 'idle', mode: 'scan', message: '', room: null, channel: null, visited: 0,
      uploaded: 0, capture: 'connected', upload: 'ready', updates: 'up_to_date', selected: 12,
      windows: [{ id: 12, title: 'MapleStory', pid: 42 }], theme: 'light', language: 'zh', activities: [], maximized: false };
    window.pywebview = { api: { ready: async () => state, workspace: async () => ({ linked: false }),
      command: async () => true,
      state: async () => ({ live: live(), settings, editing: false, language: 'zh', update: null }),
      grind: async (name, value) => {
        if (name === 'settings') { window.saved.push(structuredClone(value)); Object.assign(settings, value); return structuredClone(settings); }
        if (name === 'history') return [];
        return { live: live(), settings: structuredClone(settings), editing: false, calibrating: false, calibration: null };
      },
    } };
  }, { run, settings });
  await page.goto(base);
  await page.getByRole('button', { name: '刷图', exact: true }).click();
  const loot = page.locator('section.well', { has: page.getByRole('heading', { name: '本次战利品' }) });
  const used = page.locator('section.well', { has: page.getByRole('heading', { name: '消耗品' }) });
  const tabs = page.getByRole('navigation', { name: '刷图' });
  await loot.getByText('白色药水').waitFor();
  assert.deepEqual(await loot.locator('.grind-row:not(.grind-mesos) .t b').allInnerTexts(), ['白色药水', '皮革'], 'by value before excluding');
  assert.equal(await loot.getByText('不计入', { exact: true }).count(), 0);
  assert.equal(await page.locator('.grind-exclude').count(), 0, 'off by default: no eye buttons');

  // 设置 › 高级 is folded; its switch turns 物品排除 on (the lists only show while it is on).
  await tabs.getByRole('button', { name: '设置' }).click();
  const advanced = page.locator('details.grind-advanced');
  await advanced.waitFor();
  assert.equal(await advanced.evaluate(e => e.open), false, '高级 starts folded');
  assert.equal(await page.locator('.grind-exclusions').count(), 0);
  await advanced.locator('summary').click();
  await advanced.getByLabel('物品排除：指定物品不计入收益或成本').check();
  assert.deepEqual(await page.evaluate(() => window.saved), [{ exclude_enabled: true }]);
  await page.locator('.grind-exclusions').first().waitFor();
  await tabs.getByRole('button', { name: '实时' }).click();
  await loot.getByText('白色药水').waitFor();

  // Leave the self-made potions out of the loot value: saved as exclude_loot, row shows 不计入 and goes last.
  await loot.locator('.grind-row', { hasText: '白色药水' }).getByRole('button', { name: '掉落不计价：不计入收益' }).click();
  await loot.getByText('不计入', { exact: true }).waitFor();
  assert.deepEqual(await page.evaluate(() => window.saved.at(-1)), { exclude_loot: [2000002] });
  assert.deepEqual(await loot.locator('.grind-row:not(.grind-mesos) .t b').allInnerTexts(), ['皮革', '白色药水'], 'an excluded row goes last');
  const back = loot.locator('.grind-row', { hasText: '白色药水' });
  assert.match(await back.getAttribute('class'), /\bexcluded\b/);
  assert.equal(await back.getByRole('button', { name: '重新计入收益' }).getAttribute('aria-pressed'), 'true');

  // Consumables are a separate list: the same potion still costs until it is excluded there too.
  assert.equal(await used.getByText('不计入', { exact: true }).count(), 0, 'exclude_loot leaves the cost alone');
  await used.locator('.grind-row', { hasText: '白色药水' }).getByRole('button', { name: '消耗不计价：不计入成本' }).click();
  await used.getByText('不计入', { exact: true }).waitFor();
  assert.deepEqual(await page.evaluate(() => window.saved.at(-1)), { exclude_used: [2000002] });
  assert.deepEqual(await used.locator('.grind-row .t b').allInnerTexts(), ['速度药丸', '白色药水']);

  // 设置 › 高级 lists both, named from the run; × takes the loot one out again.
  await tabs.getByRole('button', { name: '设置' }).click();
  if (!await advanced.evaluate(e => e.open)) await advanced.locator('summary').click();
  const lists = page.locator('.grind-exclusions');
  await lists.first().getByText('白色药水').waitFor();
  assert.equal(await lists.count(), 2);
  assert.match(await lists.nth(0).innerText(), /掉落不计价[\s\S]*白色药水/);
  assert.match(await lists.nth(1).innerText(), /消耗不计价[\s\S]*白色药水/);
  await lists.nth(0).getByRole('button', { name: '重新计入 白色药水' }).click();
  await lists.nth(0).getByText('没有。', { exact: false }).waitFor();
  assert.deepEqual(await page.evaluate(() => window.saved.at(-1)), { exclude_loot: [] });
  assert.match(await lists.nth(1).innerText(), /白色药水/, 'the consumable list keeps its item');

  // Off again: the eye buttons go and the kept list no longer applies.
  await advanced.getByLabel('物品排除：指定物品不计入收益或成本').uncheck();
  assert.deepEqual(await page.evaluate(() => window.saved.at(-1)), { exclude_enabled: false });
  assert.equal(await page.locator('.grind-exclusions').count(), 0);
  await tabs.getByRole('button', { name: '实时' }).click();
  await used.getByText('白色药水').waitFor();
  assert.equal(await page.locator('.grind-exclude').count(), 0);
  // The next poll brings the run revalued without the kept list.
  await used.getByText('不计入', { exact: true }).waitFor({ state: 'detached' });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  assert.deepEqual(errors, []);
  console.log('grind exclusion: off by default, 高级 switch shows the eye buttons, both lists saved, 不计入 rows go last, × removes, off again stops applying');
} finally {
  await browser.close();
  server.close();
}
