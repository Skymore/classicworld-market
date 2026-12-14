import { identifyBuff, type BuffIdentity } from "./identify-buff.ts";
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
  identity?: BuffIdentity;
  cast: number | null;
  approximate: boolean;
  visible: boolean;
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
  identity?: BuffIdentity;
  id: number;
  seen: number;
  /** The last reading in seconds-left form, its kind, when it was first read and last read. */
  value: { kind: "m" | "s"; n: number; at: number; last: number } | null;
  pending: { kind: "m" | "s"; n: number; at: number } | null;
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
  private observed = false;
  private learned = new Map<number, number>();
  // All icons have the same spoken phrase. Group nearby expiries, including
  // an icon reacquired under a different id.
  private lastVoice = -Infinity;
  /** A confirmed Final Attack also proves combat before the first kill. */
  onAttack: ((at: number) => void) | null = null;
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
    this.observed = reads != null;
    if (reads === null) {
      // Not read: those on stay on (counting down) until they would have run out.
      for (const b of this.buffs.values()) if (now - b.seen <= GONE_S && (!b.value || b.left > 0)) b.seen = now;
    }
    const first = this.started === null;
    if (reads !== null) this.started ??= now;
    for (const r of reads || []) {
      let b = this.buffs.get(r.id);
      const identity = r.icon
        ? identifyBuff(r.icon, r.seconds != null, [...this.buffs.values()].flatMap(v => v.identity ? [v.identity.source] : []))
        : undefined;
      // The tracker compares icon borders and may recycle an id for a
      // different bottle after a gap. A fresh picture supersedes cached
      // identity, countdown and artwork together.
      if (b?.identity && r.icon && (
          (identity && identity.source !== b.identity.source && !identity.ambiguous) ||
          (!identity && b.identity.source < 0 && now - b.seen > GONE_S))) {
        this.buffs.delete(r.id);
        this.icons.delete(r.id);
        b = undefined;
      }
      // A tracker id can change across a loading screen or a blinking icon.
      if (!b && identity) {
        const prior = [...this.buffs.values()].find(v => v.identity?.source === identity.source
          && !reads?.some(x => x.id === v.id));
        if (prior) {
          this.buffs.delete(prior.id);
          this.icons.delete(prior.id);
          b = prior;
          b.id = r.id;
          this.buffs.set(r.id, b);
        }
      }
      if (!b) {
        b = { id: r.id, seen: now, value: null, pending: null, tick: null, cast: first ? null : now, total: null, left: 0, warned: false };
        this.buffs.set(r.id, b);
      }
      b.identity ??= identity;
      if (r.icon && !this.icons.has(r.id)) {
        const url = this.icon(r.icon);
        if (url) this.icons.set(r.id, url);
      }
      // A proc refresh while active changes its deadline, not its activation.
      // A genuine gap in a readable tray starts a new activation.
      if (b.identity?.proc && now - b.seen > 0.5) {
        b.cast = now;
        b.value = b.tick = b.pending = null;
        b.total = null;
      }
      b.seen = now;
      const read = r.seconds != null ? { kind: "s" as const, n: r.seconds } : r.minutes != null ? { kind: "m" as const, n: r.minutes } : null;
      if (!read) { b.pending = null; continue; }
      const same = (a: { kind: string; n: number } | null) => !!a && a.kind === read.kind && a.n === read.n;
      if (same(b.value)) {
        // A proc can refresh faster than its seconds digit changes.
        if (b.identity?.proc && read.kind === "s" && now - b.value!.at > 1) b.value!.at = now;
        b.value!.last = now;
        b.pending = null;
        continue;
      }
      if (!same(b.pending) || now - b.pending!.at > 1) { b.pending = {...read, at: now}; continue; }
      const at = b.pending!.at;
      b.pending = null;
      const before = b.value;
      const oldLeft = before ? this.estimate(b, at) : 0;
      const continuous = before && at - before.last < 1;
      // OCR can lose the tens digit for a whole second. Such a reading
      // cannot make time pass faster than the clock, even across many frames.
      if (before && read.kind === "s" && oldLeft > read.n + 2 && (b.tick || before.kind === "s")) continue;
      // Reject impossible early minute transitions after synchronization.
      if (before?.kind === "m" && read.kind === "m" && read.n < before.n && b.tick &&
          oldLeft > (read.n + 1) * 60 + 2) continue;
      const recast = before && (read.kind === "m"
        ? before.kind === "s" || read.n > before.n || oldLeft < read.n * 60 - RECAST_S
        : read.n > oldLeft + RECAST_S);
      if (b.identity?.proc && b.cast !== null && (!before || (read.kind === "s" && read.n > oldLeft + 2))) {
        this.onAttack?.(at);
      }
      if (recast && !b.identity?.proc) {
        b.cast = at;
        b.total = b.tick = null;
        b.warned = false;
      }
      // Timestamp the first frame of a confirmed change, not the later confirmation.
      b.value = { ...read, at, last: now };
      if (!recast && continuous && read.kind === "m" && before.kind === "m" && before.n === read.n + 1) {
        b.tick = { m: read.n, at };
        if (b.cast !== null) {
          b.total = Math.round((read.n + 1) * 60 + at - b.cast);
          if (b.identity) this.learned.set(b.identity.source, b.total);
        }
      }
      if (b.cast !== null && b.total === null) {
        const learned = b.identity && (b.identity.duration ?? this.learned.get(b.identity.source));
        const min = read.n * 60;
        b.total = read.kind === "s" ? read.n + 1
          : learned && learned >= min && learned <= min + 60 ? learned : min + (b.identity ? 60 : 30);
      }
    }
    for (const [id, b] of this.buffs) {
      if (now !== b.seen || !this.observed) b.pending = null;
      if (now - b.seen > KEEP_S) { this.buffs.delete(id); this.icons.delete(id); continue; }
      if (!b.value) continue;
      b.left = this.estimate(b, now);
      // The length, exact once a minute tick shows when it had a whole number of minutes left.
      if (b.cast === null) b.total = Math.max(b.total ?? 0, b.left);
      if (now - b.seen > GONE_S) continue;
      const view = this.view(b);
      // A hidden tray can keep counting down visually, but cannot trigger
      // speech. Require a current icon and a timer backed by seconds or a tick.
      if (!b.identity && view.warn && !b.warned && fighting && reads?.some(r => r.id === id)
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
    if (v.kind === "s") {
      const raw = v.n - (now - v.at);
      // The seconds are floored, while a continuous minute transition
      // supplies the phase. Keep that clock unless the display disagrees.
      const anchored = b.tick && b.tick.at + (b.tick.m + 1) * 60 - now;
      if (anchored != null && Math.abs(anchored - raw) <= 1.5) return Math.max(0, anchored);
      return Math.max(0, raw + (b.identity && v.n ? 0.5 : 0));
    }
    const lo = v.n * 60, hi = lo + 60;
    // From its tick at this minute, or else from the middle of the minute.
    const left = b.tick && b.tick.m === v.n && b.tick.at >= v.at ? hi - (now - b.tick.at)
      : b.cast !== null && b.total !== null ? b.total - (now - b.cast)
      : lo + 30 - (now - v.at);
    // Still showing these minutes: at least that many. No longer read (the seconds under a
    // minute were not read, or it is out of the tray): it counts on down.
    return now - v.last > STALE_S ? Math.max(0, left) : Math.min(hi, Math.max(lo, left));
  }

  private view(b: State): BuffView {
    const total = b.total && b.total > 0 ? b.total : null;
    return {
      identity: b.identity, cast: b.cast, visible: this.observed && this.now === b.seen,
      approximate: b.value?.kind === "m" && b.tick?.m !== b.value.n &&
        !(b.cast !== null && b.identity && (b.identity.duration || this.learned.has(b.identity.source))),
      id: b.id, icon: this.icons.get(b.id) ?? null, left: b.left, total,
      share: total ? Math.min(1, Math.max(0, b.left / total)) : null,
      warn: !b.identity?.proc && !(b.identity && b.identity.source < 0) && !!b.value && b.left > 0 && b.left <= this.warnSeconds(),
    };
  }

  /** The buffs in the tray now, in the order first seen. */
  list(): BuffView[] {
    return [...this.buffs.values()].filter((b) => b.value && this.now - b.seen <= (b.identity?.proc ? 0.5 : GONE_S)).map((b) => this.view(b));
  }
}

/** "3:05" or "42s". */
export const buffClock = (seconds: number) =>
  seconds >= 60 ? `${Math.floor(seconds / 60)}:${String(Math.floor(seconds % 60)).padStart(2, "0")}` : `${Math.ceil(seconds)}s`;
