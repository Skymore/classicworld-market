// 网页读屏 on /grind: the shared window is a canvas showing real status bar frames
// (server/crates/market-core/tests/data/status, a 2560x1440 recording, name blanked) at the bottom
// of a game-sized picture. The page's worker reads level and EXP % with web/grind/reader.wasm,
// pushes the open run, and saves it when stopped; the live page and the run page show it.
import { installGameWindow } from './grind-window.mjs';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_MODULE || 'playwright');
const web = path.resolve(fileURLToPath(new URL('..', import.meta.url)));

// What the site keeps of a run read from the screen (grind_runs::screen_run_value).
const FIELDS = ['id', 'status', 'pause_reason', 'started_at', 'ended_at', 'active_seconds', 'idle_seconds', 'level', 'level_start',
  'exp', 'exp_now', 'exp_percent', 'exp_per_hour', 'exp_per_hour_5m', 'exp_per_hour_1m', 'percent_per_hour', 'eta_seconds', 'rate_history', 'vitals'];
const kept = (run) => ({ ...Object.fromEntries(FIELDS.filter((k) => k in run).map((k) => [k, run[k]])),
  character: { level: run.level }, source: 'screen', kills: 0, net: run.mesos || 0, mesos: run.mesos || 0, item_value: 0, consume_cost: 0,
  loot: [], consumables: [], mobs: [], drops: [], segments: [], buffs: [], attacks: [], casts: [] });
let live = [];
const saved = [];
const pushes = [];
let slowReply = null;
let slowIndex = -1;
const prices = [];
const debugs = [];
let signedIn = true;

const json = (res, data) => { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(data)); };
const type = (file) => file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : file.endsWith('.wasm') ? 'application/wasm'
  : file.endsWith('.svg') ? 'image/svg+xml' : 'text/html';
const body = (req) => new Promise((resolve) => { let s = ''; req.on('data', (c) => { s += c; }); req.on('end', () => resolve(JSON.parse(s || '{}'))); });
const preferences = new Map();
const server = createServer(async (req, res) => {
  const url = new URL(req.url, 'http://fixture');
  if (url.pathname === '/api/v1/account') return json(res, signedIn ? { signed_in: true, public_id: 'me', csrf: 'token', nickname: '测试', stats: {} } : { signed_in: false });
  if (url.pathname === '/api/v1/account/data') {
    if (req.method === 'POST') {
      for (const op of (await body(req)).operations)
        preferences.set(op.kind + ':' + op.key, { ...op, version: op.version + 1 });
    }
    return json(res, { records: [...preferences.values()] });
  }
  if (url.pathname === '/api/v1/grind/screen/price') {
    const { run } = await body(req);
    prices.push(run);
    return json(res, { run: { ...kept(run), map_id: 10004141, map_name: '第2军营' } });
  }
  if (url.pathname === '/api/v1/grind/screen/live') {
    assert.equal(req.headers['x-csrf-token'], 'token');
    const { runs } = await body(req);
    const delay = slowReply;
    slowReply = null;
    pushes.push(runs);
    if (delay) {
      slowIndex = pushes.length;
      await delay.promise;
    }
    live = runs.map((r) => ({ ...kept(r), live_at: Date.now() / 1000 }));
    return json(res, { ok: true, kept: live.length, runs: live.map((r) => ({ ...r, map_id: 10004141, map_name: delay ? '延迟报价' : '第2军营' })) });
  }
  if (url.pathname === '/api/v1/grind/screen/debug') {
    const chunks = [];
    for await (const c of req) chunks.push(c);
    debugs.push({ png: Buffer.concat(chunks), meta: JSON.parse(req.headers['x-screen-debug'] || '{}') });
    return json(res, { ok: true, id: '1765170000_abcd1234' });
  }
  if (url.pathname === '/api/v1/grind/screen/run') {
    const { run } = await body(req);
    saved.push(kept(run));
    live = [];
    return json(res, { ok: true, row: saved.length });
  }
  if (url.pathname === '/api/v1/grind/live') return json(res, { runs: live });
  if (url.pathname === '/api/v1/grind/runs') return json(res, { runs: saved.map((r, i) => ({ ...r, row: i + 1, share_code: null, segment_count: 0 })) });
  const one = url.pathname.match(/^\/api\/v1\/grind\/runs\/(\d+)$/);
  if (one) return json(res, { row: Number(one[1]), run: saved[Number(one[1]) - 1], share_code: null, comparison: null });
  if (url.pathname.endsWith('/events')) { res.writeHead(200, { 'Content-Type': 'text/event-stream' }); res.write(': ok\n\n'); return; }
  if (url.pathname.startsWith('/api/')) return json(res, {});
  const rel = url.pathname.startsWith('/web/') ? url.pathname.slice(5) : 'index.html';
  const file = path.resolve(web, rel);
  if (!file.startsWith(web)) { res.writeHead(404); return res.end(); }
  try { res.setHeader('Content-Type', type(file)); res.end(await readFile(file)); } catch { res.writeHead(404); res.end(); }
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ channel: process.env.PLAYWRIGHT_CHANNEL || undefined });

try {
  const errors = [];
  const page = await browser.newPage({ viewport: { width: 1100, height: 900 } });
  page.on('pageerror', (e) => errors.push(e.message));
  let signatureRequests = 0;
  page.on('request', r => {
    if (new URL(r.url()).pathname.includes('/chunks/grind-buffs-')) signatureRequests++;
  });
  await page.clock.install();
  await installGameWindow(page);
  if (process.env.GRIND_PAGE_FRAMES)
    await page.addInitScript(() => { delete window.MediaStreamTrackProcessor; });
  await page.goto(origin + '/grind?lang=zh');
  const panel = page.locator('[data-grind-screen]');
  await panel.waitFor();
  assert.match(await panel.innerText(), /共享冒险岛窗口/);
  // The first visit walks through three steps; it does not come back by itself.
  const guide = page.locator('[data-screen-guide]');
  assert.match(await guide.innerText(), /1 \/ 3/);
  if (process.env.GRIND_SHOTS) await page.screenshot({ path: path.join(process.env.GRIND_SHOTS, 'screen-guide.png') });
  for (let i = 0; i < 3; i++) await page.locator('[data-screen-guide-next]').click();
  assert.equal(await guide.count(), 0);
  const startButton = page.locator('[data-screen-start]');
  assert.equal(signatureRequests, 0, 'viewing history does not load the buff catalogue');
  await page.evaluate(() => {
    const pick = navigator.mediaDevices.getDisplayMedia;
    navigator.mediaDevices.getDisplayMedia = () => new Promise((resolve, reject) => {
      window.cancelPicker = () => {
        navigator.mediaDevices.getDisplayMedia = pick;
        reject(new DOMException('Cancelled', 'NotAllowedError'));
      };
    });
  });
  await startButton.click();
  assert.equal(await startButton.isDisabled(), true, 'only one chooser may be active');
  await page.evaluate(() => window.cancelPicker());
  await startButton.click();
  const stats = page.locator('[data-screen-stats]');
  // Frames go to the worker every 0.5 s of the page's (installed) clock.
  const until = async (pattern, what) => {
    for (let i = 0; i < 80; i++) {
      await page.clock.runFor(500);
      await page.waitForTimeout(150);
      if (pattern.test(await stats.innerText().catch(() => ''))) return;
    }
    throw new Error(`${what}: ${await stats.innerText().catch(() => '')}`);
  };
  await until(/Lv 75\s*59\.89%/, 'first reading');
  await until(/HP 1468\/2124/, 'HP from the status bar');
  await page.locator('[data-screen-record]').click();
  await page.locator('[data-screen-record]', { hasText: '停止录帧' }).waitFor();
  await page.evaluate(() => window.__showBar('b'));
  await until(/60\.64%/, 'the EXP went up');
  await page.locator('[data-screen-record]').click();
  await page.locator('[data-screen-saved]').waitFor();
  const frames = await page.evaluate(async () => {
    const files = [];
    for await (const dir of (await navigator.storage.getDirectory()).values()) {
      if (!dir.name.startsWith('grind-')) continue;
      for await (const handle of dir.values()) {
        const file = await handle.getFile();
        const img = await createImageBitmap(file);
        files.push([handle.name, img.width, img.height]);
        img.close();
      }
    }
    return files.sort();
  });
  assert.ok(frames.length > 0);
  frames.forEach(([name, w, h], i) => {
    assert.match(name, /^\d{8}_\d+\.png$/);
    assert.equal(Number(name.split('_')[0]), i);
    assert.deepEqual([w, h], [1600, 900]);
  });
  assert.equal(debugs.length, 0);
  // 上传画面: the frame shared now as PNG, the reader's state alongside.
  await page.locator('[data-screen-debug]').click();
  await page.locator('[data-screen-uploaded]').waitFor();
  assert.equal(debugs.length, 1);
  assert.deepEqual([...debugs[0].png.subarray(1, 4)].map((c) => String.fromCharCode(c)).join(''), 'PNG');
  assert.ok(debugs[0].meta.size?.[0] > 0 && debugs[0].meta.status?.exp_percent === 60.64, JSON.stringify(debugs[0].meta));
  // Hold a response for more than one 10 s reporting interval. It must
  // still be applied, and new reports must not pile up in the meantime.
  const gate = Promise.withResolvers();
  slowReply = gate;
  // Include that latency in the usual 70 s. Extending the run beyond
  // 90 s with a frozen EXP counter would correctly put it into idle.
  let started = -1;
  for (let i = 0; i < 14; i++) {
    await page.clock.runFor(5000);
    await page.waitForTimeout(250);
    if (started < 0 && slowIndex > 0) started = i;
    if (started >= 0 && i === started + 3) {
      gate.resolve();
      assert.equal(pushes.length, slowIndex, 'one report at a time');
      await panel.locator('[data-screen-map]', { hasText: '延迟报价' }).waitFor({ timeout: 5000 });
    }
  }
  assert.ok(started >= 0 && started + 3 < 14, 'exercised a delayed report');
  assert.ok(pushes.length >= 1, 'the open run was pushed');
  const pushed = pushes.at(-1)[0];
  assert.equal(pushed.level, 75);
  assert.equal(pushed.exp_percent, 60.64);
  assert.equal(pushed.exp, Math.round(0.0075 * 2693603), 'the gain between the two readings');
  assert.deepEqual(pushed.vitals, { hp: 1505, max_hp: 2124, mp: 915, max_mp: 1718 }, "the latest frame's HP and MP");
  assert.equal(await page.evaluate(() => window.__shared), 1);
  assert.equal(signatureRequests, 1, 'reopening the chooser uses the same catalogue');
  // Under 我的记录 the open run is a live card; on 蕉记 the panel above already shows it.
  await page.clock.runFor(10_000);
  assert.equal(await page.locator('.grind-live-card').count(), 0, 'not shown twice while recording');
  await page.locator('.grind-live-view').waitFor();  // the only open run: its live page is the default
  if (process.env.GRIND_SHOTS) await page.screenshot({ path: path.join(process.env.GRIND_SHOTS, 'screen-on.png') });
  assert.match(await panel.innerText(), /第2军营/, "the site's map");
  await page.getByRole('button', { name: '我的记录' }).click();
  const card = page.locator('.grind-live-card');
  await card.waitFor();
  assert.match(await card.innerText(), /蕉记/);
  assert.match(await card.innerText(), /Lv 75/);
  await page.getByRole('button', { name: '蕉记', exact: true }).click();
  await panel.waitFor();

  // 小组件: the client's overlay card in its own window, with pause and end.
  const [popup] = await Promise.all([page.waitForEvent('popup'), page.locator('[data-screen-widget]').click()]);
  await page.clock.runFor(500);
  const widget = popup.locator('.ov');
  await widget.waitFor();
  assert.equal(await popup.title(), '一根蕉·蕉记');
  assert.equal(await widget.locator('.ov-title b').innerText(), '一根蕉·蕉记');
  assert(await widget.locator('.ov-logo').evaluate(el => el.getBBox().width > 0 && el.getBoundingClientRect().width >= 12 && el.getBoundingClientRect().width < 32));
  const sound = widget.locator('[data-press="buff_sound"]');
  const original = await sound.getAttribute('aria-pressed');
  await sound.click();
  await page.clock.runFor(100);
  assert.notEqual(await sound.getAttribute('aria-pressed'), original);
  await sound.click();
  await page.clock.runFor(100);
  assert.equal(await sound.getAttribute('aria-pressed'), original);
  assert.match(await widget.innerText(), /第2军营/);
  assert.match(await widget.innerText(), /Lv\.75/);
  if (process.env.GRIND_SHOTS) await popup.screenshot({ path: path.join(process.env.GRIND_SHOTS, 'screen-widget.png') });
  await popup.locator('[data-press="pause"]').click();
  await page.clock.runFor(500);
  assert.match(await stats.innerText(), /已暂停/);
  await popup.locator('[data-press="pause"]').click();
  await page.clock.runFor(500);
  assert.doesNotMatch(await stats.innerText(), /已暂停/);

  // 结束 saves this run and starts the next one; the share and the widget stay open.
  await popup.locator('[data-press="end"]').click();
  await popup.locator('[data-press="end"]').click();
  for (let i = 0; i < 20 && !saved.length; i++) await page.waitForTimeout(100);
  assert.equal(saved.length, 1, 'ending saves the run');
  assert.equal(saved[0].status, 'ended');
  assert.ok(saved[0].active_seconds >= 60, String(saved[0].active_seconds));
  assert.equal(saved[0].exp, pushed.exp);
  assert.ok(!popup.isClosed(), 'ending keeps the widget');
  assert.equal(await page.locator('[data-screen-start]').count(), 0, 'ending keeps sharing');
  await page.locator('[data-screen-stop]').click();
  await page.locator('[data-screen-start]').waitFor();
  assert.ok(!popup.isClosed(), 'stopping the share keeps the widget');
  assert.equal(saved.length, 1, 'the next run, too short, is not kept');
  assert.equal(live.length, 0);

  // The live page (the client's live view) and the run page draw a run with EXP only.
  // As the site prices a screen run's pickups and potions (grind_runs::price_screen_run).
  live = [{ ...kept(pushed), live_at: Date.now() / 1000, mesos: 3000, item_value: 750, consume_cost: 9600, net: -5850, net_per_hour: -11700,
    loot: [{ t: Date.now() / 1000, kind: 'loot', item_id: 4000017, name: '骨盆', quantity: 3, unit: 250, basis: '市场', value: 750, priced: true, notable: false }],
    consumables: [{ item_id: 2000002, name: '白色药水', used: 30, cost: 9600, remaining: 316, per_hour: 60, minutes_left: null }] }];
  await page.goto(origin + `/grind/live/${pushed.id}?lang=zh`);
  await page.locator('.grind-live-view').waitFor();
  assert.match(await page.locator('.grind-page-run').innerText(), /分享实时链接/);
  assert.match(await page.locator('.grind-live-view').innerText(), /骨盆/);
  assert.match(await page.locator('.grind-live-view').innerText(), /白色药水/);
  if (process.env.GRIND_SHOTS) await page.screenshot({ path: path.join(process.env.GRIND_SHOTS, 'screen-live.png'), fullPage: true });
  live = [];
  await page.goto(origin + '/grind/run/1?lang=zh');
  await page.locator('.grind-page-run').waitFor();
  await page.waitForTimeout(300);
  if (process.env.GRIND_SHOTS) await page.screenshot({ path: path.join(process.env.GRIND_SHOTS, 'screen-run.png'), fullPage: true });

  // Signed out: the same reader works; the site only prices the run, which waits in the browser
  // and goes into the account after signing in.
  signedIn = false;
  const before = pushes.length;
  await page.goto(origin + '/grind?lang=zh');
  await page.evaluate(() => window.__showBar('a'));
  await page.locator('[data-screen-start]').click();
  assert.equal(await page.locator('[data-screen-guide]').count(), 0, 'the guide was seen');
  await until(/Lv 75\s*59\.89%/, 'signed-out reading');
  await page.evaluate(() => window.__showBar('b'));
  await until(/60\.64%/, 'signed-out gain');
  for (let i = 0; i < 14; i++) { await page.clock.runFor(5000); await page.waitForTimeout(250); }
  assert.ok(prices.length >= 1, 'priced while recording');
  assert.equal(pushes.length, before, 'nothing pushed to an account');
  await page.locator('[data-screen-stop]').click();
  const done = page.locator('[data-screen-done]');
  await done.waitFor();
  assert.match(await done.innerText(), /登录保存这一场/);
  if (process.env.GRIND_SHOTS) await page.screenshot({ path: path.join(process.env.GRIND_SHOTS, 'screen-signed-out.png') });
  assert.equal(saved.length, 1);
  assert.ok(await page.evaluate(() => localStorage.getItem('grind.screen.pending')));
  signedIn = true;
  await page.goto(origin + '/grind?lang=zh');
  await panel.waitFor();
  for (let i = 0; i < 20 && saved.length < 2; i++) await page.waitForTimeout(100);
  assert.equal(saved.length, 2, 'the signed-out run is saved after signing in');
  assert.equal(saved[1].status, 'ended');
  assert.equal(await page.evaluate(() => localStorage.getItem('grind.screen.pending')), null);
  assert.deepEqual(errors, []);
  console.log('grind-screen e2e: ok');
} finally {
  await browser.close();
  server.close();
}
