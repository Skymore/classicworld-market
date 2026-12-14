import { strict as assert } from 'node:assert';

// The worker must decode the same RGB pixels as drawing the visible frame.
// Include a resize, a cropped source, unused alpha bytes and a failed copy.
export async function testWorkerFrames(page) {
  const results = await page.evaluate(async () => {
    const module = new URL('/reader-worker.js', location.href).href;
    const wrapper = new Blob([
      'const copy = VideoFrame.prototype.copyTo;\n',
      'VideoFrame.prototype.copyTo = function (...args) {\n',
      '  postMessage({type:"copy", format:this.format});\n',
      '  if (this.timestamp === 600000) return Promise.reject(Error("unsupported"));\n',
      '  if (this.timestamp === 1000000) return copy.call(this, args[0]);\n',
      '  return copy.apply(this, args);\n',
      '};\n',
      'await import(' + JSON.stringify(module) + ');',
    ], { type: 'text/javascript' });
    const url = URL.createObjectURL(wrapper);
    const worker = new Worker(url, { type: 'module' });
    let controller, copied;
    const readable = new ReadableStream({ start(c) { controller = c; } });
    const receive = (type) => new Promise((resolve, reject) => {
      const timeout = setTimeout(() => reject(Error('No ' + type)), 10000);
      worker.onerror = e => reject(Error(e.message));
      worker.onmessage = ({data}) => {
        if (data.type === 'copy') { copied = data.format; return; }
        clearTimeout(timeout);
        if (data.type !== type) reject(Error(data.message || data.type));
        else resolve(data);
      };
    });
    const cases = [];
    try {
      await receive('ready');
      worker.postMessage({ type: 'track', readable, every: 100 }, [readable]);
      for (const [i, format] of ['RGBA', 'BGRA', 'RGBX', 'BGRX', 'BGRA', 'RGBA', 'BGRA', 'NV12', 'I420', 'I420', 'NV12'].entries()) {
        const width = 320 + i * 4, height = 180 + i * 2;
        const pixels = new Uint8Array(width * height * 4);
        for (let k = 0; k < pixels.length; k += 4) {
          pixels[k] = k & 255;
          pixels[k + 1] = (k >>> 7) & 255;
          pixels[k + 2] = (k >>> 9) & 255;
          pixels[k + 3] = format.endsWith('X') ? 0 : 255;
        }
        const yuv = format === 'NV12' || format === 'I420';
        const frame = new VideoFrame(pixels, {
          ...(yuv ? { colorSpace: { matrix: 'bt709', transfer: 'bt709', primaries: 'bt709', fullRange: i === 10 } } : {}),
          format, codedWidth: width, codedHeight: height, timestamp: (i + 1) * 100000,
          ...(i === 4 ? { displayWidth: width * 2, displayHeight: height * 2 } : {}),
          ...(i === 6 ? { visibleRect: { x: 4, y: 4, width: width-8, height: height-8 } } : {}),
        });
        const w = frame.displayWidth, h = frame.displayHeight;
        const g = new OffscreenCanvas(w, h).getContext('2d', { willReadFrequently: true });
        g.drawImage(frame, 0, 0);
        const expected = g.getImageData(0, 0, w, h).data;
        // X is padding, never transparency. Some canvas paths expose its
        // zero byte as alpha; check the original RGB with opaque alpha.
        if (format.endsWith('X')) {
          for (let k = 0; k < pixels.length; k += 4) {
            expected[k] = pixels[k + (format === 'BGRX' ? 2 : 0)];
            expected[k + 1] = pixels[k + 1];
            expected[k + 2] = pixels[k + (format === 'BGRX' ? 0 : 2)];
            expected[k + 3] = 255;
          }
        }
        copied = null;
        controller.enqueue(frame);
        const step = await receive('step');
        worker.postMessage({ type: 'snapshot' });
        const shot = await receive('snapshot');
        const bitmap = await createImageBitmap(shot.blob);
        g.clearRect(0, 0, w, h);
        g.drawImage(bitmap, 0, 0);
        const actual = g.getImageData(0, 0, w, h).data;
        cases.push({ format, copied, size: step.size, expected: [w, h], image: [bitmap.width, bitmap.height],
          mismatch: expected.findIndex((b, k) => b !== actual[k]) });
        bitmap.close();
        frame.close();
      }
      return cases;
    } finally {
      controller.close();
      worker.terminate();
      URL.revokeObjectURL(url);
    }
  });
  for (const [i, test] of results.entries()) {
    assert.equal(test.mismatch, -1, JSON.stringify(test));
    assert.deepEqual(test.size, test.expected);
    assert.deepEqual(test.image, test.expected);
    assert.equal(test.copied, i === 4 || i === 10 ? null : test.format, JSON.stringify(test));
  }
  console.log('PASS worker RGB/BGR, BT.709 NV12/I420, opaque padding, resize, fallback and crop');
}
