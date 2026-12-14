// 网页读屏's buffs: the tray shows whole minutes (a minute or more left) or seconds, per icon
// with a lasting id (server/crates/market-core/src/reader/buffs.rs). Here each buff's seconds left
// and its full length are worked out:
// - minutes m show while m*60 <= left < (m+1)*60; when they tick down to m the buff has exactly
//   (m+1)*60 left, so from then on the seconds are known, not guessed;
// - a buff that shows up during the run, or comes back with more time than it had (cast again),
//   starts a cast: its length is what it had then, made exact at its first minute tick;
// - one that leaves the tray for a while (a map's loading screen, the tray misread) and comes
//   back with no more time than it had is the same cast, counting on;
// - frames where the tray was not read at all (no status bar) change nothing.
// A reading counts once it is read twice in a row (a frame that misreads changes nothing).

export type BuffRead = { id: number; minutes?: number; seconds?: number; icon?: string };

export type BuffView = {
  id: number;
  /** The picture as a data: URL. */
  icon: string | null;
  /** Seconds left and the cast's full length (null while unknown). */
  left: number;
  total: number | null;
  /** 0..1 of the cast left, when the length is known. */
  share: number | null;
  /** Under the warning line. */
  warn: boolean;
};

/** Out of the tray this long: not shown. */
const GONE_S = 2;
/** Kept this long out of the tray, to go on with the same cast if it comes back (the reader
 * keeps a picture's id for 30 s). */
const KEEP_S = 35;
/** More than this many seconds above what it had: cast again. */
const RECAST_S = 20;
/** Minutes not read again for this long: the tray shows seconds now (unread), or nothing. */
const STALE_S = 1;

type State = {
  id: number;
  seen: number;
  /** The last reading in seconds-left form, its kind, when it was first read and last read. */
  value: { kind: "m" | "s"; n: number; at: number; last: number } | null;
  pending: { kind: "m" | "s"; n: number } | null;
  /** A minute tick: the minutes it ticked to and when. */
  tick: { m: number; at: number } | null;
  /** When the cast began (null: it was on before the run started) and its length. */
  cast: number | null;
  total: number | null;
  left: number;
  warned: boolean;
};

function rgbaUrl(base64: string): string | null {
  try {
    const bytes = Uint8ClampedArray.from(atob(base64), (c) => c.charCodeAt(0));
    const side = Math.round(Math.sqrt(bytes.length / 4));
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = side;
    canvas.getContext("2d")!.putImageData(new ImageData(bytes, side, side), 0, 0);
    return canvas.toDataURL();
  } catch {
    return null;
  }
}

export class BuffBoard {
  private buffs = new Map<number, State>();
  /** Pictures by id, kept as long as the board: the reader sends one when an id is new or back. */
  private icons = new Map<number, string>();
  private started: number | null = null;
  private now = 0;
  // All icons have the same spoken phrase. Group nearby expiries, including
  // an icon reacquired under a different id.
  private lastVoice = -Infinity;
  /** Called once per cast when a buff falls under the warning line. */
  onWarn: ((buff: BuffView) => void) | null = null;

  private warnSeconds: () => number;
  private icon: (b64: string) => string | null;
  constructor(warnSeconds: () => number, icon: (b64: string) => string | null = rgbaUrl) {
    this.warnSeconds = warnSeconds;
    this.icon = icon;
  }

  /** One frame's tray at wall time `now` (seconds); null when the tray was not read. */
  push(reads: BuffRead[] | null | undefined, now: number, fighting = true) {
    this.now = now;
    if (reads === null) {
      // Not read: those on stay on (counting down) until they would have run out.
      for (const b of this.buffs.values()) if (now - b.seen <= GONE_S && (!b.value || b.left > 0)) b.seen = now;
    }
    const first = this.started === null;
    this.started ??= now;
    for (const r of reads || []) {
      let b = this.buffs.get(r.id);
      if (!b) {
        b = { id: r.id, seen: now, value: null, pending: null, tick: null, cast: first ? null : now, total: null, left: 0, warned: false };
        this.buffs.set(r.id, b);
      }
      if (r.icon && !this.icons.has(r.id)) {
        const url = this.icon(r.icon);
        if (url) this.icons.set(r.id, url);
      }
      b.seen = now;
      const read = r.seconds != null ? { kind: "s" as const, n: r.seconds } : r.minutes != null ? { kind: "m" as const, n: r.minutes } : null;
      if (!read) { b.pending = null; continue; }
      const same = (a: { kind: string; n: number } | null) => !!a && a.kind === read.kind && a.n === read.n;
      if (same(b.value)) { b.value!.last = now; b.pending = null; continue; }
      if (!same(b.pending)) { b.pending = read; continue; }
      b.pending = null;
      const before = b.value;
      b.value = { ...read, at: now, last: now };
      if (read.kind === "m" && before?.kind === "m" && before.n === read.n + 1) b.tick = { m: read.n, at: now };
      const left = this.estimate(b, now);
      // Back with more time than it had: cast again.
      if (before && left > b.left + RECAST_S) {
        b.cast = now;
        b.total = null;
        b.warned = false;
      }
      b.left = left;
      if (b.cast !== null && b.total === null) b.total = left;
    }
    for (const [id, b] of this.buffs) {
      if (now - b.seen > KEEP_S) { this.buffs.delete(id); continue; }
      if (!b.value) continue;
      b.left = this.estimate(b, now);
      // The length, exact once a minute tick shows when it had a whole number of minutes left.
      if (b.cast !== null && b.tick && b.tick.at >= b.cast) b.total = (b.tick.m + 1) * 60 + (b.tick.at - b.cast);
      else if (b.cast === null) b.total = Math.max(b.total ?? 0, b.left);
      if (now - b.seen > GONE_S) continue;
      const view = this.view(b);
      // A hidden tray can keep counting down visually, but cannot trigger
      // speech. Require a current icon and a timer backed by seconds or a tick.
      if (view.warn && !b.warned && fighting && reads?.some(r => r.id === id)
          && (b.value.kind === "s" || (b.tick && b.tick.at >= b.value.at))) {
        b.warned = true;
        if (now - this.lastVoice >= 10) {
          this.lastVoice = now;
          this.onWarn?.(view);
        }
      }
    }
  }

  private estimate(b: State, now: number) {
    const v = b.value!;
    if (v.kind === "s") return Math.max(0, v.n - (now - v.at));
    const lo = v.n * 60, hi = lo + 60;
    // From its tick at this minute, or else from the middle of the minute.
    const left = b.tick && b.tick.m === v.n && b.tick.at >= v.at ? hi - (now - b.tick.at) : lo + 30 - (now - v.at);
    // Still showing these minutes: at least that many. No longer read (the seconds under a
    // minute were not read, or it is out of the tray): it counts on down.
    return now - v.last > STALE_S ? Math.max(0, left) : Math.max(lo, left);
  }

  private view(b: State): BuffView {
    const total = b.total && b.total > 0 ? b.total : null;
    return {
      id: b.id, icon: this.icons.get(b.id) ?? null, left: b.left, total,
      share: total ? Math.min(1, Math.max(0, b.left / total)) : null,
      warn: !!b.value && b.left > 0 && b.left <= this.warnSeconds(),
    };
  }

  /** The buffs in the tray now, in the order first seen. */
  list(): BuffView[] {
    return [...this.buffs.values()].filter((b) => b.value && this.now - b.seen <= GONE_S).map((b) => this.view(b));
  }
}

/** "3:05" or "42s". */
export const buffClock = (seconds: number) =>
  seconds >= 60 ? `${Math.floor(seconds / 60)}:${String(Math.floor(seconds % 60)).padStart(2, "0")}` : `${Math.ceil(seconds)}s`;
