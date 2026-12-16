// Exercise the shipped React entry and native.js host binding without opening a game or a real account.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_MODULE || 'playwright');
const root = fileURLToPath(new URL('../..', import.meta.url));
const origin = 'http://127.0.0.1:17871';
const browser = await chromium.launch({channel: process.env.PLAYWRIGHT_CHANNEL || undefined});
try {
  for (const internal of [false, true]) {
    const page = await browser.newPage({locale:'zh-CN',viewport:{width:880,height:740}});
    page.setDefaultTimeout(8000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.route('**/*', async route => {
      const url = new URL(route.request().url());
      if (url.origin !== origin) return route.abort();
      if (url.pathname === '/') {
        const html = await readFile(path.join(root,'desktop_ui/index.html'),'utf8');
        const script = '<script src="/native.js"' + (internal ? ' data-internal="1"' : '') + '></script>';
        return route.fulfill({contentType:'text/html',body:html.replace('</head>',script+'</head>')});
      }
      if (url.pathname === '/native.js') return route.fulfill({path:path.join(root,'client-rust/desktop/src/native.js')});
      if (url.pathname.startsWith('/assets/')) return route.fulfill({path:path.join(root,'desktop_ui',url.pathname)});
      return route.fulfill({contentType:'text/html',body:'<html></html>'});
    });
    await page.addInitScript(() => {
      const state = { version:'0.8.44',phase:'idle',mode:'manual',capture:'capturing',can_stop:true,
        updates:'',theme:'light',language:'zh',upload:'ready',windows:[],activities:[] };
      let receive;
      window.sent = [];
      window.scanStatus = () => {
        Object.assign(state, {phase:'scanning',mode:'scan',capture:'waiting',can_stop:false,
          windows:[{id:7,title:'MapleStory',pid:77}],selected:7,scan_status:'请切换到游戏 · 3 秒后开始'});
        window.pushState('queued');
      };
      window.pushState = updates => {
        state.updates=updates;
        state.update_version='v0.8.45';
        receive({data:{state:structuredClone(state)}});
      };
      window.chrome.webview = {
        addEventListener: (_, cb) => { receive=cb; },
        postMessage: m => {
          window.sent.push(m);
          if (m.method==='mounted') return;
          if (['check_updates','update'].includes(m.name)) state.updates = state.updates==='ready_to_update' ? 'queued' : 'checking';
          if (['check_updates','update'].includes(m.name)) window.pushState(state.updates);
          const result=m.method==='workspace' ? {linked:false,url:location.origin+'/watch'} : structuredClone(state);
          queueMicrotask(()=>receive({data:{id:m.id,data:result}}));
        }
      };
    });
    await page.goto(origin);
    const footer=page.locator('.app-footer');
    await footer.getByText(/0\.8\.44/).waitFor();
    assert.equal(await footer.locator('.diagnostic-tools').filter({hasText:'远程调试'}).count(),Number(internal));
    await page.locator('.app-header').click({button:'right',position:{x:6,y:6}});
    await page.keyboard.press('F1');
    const sent=()=>page.evaluate(()=>window.sent.map(m=>m.method==='command'?m.name:m.method));
    assert.equal((await sent()).filter(m=>m==='tools').length,internal?2:0);
    if (!internal) {
      await footer.getByText('正在检查更新…').waitFor();
      await page.evaluate(()=>window.pushState('checked'));
      await footer.getByRole('button',{name:'已是最新版'}).click();
      await page.evaluate(()=>window.pushState('ready_to_update'));
      await footer.getByRole('button',{name:'更新到 v0.8.45'}).click();
      await footer.getByText('任务结束后更新 · 取消').waitFor();
      assert(!(await sent()).includes('stop'));
      assert.deepEqual((await sent()).filter(x=>x.includes('update')),['check_updates','update','update']);
      await page.evaluate(()=>window.scanStatus());
      await page.getByText('扫描采集',{exact:true}).first().click();
      await page.locator('.scan-note').filter({hasText:'3 秒后开始'}).waitFor();
      assert.equal(await page.getByText(/秒后开始/).count(),1);
      assert.deepEqual(errors,[]);
    }
    console.log(internal ? 'PASS internal menu and diagnostics' : 'PASS public footer, F1, hidden tools, update while capturing');
    await page.close();
  }
} finally { await browser.close(); }
