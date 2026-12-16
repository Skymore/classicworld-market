// Same Promise interface used by the packaged React client. Only the
// top-level local document receives a bridge. No shell or generic file API.
(() => {
  if (window.top !== window || location.origin !== 'http://127.0.0.1:17871') return;
  const test = document.currentScript.dataset.test;
  const overlay = location.pathname === '/overlay.html';
  const pending = new Map();
  let seq = 0;
  const send = (method, name, value) => new Promise((resolve, reject) => {
    const id = ++seq;
    pending.set(id, { resolve, reject });
    window.chrome.webview.postMessage({ id, method, name, value });
  });
  window.chrome.webview.addEventListener('message', ({ data }) => {
    if (overlay && ['pause','end','buff_sound','update'].includes(data.press)) {
      window.__overlayPress?.(data.press);
      return;
    }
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
  const internalTools = document.currentScript.dataset.internal === '1';
  window.pywebview = {api, internalTools};
  if (internalTools) {
    document.addEventListener('contextmenu', e => {
      if (!overlay && e.target.closest('.app-header,.app-footer')) { e.preventDefault(); send('tools'); }
    });
  }
  document.addEventListener('keydown', e => {
    if (e.key !== 'F1' || overlay) return;
    e.preventDefault();
    if (e.repeat) return;
    if (internalTools) send('tools');
    else api.command('check_updates');
  });
  document.addEventListener('mousedown', e => {
    if (e.button === 0 && !e.target.closest('button,input,select,[data-press]') &&
       (overlay || e.target.closest('.pywebview-drag-region'))) send('drag');
  });
  document.addEventListener('DOMContentLoaded', () => {
    document.title = 'OneBanana';
    let mounted = false;
    const fitted = new WeakSet();
    const fit = new ResizeObserver(entries => {
      for (const {target: frame} of entries) {
        const box = frame.parentElement;
        if (!box || !box.clientWidth || !frame.offsetHeight) continue;
        const scale = Math.min(1, (box.clientWidth - 18) / frame.offsetWidth, (box.clientHeight - 18) / frame.offsetHeight);
        frame.style.setProperty('--preview-scale', String(scale));
      }
    });
    const observer = new MutationObserver(() => {
      if (!overlay) for (const frame of document.querySelectorAll('.grind-preview:not(.wide)>span')) {
        if (!fitted.has(frame)) { fitted.add(frame); fit.observe(frame); }
      }
      if (!mounted && !overlay && document.querySelector('.scan-panel') &&
          document.querySelector('.window-close:not([disabled])')) {
        mounted = true;
        window.chrome.webview.postMessage({method:'mounted'});
      }
      for (const title of document.querySelectorAll('.ov-title > b')) {
        if (title.textContent === '一根蕉·蕉记') title.textContent = 'OneBanana';
      }
      const brand = document.querySelector('.app-brand strong')?.firstChild;
      if (brand?.nodeType === 3 && brand.data !== 'OneBanana') brand.data = 'OneBanana';
    });
    observer.observe(document.body, {childList: true, subtree: true, characterData: true});
    if (!test) return;
    let step = 0;
    const shots = new Set();
    let capturing = '';
    window.chrome.webview.addEventListener('message', ({data}) => {
      if (capturing && data.captured === capturing) { shots.add(capturing); capturing = ''; }
    });
    function snapshot(name) {
      if (shots.has(name)) return false;
      if (!capturing) {
        capturing = name;
        setTimeout(() => window.chrome.webview.postMessage({method:'snapshot',name}), 350);
      }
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
    let selected = 0, ready = 0;
    const pages = [['home',0],['dex',1],['watch',2],['tools',3],['selling',5],['board',6,2],['all',6,3]];
    const timer = setInterval(() => {
      if (overlay) {
        if (document.querySelector('#root > *')) done('ok');
        return;
      }
      const tabs = document.querySelectorAll('.app-tabs button');
      if (tabs.length !== 9 || !document.querySelector('.app-footer') || document.querySelector('.window-close').disabled) return;
      const close = document.querySelector('.window-close');
      if (close && close.getBoundingClientRect().right > innerWidth + 1) return done('header overflow');
      if (test === 'public') {
        if (step === pages.length) return done('ok');
        const [name, idx, sub] = pages[step];
        if (!selected) { tabs[idx].click(); selected = 1; return; }
        if (selected === 1 && sub) {
          const target = document.querySelectorAll('.grind-tabs button')[sub];
          if (!target) return;
          target.click(); selected = 2; return;
        }
        const prefix = name === 'watch' ? 'http://127.0.0.1:17872/watch' : 'https://mxd.ruit.me/';
        const frame = [...document.querySelectorAll('iframe')].find(f => f.offsetWidth && f.src.startsWith(prefix));
        if (!frame) return;
        if (!ready) ready = performance.now() + 3900;
        if (performance.now() > ready && !snapshot(name)) { step++; selected = ready = 0; }
        return;
      }
      if (step === 0 && document.querySelector('.scan-panel')) { if (snapshot('scan')) return; tabs[6].click(); step++; }
      else if (step === 1 && document.querySelectorAll('.grind-tabs button').length === 5) {
        if (!document.querySelector('.grind-tiles') || !document.querySelector('.party-metrics') || snapshot('live')) return;
        const live = document.querySelector('.grind-body');
        if ([...live.querySelectorAll('img[src*="grind-icons/"]')].some(i => i.complete && !i.naturalWidth))
          return done('missing offline icon');
        if (live.scrollWidth > live.clientWidth + 1) return done('live overflow ' + (live.scrollWidth - live.clientWidth));
        document.querySelectorAll('.grind-tabs button')[4].click(); step++;
      } else if (step === 2 && document.querySelector('.grind-page input, .grind-page select')) {
        if (snapshot('settings')) return;
        document.querySelectorAll('.grind-tabs button')[1].click(); step++;
      } else if (step === 3 && document.querySelector('.grind-tabs button:nth-child(2)[aria-pressed=true]')) {
        const run = document.querySelector('.grind-history-panel button.gh-row');
        if (!run || snapshot('history')) return;
        run.click(); step = 31;
      } else if (step === 31 && document.querySelector('.grind-run-page .grind-back')) {
        if (snapshot('run')) return;
        tabs[4].click(); step = 4;
      } else if (step === 4 && document.querySelector('.scan-panel')) { tabs[7].click(); step++; }
      else if (step === 5 && probes.has('sweep')) { if (snapshot('sweep')) return; tabs[8].click(); step++; }
      else if (step === 6 && probes.has('account') && probes.has('watch')) { if (!snapshot('account')) done('ok'); }
    }, 100);
    window.addEventListener('error', e => done(String(e.message).slice(0,120)));
    const expire=setTimeout(() => done('timeout ' + step + ' ' + document.querySelectorAll('#root *').length), test === 'public' ? 42000 : 12500);
  });
})();
