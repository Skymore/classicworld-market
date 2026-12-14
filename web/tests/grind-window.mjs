// A deterministic shared game window for the screen reader and the local recorder.
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const frames = fileURLToPath(new URL('../../server/crates/market-core/tests/data/status/', import.meta.url));
const gray = async (name) => [...await readFile(path.join(frames, name))];
// Lv 75 at 59.89% (1500x280: status bar and quickslot, HP 1468/2124) and 60.64% (1080x80: the bar only).
const bars = { a: { w: 1500, h: 280, x: 50, y: 620, g: await gray('n27-a.gray') }, b: { w: 1080, h: 80, x: 50, y: 820, g: await gray('n27-b.gray') } };

export async function installGameWindow(page) {
  await page.addInitScript(({ bars }) => {
    window.showDirectoryPicker = () => navigator.storage.getDirectory();
    // The "game window": a busy picture with the status bar strip at the bottom.
    const canvas = document.createElement('canvas');
    canvas.width = 1600; canvas.height = 900;
    const g = canvas.getContext('2d');
    const draw = (which) => {
      for (let y = 0; y < 600; y += 20) for (let x = 0; x < 1600; x += 20) {
        g.fillStyle = `hsl(${(x * 7 + y * 13) % 360} 60% ${30 + ((x + y) % 40)}%)`;
        g.fillRect(x, y, 20, 20);
      }
      g.fillStyle = '#202020'; g.fillRect(0, 600, 1600, 300);
      const b = bars[which], bar = g.createImageData(b.w, b.h);
      for (let i = 0; i < b.g.length; i++) { bar.data[i * 4] = bar.data[i * 4 + 1] = bar.data[i * 4 + 2] = b.g[i]; bar.data[i * 4 + 3] = 255; }
      g.putImageData(bar, b.x, b.y);
    };
    draw('a');
    window.__showBar = draw;
    // No Picture-in-Picture in the test browser: the widget opens as a popup.
    delete window.documentPictureInPicture;
    window.__shared = 0;
    // A stream of a canvas made at the call (one made by an init script crashes headless Edge), copying the picture.
    navigator.mediaDevices.getDisplayMedia = async () => {
      window.__shared++;
      const shown = document.createElement('canvas');
      shown.width = canvas.width; shown.height = canvas.height;
      const copy = () => shown.getContext('2d').drawImage(canvas, 0, 0);
      copy();
      setInterval(copy, 100);
      return shown.captureStream(5);
    };
  }, { bars });
}
