// 刷图「掉落分级提醒」(drop_tiers, GRIND_TRACKER.md 掉落分级提醒) in the client: the switch sits in 设置 › 高级,
// off by default, and goes to api.grind('settings', …). With it on the tracker gives drops and pickups their
// stars (tier): the overlay pops up two stars and up in the tier's colour with its stars, lists one star on
// the ground only, picks the most stars of several new drops, and says drop_t4 / drop_t5 for four and five.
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
    window.saved = []; window.testDrops = []; window.testRecent = []; window.played = [];
    // Clips play at once and end (the voice pack is not served here); synthesized chimes stay silent.
    window.Audio = class { constructor(src) { this.src = src; window.played.push(src); }
      play() { setTimeout(() => this.onended?.(), 5); return Promise.resolve(); } };
    window.speechSynthesis = undefined;
    const settings = { buff_warn_seconds: 10, buff_sound: true, hotkeys: {}, exclude_enabled: false, exclude_loot: [], exclude_used: [],
      drop_party: true, ...extra.settings,
      overlay: { enabled: true, layout: 'slim', theme: 'dark', opacity: .92, scale: 1, fields: ['time', 'exp_rate', 'profit'] } };
    const live = () => ({ alive_at: Date.now() / 1000, stale: false, runs: [{ ...structuredClone(run), recent: window.testRecent }],
      finished: [], calibration: [], characters: [{ name: 'Me', level: 70, job: 230, map_id: 1, buffs: [], drops: window.testDrops }] });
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
  // 设置 › 高级 (folded): 掉落分级提醒, on by default, saved as drop_tiers.
  {
    const page = await browser.newPage({ viewport: { width: 880, height: 900 } });
    const errors = []; page.on('pageerror', e => errors.push(e.message));
    await bridge(page);
    await page.goto(base);
    await page.getByRole('button', { name: '刷图', exact: true }).click();
    await page.getByRole('navigation', { name: '刷图' }).getByRole('button', { name: '设置' }).click();
    const advanced = page.locator('details.grind-advanced');
    await advanced.waitFor();
    await advanced.locator('summary').click();
    const tiers = advanced.getByLabel('掉落分级提醒：按单价分一星到五星');
    assert.equal(await tiers.isChecked(), true, 'on by default');
    assert.equal(await advanced.getByLabel('掉落语音提醒').isChecked(), true, 'drop voice on by default');
    assert.equal(await advanced.locator('.note').count(), 0);
    await tiers.uncheck();
    assert.deepEqual(await page.evaluate(() => window.saved), [{ drop_tiers: false }]);
    assert.equal(await advanced.locator('.note').count(), 0, 'no explanatory paragraph (AGENTS.md: explained in GRIND_TRACKER.md)');
    assert.deepEqual(errors, []);
    await page.close();
  }
  // The overlay with tiers on.
  {
    const page = await browser.newPage({ viewport: { width: 296, height: 620 } });
    const errors = []; page.on('pageerror', e => errors.push(e.message));
    await bridge(page, { settings: { drop_tiers: true } });
    await page.goto(base + '/overlay.html');
    await page.locator('.ov-slim').waitFor();
    // A pickup from before the overlay opened is not toasted (the first poll only notes it).
    await page.evaluate(() => window.testRecent.push({ t: Date.now() / 1000 - 60, kind: 'loot', item_id: 1402008, name: '虎剑', quantity: 1,
      unit: 455000, basis: 'typical', value: 455000, notable: false, alert: true, tier: 3 }));
    const drops = list => page.evaluate(list => { const t = Date.now() / 1000; window.testDrops.push(...list.map(d => ({ t, value: 100, by: 'me', ...d }))); }, list);
    // One star: listed on the ground in grey, no pop-up, nothing said.
    await drops([{ object: 1, item_id: 1060050, name: '褐色皮护腿', tier: 1, alert: false, listed: true }]);
    await page.locator('.ov-ground-row.t1').waitFor();
    await page.waitForTimeout(1200);
    assert.equal(await page.locator('.ov-drop').count(), 0, 'no pop-up for one star');
    assert.equal(await page.locator('.ov-ground-row.t1 .ov-stars path').count(), 1, 'framed icon with its stars');
    assert.match(await page.locator('.ov-ground-row.t1').innerText(), /约/, 'the ground list shows the price');
    assert.deepEqual(await page.evaluate(() => window.played), []);
    // Three at once: the five-star one pops up, in orange with five stars, and is announced as 五星掉落.
    await drops([{ object: 2, item_id: 1402008, name: '虎剑', tier: 3, alert: true, listed: true },
                 { object: 3, item_id: 2070005, name: '金钱镖', tier: 5, alert: true, listed: true },
                 { object: 4, item_id: 2044702, name: '拳套攻击卷轴', tier: 2, alert: true, listed: true }]);
    const pop = page.locator('.ov-drop.tier.t5');
    await pop.waitFor();
    assert.match(await pop.innerText(), /金钱镖/);
    assert.equal(await pop.locator('.ov-stars path').count(), 5);
    await page.waitForFunction(() => window.played.length >= 2);
    assert.deepEqual(await page.evaluate(() => window.played.slice(0, 2)), ['voice/zh/drop_t5.mp3', 'voice/zh/item/2070005.mp3']);
    assert.equal(await page.locator('.ov-ground-row.tier').count(), 4);
    assert.equal(await page.locator('.ov-ground-row.t3 img').evaluate(i => getComputedStyle(i).boxShadow.includes('rgb')), true, 'framed icon');
    // Four stars say 四星掉落; two and three the usual 有好东西掉了.
    await page.evaluate(() => { window.played = []; });
    await page.waitForTimeout(1100);
    await drops([{ object: 5, item_id: 2070003, name: '雪花镖', tier: 4, alert: true, listed: true }]);
    await page.waitForFunction(() => window.played.length >= 2);
    assert.equal(await page.evaluate(() => window.played[0]), 'voice/zh/drop_t4.mp3');
    await page.evaluate(() => { window.played = []; });
    await page.waitForTimeout(1100);
    await drops([{ object: 6, item_id: 2044702, name: '拳套攻击卷轴', tier: 2, alert: true, listed: true }]);
    await page.waitForFunction(() => window.played.length >= 1);
    assert.equal(await page.evaluate(() => window.played[0]), 'voice/zh/drop_alert.mp3');
    // A party kill with 队友掉落 off: neither popped up nor listed, stars or not.
    await drops([{ object: 7, item_id: 1372007, name: '大魔法师短杖', tier: 5, by: 'party', alert: false, listed: false }]);
    await page.waitForTimeout(1200);
    assert.equal(await page.locator('.ov-ground-row', { hasText: '大魔法师短杖' }).count(), 0);
    // A pickup worth four stars: the toast in gold with its stars.
    await page.evaluate(() => window.testRecent.unshift({ t: Date.now() / 1000, kind: 'loot', item_id: 2070003, name: '雪花镖', quantity: 1,
      unit: 900000, basis: 'typical', value: 900000, notable: true, alert: true, tier: 4 }));
    await page.locator('.ov-toast.tier.t4').waitFor();
    assert.match(await page.locator('.ov-toast').innerText(), /雪花镖/);
    assert.equal(await page.locator('.ov-toast .ov-stars path').count(), 4);
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log('grind drop tiers: 高级 switch off by default and saved; stars, colours, one star only listed, most stars announced with its clip');
} finally {
  await browser.close();
  server.close();
}
