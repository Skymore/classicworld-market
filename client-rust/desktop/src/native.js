// Same Promise interface used by the packaged React client. Only the
// top-level local document receives a bridge. No shell or generic file API.
(() => {
  if (window.top !== window || location.origin !== 'https://onebanana.invalid') return;
  const test = !!document.currentScript.dataset.test;
  const overlay = location.pathname === '/overlay.html';
  const pending = new Map();
  let seq = 0;
  const send = (method, name, value) => new Promise((resolve, reject) => {
    const id = ++seq;
    pending.set(id, { resolve, reject });
    window.chrome.webview.postMessage({ id, method, name, value });
  });
  window.chrome.webview.addEventListener('message', ({ data }) => {
    if (data.state) {
      window.dispatchEvent(new CustomEvent('scanner-state', {detail: data.state}));
      return;
    }
    const p = pending.get(data.id);
    if (!p) return;
    pending.delete(data.id);
    if (data.error) p.reject(new Error(data.error));
    else p.resolve(data.data);
  });
  const methods = overlay ? ['state','fit','scale','command','toggle','update','regions'] : ['ready','command','workspace','grind'];
  const api = {};
  for (const method of methods) api[method] = (name, value) =>
    typeof name === 'string' ? send(method, name, value) : send(method, '', name);
  window.pywebview = {api};
  const tools = () => send('tools');
  document.addEventListener('contextmenu', e => {
    if (!overlay && e.target.closest('.app-header,.app-footer')) { e.preventDefault(); tools(); }
  });
  document.addEventListener('keydown', e => {
    if (e.key === 'F1' && !overlay) { e.preventDefault(); tools(); }
  });
  document.addEventListener('mousedown', e => {
    if (e.button === 0 && !e.target.closest('button,input,select,[data-press]') &&
       (overlay || e.target.closest('.pywebview-drag-region'))) send('drag');
  });
  document.addEventListener('DOMContentLoaded', () => {
    document.title = 'OneBanana';
    let mounted = false;
    const observer = new MutationObserver(() => {
      if (!mounted && !overlay && document.querySelector('.scan-panel') &&
          document.querySelector('.window-close:not([disabled])')) {
        mounted = true;
        window.chrome.webview.postMessage({method:'mounted'});
      }
      for (const title of document.querySelectorAll('.ov-title > b')) {
        if (title.textContent === '一根蕉·蕉记') title.textContent = 'OneBanana';
      }
      const brand = document.querySelector('.app-brand strong')?.firstChild;
      const note = document.querySelector('.manual-mode p');
      if (note?.lastChild?.nodeType === 3 && note.lastChild.data.includes('自动采集并上传')) note.lastChild.data = '报价采集到本机，按 F1 确认上传。';
      const route = document.querySelector('.scan-actions .action-note');
      if (route?.textContent.includes('自动领取洞号')) route.textContent = '按本机进度依次扫描各洞';
      if (brand?.nodeType === 3 && brand.data !== 'OneBanana') brand.data = 'OneBanana';
    });
    observer.observe(document.body, {childList: true, subtree: true, characterData: true});
    if (!test) return;
    let step = 0;
    const shots = new Set();
    function snapshot(name) {
      if (shots.has(name)) return false;
      shots.add(name);
      window.chrome.webview.postMessage({method:'snapshot',name});
      return true;
    }
    const probes = new Set();
    window.addEventListener('message', e => {
      if (e.origin === 'http://127.0.0.1:17872' && e.data?.probe) probes.add(e.data.probe);
    });
    function done(name) {
      clearInterval(timer); clearTimeout(expire);
      window.chrome.webview.postMessage({method:'tested',name});
    }
    const timer = setInterval(() => {
      if (overlay) {
        if (document.querySelector('#root > *')) done('ok');
        return;
      }
      const tabs = document.querySelectorAll('.app-tabs button');
      if (tabs.length !== 9 || !document.querySelector('.app-footer') || document.querySelector('.window-close').disabled) return;
      if (step === 0 && document.querySelector('.scan-panel')) { if (snapshot('scan')) return; tabs[6].click(); step++; }
      else if (step === 1 && document.querySelectorAll('.grind-tabs button').length === 5) {
        document.querySelectorAll('.grind-tabs button')[4].click(); step++;
      } else if (step === 2 && document.querySelector('.grind-page input, .grind-page select')) {
        if (snapshot('settings')) return;
        document.querySelectorAll('.grind-tabs button')[1].click(); step++;
      } else if (step === 3 && document.querySelector('.grind-tabs button:nth-child(2)[aria-pressed=true]')) {
        tabs[4].click(); step++;
      } else if (step === 4 && document.querySelector('.scan-panel')) { tabs[7].click(); step++; }
      else if (step === 5 && probes.has('sweep')) { tabs[8].click(); step++; }
      else if (step === 6 && probes.has('account')) done('ok');
    }, 100);
    window.addEventListener('error', e => done(String(e.message).slice(0,120)));
    const expire=setTimeout(() => done('timeout ' + step + ' ' + document.querySelectorAll('#root *').length), 10000);
  });
})();
