import catalogue from "./buff-signatures.ts";

export type BuffIdentity = Omit<(typeof catalogue)[number], "pixels"> & { ambiguous?: boolean };

const decode = (s: string) => Uint8Array.from(atob(s), c => c.charCodeAt(0));
let templates: { info: BuffIdentity; bytes: Uint8Array }[] | undefined;

// Correlate only opaque pixels of the reference. Ignore both timer overlays.
// Subtracting the mean and normalizing contrast survives the final-minute dim.
function similarity(image: Uint8Array, bytes: Uint8Array, seconds: boolean, dx = 0, dy = 0) {
  let index = 0, n = 0, a = 0, b = 0, aa = 0, bb = 0, ab = 0;
  for (let y = 1; y < 30; y += 2) for (let x = 1; x < 30; x += 2) {
    if (x < 13 && y >= 15) continue;
    const ref = index;
    index += 4;
    if (x+dx >= 30 || y+dy >= 30 || bytes[ref + 3] < 230 || (seconds && y >= 5 && y < 24 && x >= 5 && x < 25)) continue;
    for (let k = 0; k < 3; k++) {
      const u = image[(30*(y+dy) + x + dx)*4 + k], v = bytes[ref + k];
      n++; a += u; b += v; aa += u*u; bb += v*v; ab += u*v;
    }
  }
  if (n < 45) return 0;
  return (ab*n - a*b) / Math.max(1, Math.sqrt((aa*n - a*a)*(bb*n - b*b)));
}

export function identifyBuff(icon: string, seconds: boolean, known: number[]) {
  if (icon.length !== 4800) return;
  const image = decode(icon);
  templates ??= catalogue.map(({pixels, ...info}) => ({info, bytes: decode(pixels)}));
  const ranked = templates.map(t => {
    let score = similarity(image, t.bytes, seconds);
    // Inventory sprites use trimmed cells, with a one-pixel origin ambiguity.
    if (t.info.source < 0) for (const x of [-1,0,1]) for (const y of [-1,0,1]) {
      score = Math.max(score, similarity(image, t.bytes, seconds, x, y));
    }
    return {...t.info, score};
  })
    .filter(c => c.score >= 0.7).sort((a,b) => b.score - a.score);
  const best = ranked[0];
  if (!best || best.score < 0.8) return;
  const tied = ranked.filter(c => best.score - c.score < 0.035);
  if (tied.length === 1) return best;
  // Multiple jobs share exactly the same artwork. Use independent skills
  // in the same job branch if available, never break a tie by catalogue order.
  const branch = tied.filter(c => c.source > 0 && known.some(s => s > 0 && Math.floor(s/10000) === Math.floor(c.source/10000)));
  if (branch.length === 1) return branch[0];
  if (tied.every(c => c.proc)) return {...best, zh: "终极攻击", en: "Final Attack", ambiguous: true};
  if (tied.every(c => c.zh === best.zh && c.proc === best.proc && c.source > 0)) return best;
}
