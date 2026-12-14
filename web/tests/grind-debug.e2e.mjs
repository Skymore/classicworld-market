// Exercise the local-only recorder, including the worker's dynamic imports and PNG drain.
// Run from the repo root with PYTHON pointing at Python 3.
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createInterface } from 'node:readline';
import { installGameWindow } from './grind-window.mjs';
import { testWorkerFrames } from './grind-worker-frames.mjs';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_MODULE || 'playwright');

const server = spawn(process.env.PYTHON || 'python', ['-u', '-c',
  'from tools.grind_debug import Handler, ThreadingHTTPServer; ' +
  's = ThreadingHTTPServer(("127.0.0.1", 0), Handler); print(s.server_port); s.serve_forever()'
], { stdio: ['ignore', 'pipe', 'inherit'], windowsHide: true });
let browser;
try {
  const [port] = await Promise.race([
    once(createInterface({ input: server.stdout }), 'line'),
    once(server, 'exit').then(() => { throw Error('Local server failed'); }),
  ]);
  browser = await chromium.launch({ channel: process.env.PLAYWRIGHT_CHANNEL || 'chrome' });
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('response', (response) => {
    if (!response.ok() && !response.url().endsWith('/favicon.ico')) errors.push(response.url());
  });
  await installGameWindow(page);
  await page.goto('http://127.0.0.1:' + port);
  await testWorkerFrames(page);
  await page.click('#folder');
  await page.click('#start');
  await page.waitForFunction(() => document.querySelector('#stats').textContent.includes('59.89%'), null, { timeout: 10000 });
  await page.waitForTimeout(600);
  await page.click('#stop');
  await page.waitForFunction(() => document.querySelector('#status').textContent.includes('已完成'), null, { timeout: 10000 });
  const count = await page.evaluate(async () => {
    const root = await navigator.storage.getDirectory();
    let count = 0;
    for await (const folder of root.values()) {
      for await (const file of folder.values()) {
        if (!file.name.endsWith('.png')) throw Error('Expected PNG');
        const bitmap = await createImageBitmap(await file.getFile());
        if (bitmap.width !== 1600 || bitmap.height !== 900) throw Error('Bad PNG size');
        bitmap.close();
        count++;
      }
    }
    return count;
  });
  assert.match(await page.textContent('#stats'), /Lv\.75/);
  assert.ok(count >= 2);
  assert.ok((await page.textContent('#status')).includes('已保存 ' + count + ' 帧'));
  assert.deepEqual(errors, []);
  console.log('PASS local recording, Lv75 59.89%, decoded PNG files', count);
} finally {
  await browser?.close();
  server.kill();
}
