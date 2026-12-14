// 网页读屏: a grind run recorded on the website from a shared game window. The worker
// (web/grind/reader-worker.js, server/crates/grind-reader-wasm) reads each frame's status bar
// (level, "[59.89%]", HP, MP), the quickslot's counts and items, and new system messages (mesos
// and pickups); this file turns them into a run summary in the client's shape
// (grind_tracker.summarize). The site prices loot and potions. The picture never leaves the browser.
import { expToNext } from "./exp-table.ts";

export type Reading = { level: number | null; exp_percent: number; hp?: [number, number] | null; mp?: [number, number] | null };
export type Slot = { count: number | null; item_id: number | null };
export type MapTitle = { street: string; name: string };
export type GameEvent = { kind: "exp"; amount: number; party: boolean } | { kind: "mesos"; amount: number } | { kind: "item"; name: string; quantity: number; tab: string };

/** Readings further apart than this are a break (share hidden, game minimised): not active time. */
export const GAP_SECONDS = 30;
/** A drop in EXP at the same level larger than this (in percent) is not a death: a misread or another character. */
const MAX_LOSS_PERCENT = 15;
const RATE_WINDOW = 60;
const HISTORY_STEP = 10;
const HISTORY_POINTS = 31;

type Gain = { a: number; exp: number };

export type ScreenRun = {
  id: string;
  started_at: number;
  /** The last confirmed reading and when it was seen. */
  level: number | null;
  level_start: number | null;
  exp_percent: number | null;
  seen_at: number | null;
  /** Wall time of the last reading (confirmed or not) and active seconds so far. */
  last_at: number;
  active: number;
  gains: Gain[];
  exp: number;
  noticeExp: number;
  mpCosts: Map<number, number>;
  mpRestores: Map<number, number>;
  lemonVisible: boolean;
  exp_lost: number;
  deaths: number;
  /** A changed value waits for the same reading again before it counts. */
  pending: Reading | null;
  history: { t: number; clock: number; exp: number }[];
  next_point: number;
  ended_at: number | null;
  mesos: number;
  /** Picked up, by item name as the message reads. */
  loot: Record<string, { name: string; tab?: string; quantity: number; t: number }>;
  /** Quickslot: the confirmed count and item per slot, and a count waiting to be read again. */
  slots: { item_id: number | null; count: number | null; pending: number | null }[];
  /** Used up, by item (or by slot when the item is not known). */
  used: Record<string, { item_id: number | null; slot: number; used: number; remaining: number | null }>;
  vitals: { hp: number; max_hp: number; mp: number | null; max_mp: number | null } | null;
  /** Minimap titles read, by street and name, with how often: the run's map is the most read. */
  maps: Record<string, number>;
  /** Paused by the user: readings only move the starting point, nothing counts. */
  held: boolean;
  /** The screen cannot see attack packets. Use confirmed EXP gains for combat. */
  lastGainAt: number | null;
  lastAttackAt?: number;
  idleSeconds: number;
  idle: boolean;
  clockAtGain: number;
  idleFrom: number;
};

export function newRunId() {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export function startRun(now: number, id = newRunId()): ScreenRun {
  return { id, started_at: now, level: null, level_start: null, exp_percent: null, seen_at: null, last_at: now, active: 0,
    gains: [], exp: 0, noticeExp: 0, mpCosts: new Map(), mpRestores: new Map(), lemonVisible: false, exp_lost: 0, deaths: 0, pending: null, history: [], next_point: HISTORY_STEP, ended_at: null,
    mesos: 0, loot: {}, slots: Array.from({ length: 8 }, () => ({ item_id: null, count: null, pending: null })), used: {}, vitals: null, maps: {}, held: false, lastGainAt: null, idleSeconds: 90, idle: false, clockAtGain: 0, idleFrom: now };
}

const same = (a: Reading, b: Reading) => a.level === b.level && a.exp_percent === b.exp_percent;

/** EXP of a level and percentage (0.01% steps of that level's need). */
const expAt = (level: number, percent: number) => {
  const need = expToNext(level);
  return need == null ? null : (percent / 100) * need;
};

/** Gain from one confirmed value to the next; null when it cannot be one character's progress. */
function gainBetween(from: Reading & { level: number }, to: Reading & { level: number }): number | null {
  if (to.level === from.level) {
    const a = expAt(from.level, from.exp_percent), b = expAt(to.level, to.exp_percent);
    if (a == null || b == null) return null;
    if (to.exp_percent < from.exp_percent - MAX_LOSS_PERCENT) return null;
    return b - a;
  }
  if (to.level === from.level + 1) {
    const before = expAt(from.level, from.exp_percent), need = expToNext(from.level), after = expAt(to.level, to.exp_percent);
    if (before == null || need == null || after == null) return null;
    return need - before + after;
  }
  return null;
}

function rate(run: ScreenRun, seconds: number) {
  if (run.active <= 0) return null;
  const span = Math.min(seconds, run.active);
  if (span < 30) return null;
  const from = run.active - span;
  const sum = run.gains.reduce((n, g) => (g.a > from ? n + g.exp : n), 0);
  return (sum * 3600) / span;
}

/** One frame's reading at wall time `now` (seconds); null when the status bar was not read. */
export function addReading(run: ScreenRun, reading: Reading | null, now: number): ScreenRun {
  if (run.ended_at != null) return run;
  if (!reading) return run;
  const before = run.vitals;
  // A pet may use an item outside the eight visible slots. Learn the
  // player's usual skill cost so a simultaneous cast can be reconciled.
  if (reading.mp && before?.mp != null && before.max_mp === reading.mp[1] && !run.held && !run.idle
      && run.level != null && now - run.last_at <= 0.5 && now > run.last_at) {
    const delta = reading.mp[0] - before.mp;
    if (delta < 0 && delta >= -60) run.mpCosts.set(-delta, (run.mpCosts.get(-delta) || 0) + 1);
    if (delta >= 90 && delta <= 150 && before.mp + 150 < reading.mp[1]) {
      run.mpRestores.set(delta, (run.mpRestores.get(delta) || 0) + 1);
    }
  }
  if (reading.hp) run.vitals = { hp: reading.hp[0], max_hp: reading.hp[1], mp: reading.mp?.[0] ?? null, max_mp: reading.mp?.[1] ?? null };
  const gap = now - run.last_at;
  // Like grind_tracker.pause("idle"), only keep ten seconds after the
  // last gain once the account's inactivity threshold has elapsed.
  if (!run.held && !run.idle && now - run.idleFrom > run.idleSeconds) {
    run.idle = true;
    run.active = Math.min(run.active, run.clockAtGain + 10);
    run.history = run.history.filter(p => p.t <= run.started_at + run.active);
    run.next_point = (Math.floor(run.active / HISTORY_STEP) + 1) * HISTORY_STEP;
  }
  if (!run.idle && gap > 0 && gap <= GAP_SECONDS && run.seen_at != null && !run.held) run.active += gap;
  run.last_at = now;
  const level = reading.level ?? run.level;
  if (level == null) return run;
  const read: Reading & { level: number } = { level, exp_percent: reading.exp_percent };
  if (run.held) {
    // Paused: a value read twice becomes the new starting point, with no gain or death.
    if (run.pending && same(run.pending, read)) {
      run.level = read.level;
      run.exp_percent = read.exp_percent;
      run.level_start ??= read.level;
      run.seen_at = now;
      run.pending = null;
    } else run.pending = read;
    return run;
  }
  if (run.level == null || run.exp_percent == null) {
    // The first value is taken once it is read twice.
    if (run.pending && same(run.pending, read)) {
      run.level = run.level_start = level;
      run.exp_percent = read.exp_percent;
      run.seen_at = now;
      run.pending = null;
    } else run.pending = read;
    return run;
  }
  const current = { level: run.level, exp_percent: run.exp_percent };
  if (same(current, read)) {
    run.pending = null;
    run.seen_at = now;
  } else if (run.pending && same(run.pending, read)) {
    run.pending = null;
    run.seen_at = now;
    const gain = gainBetween(current, read);
    if (gain != null && gain > 0) {
      run.exp += gain;
      run.lastGainAt = run.idleFrom = now;
      run.clockAtGain = run.active;
      run.idle = false;
      run.gains.push({ a: run.active, exp: gain });
    } else if (gain != null && gain < 0) {
      run.exp_lost += -gain;
      run.deaths += 1;
    }
    // Not one character's progress (a misread both times, a character change): start from the new value.
    run.level = read.level;
    run.exp_percent = read.exp_percent;
  } else run.pending = read;
  while (run.active >= run.next_point) {
    run.history.push({ t: run.started_at + run.next_point, clock: now, exp: rate(run, RATE_WINDOW) ?? 0 });
    if (run.history.length > HISTORY_POINTS) run.history.shift();
    run.next_point += HISTORY_STEP;
  }
  // Rates are over active time: keep only what the 5-minute window needs.
  if (run.gains.length > 2000) run.gains = run.gains.filter((g) => g.a > run.active - 300);
  return run;
}

/** A use this large in one step is a misread, not potions drunk. */
const MAX_USE_STEP = 200;

/** Mesos and pickups first seen on a frame (only while the run reads the status bar). */
export function addEvents(run: ScreenRun, events: GameEvent[] | undefined, now: number): ScreenRun {
  if (run.ended_at != null || run.held || run.idle || run.level == null || !events?.length) return run;
  for (const e of events) {
    if (e.kind === "exp" && e.amount > 0) run.noticeExp += e.amount;
    else if (e.kind === "mesos" && e.amount > 0 && e.amount < 100_000_000) run.mesos += e.amount;
    else if (e.kind === "item" && e.quantity > 0 && e.quantity < 10_000) {
      // The same shortened label can refer to both gear and a monster drop.
      const tab = e.name.endsWith("...") ? e.tab : undefined;
      const key = JSON.stringify([e.name, tab]);
      const row = (run.loot[key] ||= { name: e.name, ...(tab ? { tab } : {}), quantity: 0, t: now });
      row.quantity += e.quantity;
      row.t = now;
    }
  }
  return run;
}

/** The quickslot once a second: a count read twice counts; down is used, up is restocked. */
export function addQuickslot(run: ScreenRun, slots: Slot[] | undefined, now: number): ScreenRun {
  if (run.ended_at != null || run.held || run.level == null || !slots) return run;
  slots.forEach((read, i) => {
    if (read.item_id === 2010005) run.lemonVisible = true;
    const slot = run.slots[i];
    if (!slot) return;
    if (read.count == null) {
      slot.count = slot.pending = null;
      return;
    }
    if (read.item_id !== slot.item_id && read.item_id != null) {
      // Another item in the slot: start from its count.
      slot.item_id = read.item_id;
      slot.count = null;
    }
    if (slot.pending !== read.count) {
      slot.pending = read.count;
      return;
    }
    const before = slot.count;
    slot.count = read.count;
    const key = slot.item_id != null ? String(slot.item_id) : `slot${i}`;
    const row = (run.used[key] ||= { item_id: slot.item_id, slot: i, used: 0, remaining: null });
    row.remaining = read.count;
    if (!run.idle && before != null && read.count < before && before - read.count <= MAX_USE_STEP) row.used += before - read.count;
  });
  return run;
}

/** Joins street and name in `maps` keys. */
const SEP = " | ";

/** A minimap title read (every few seconds while the status bar reads). */
export function addMapTitle(run: ScreenRun, title: MapTitle | null | undefined): ScreenRun {
  if (run.ended_at != null || run.held || run.level == null || !title?.street || !title?.name) return run;
  const key = `${title.street.slice(0, 60)}${SEP}${title.name.slice(0, 60)}`;
  run.maps[key] = (run.maps[key] || 0) + 1;
  return run;
}

/** The titles read, most often first (at most 8): a stretched screen spells one map a few ways,
 * so the site matches each and adds them up per map. */
export function mapTitles(run: ScreenRun): (MapTitle & { count: number })[] {
  return Object.entries(run.maps).sort((a, b) => b[1] - a[1]).slice(0, 8).map(([key, count]) => {
    const [street, name] = key.split(SEP);
    return { street, name, count };
  });
}

/** Pause (true) or resume: on resume the quickslot counts are read afresh, so potions bought
 * or used while paused do not count. */
export function holdRun(run: ScreenRun, held: boolean): ScreenRun {
  if (run.ended_at != null || run.held === held) return run;
  run.held = held;
  run.lastGainAt = null;
  run.lastAttackAt = undefined;
  run.idle = false;
  run.idleFrom = run.last_at;
  run.clockAtGain = run.active;
  run.pending = null;
  if (!held) run.slots.forEach((slot) => { slot.count = slot.pending = null; });
  return run;
}

export function screenFighting(run: ScreenRun, now: number): boolean {
  const last = Math.max(run.lastGainAt ?? -Infinity, run.lastAttackAt ?? -Infinity);
  return !run.held && run.ended_at == null && now >= last && now - last <= 10;
}

export function endRun(run: ScreenRun, now: number): ScreenRun {
  if (run.ended_at == null) run.ended_at = now;
  return run;
}

// Lemon is the only 150 MP restore in the item catalogue. Require two
// unclipped full restores and a repeated casting cost for partial ones.
// Never add this estimate to quickslot usage of the same item.
function inferredLemons(run: ScreenRun) {
  const exact = run.mpRestores.get(150) || 0;
  if (run.lemonVisible || exact < 2) return 0;
  let count = exact;
  for (const [amount, n] of run.mpRestores) {
    if ((run.mpCosts.get(150 - amount) || 0) >= 5) count += n;
  }
  return count;
}

/** The run in the client's summary shape (what /api/v1/grind/screen/live and /run take). */
export function summary(run: ScreenRun, now: number) {
  const ended = run.ended_at != null;
  const paused = !ended && (run.held || run.idle || now - run.last_at > GAP_SECONDS);
  const hours = run.active / 3600;
  // The bar rounds each endpoint to 0.01%. Use the independent notice
  // total only inside that rounding interval. Never add both sources.
  const quantum = Math.max(expToNext(run.level_start) ?? 0, expToNext(run.level) ?? 0) / 10000;
  const exp = run.noticeExp > 0 && Math.abs(run.noticeExp - run.exp) <= quantum ? run.noticeExp : run.exp;
  const average = hours > 0 ? exp / hours : null;
  const lemons = inferredLemons(run);
  const recent = rate(run, 300);
  const need = expToNext(run.level);
  const current = run.level != null && run.exp_percent != null ? expAt(run.level, run.exp_percent) : null;
  const speed = recent || average;
  return {
    id: run.id,
    status: ended ? "ended" : paused ? "paused" : "active",
    pause_reason: paused ? (run.held ? "manual" : run.idle ? "idle" : "screen") : null,
    started_at: run.started_at,
    ended_at: ended ? run.ended_at : null,
    active_seconds: Math.round(run.active),
    idle_seconds: Math.max(0, Math.round((ended ? run.ended_at! : now) - run.started_at - run.active)),
    level: run.level,
    level_start: run.level_start,
    exp: Math.round(exp),
    exp_now: current == null ? null : Math.round(current),
    exp_percent: run.exp_percent,
    exp_per_hour: average,
    exp_per_hour_5m: recent,
    exp_per_hour_1m: ended || paused ? null : rate(run, RATE_WINDOW),
    percent_per_hour: average && need ? (average / need) * 100 : null,
    eta_seconds: need && current != null && speed ? ((need - current) / speed) * 3600 : null,
    rate_history: run.history,
    mesos: run.mesos,
    loot: Object.values(run.loot).map(row => ({ ...row })),
    consumables: [
      ...Object.values(run.used).filter((row) => row.used > 0)
        .map((row) => ({ item_id: row.item_id, slot: row.slot, used: row.used, remaining: row.remaining, estimated: false })),
      ...(lemons ? [{ item_id: 2010005, slot: null, used: lemons, remaining: null, estimated: true }] : []),
    ],
    vitals: run.vitals,
    map_titles: mapTitles(run),
  };
}

export type ScreenSummary = ReturnType<typeof summary>;

/** Frames read this often: a message shows for a few seconds and may read whole on only some
 * frames (the pointer, other lines arriving); a 4.4 ms read leaves room for 10 a second. */
export const FRAME_MS = 100;

/** Why a frame gave no reading: a flat picture, no status bar, or its EXP text not read. */
export type Miss = "blank" | "label" | "text";

export type Step = { reading: Reading | null; miss?: Miss | null; quickslot?: Slot[]; events: GameEvent[]; map_title?: MapTitle | null;
  /** A new message has stayed partly hidden: likely the mouse pointer over the message box. */
  blocked?: boolean;
  /** The buff tray (grind-buffs.ts). */
  buffs?: { id: number; minutes?: number; seconds?: number; icon?: string }[] };

export type CaptureEvents = {
  onStep: (step: Step, ms: number) => void;
  onEnded: () => void;
  onRecorded?: (count: number, failed: boolean) => void;
  onError: (message: string) => void;
};

/** The shared window and the reader worker; `stop()` ends both. */
export class ScreenCapture {
  private stream: MediaStream | null = null;
  private video: HTMLVideoElement | null = null;
  private worker: Worker | null = null;
  private timer: ReturnType<typeof setInterval> | null = null;
  private busy = false;
  private writing = false;

  record(dir: FileSystemDirectoryHandle) {
    if (!this.worker || this.writing) throw new Error("Recorder unavailable");
    this.worker.postMessage({ type: "record", dir });
    this.writing = true;
  }

  finish() {
    if (this.writing) this.worker?.postMessage({ type: "finish" });
  }
  private canvas: HTMLCanvasElement | null = null;
  private events: CaptureEvents;
  /** The last frame's reader state, sent with a debug frame. */
  private last: Record<string, unknown> | null = null;
  private shot: ((blob: Blob | null) => void) | null = null;

  constructor(events: CaptureEvents) {
    this.events = events;
  }

  static supported() {
    return typeof navigator !== "undefined" && !!navigator.mediaDevices?.getDisplayMedia && typeof Worker !== "undefined";
  }

  async start(ready?: Promise<unknown>) {
    // displaySurface "window" opens the picker on its Window tab (Chrome, Edge); the browser
    // still decides, and the player can pick a screen. This tab is left out of the choices.
    const stream = await navigator.mediaDevices.getDisplayMedia({
      video: { frameRate: { ideal: 10, max: 15 }, displaySurface: "window" } as MediaTrackConstraints,
      audio: false,
      selfBrowserSurface: "exclude",
      surfaceSwitching: "include",
    } as DisplayMediaStreamOptions);
    this.stream = stream;
    const track = stream.getVideoTracks()[0];
    track?.addEventListener("ended", () => { this.stop(); this.events.onEnded(); });
    if (ready) await ready;
    if (this.stream !== stream || track?.readyState === "ended") {
      throw new DOMException("Screen sharing ended", "NotAllowedError");
    }
    const worker = new Worker("/web/grind/reader-worker.js?v=20261214-light-reader", { type: "module" });
    worker.onmessage = (ev) => {
      const m = ev.data || {};
      if (m.type === "recorded") {
        this.writing = false;
        if (!this.stream) worker.terminate();
        this.events.onRecorded?.(m.count, m.failed);
        return;
      }
      if (worker !== this.worker) return;
      if (m.type === "snapshot") {
        this.shot?.(m.blob ?? null);
        this.shot = null;
      } else if (m.type === "error") {
        this.busy = false;
        this.events.onError(m.message);
      } else if (m.type === "step") {
        this.busy = false;
        const s = m.step?.status;
        this.last = { size: m.size ?? null, ms: Math.round(m.ms ?? 0), miss: m.step?.miss ?? null, status: s ?? null,
          blocked: !!m.step?.blocked, templates: m.step?.templates ?? null,
          // The tray as read, without the pictures.
          buffs: (m.step?.buffs ?? []).map(({ icon: _, ...b }: { icon?: string }) => b) };
        this.events.onStep({
          reading: s ? { level: s.level ?? null, exp_percent: s.exp_percent, hp: s.hp ?? null, mp: s.mp ?? null } : null,
          miss: m.step?.miss ?? null,
          quickslot: m.step?.quickslot,
          events: m.step?.events || [],
          map_title: m.step?.map_title ?? null,
          blocked: !!m.step?.blocked,
          buffs: m.step?.buffs,
        }, m.ms);
      }
    };
    worker.onerror = (event) => {
      if (worker !== this.worker) return;
      this.busy = false;
      this.events.onError(event.message || "Reader worker failed");
    };
    this.worker = worker;
    // The worker reads the track's frames itself (Chrome, Edge): a page timer in a background
    // tab runs once a second or less, and the messages it would miss only show for a few seconds.
    const Processor = (globalThis as unknown as { MediaStreamTrackProcessor?: new (o: { track: MediaStreamTrack }) => { readable: ReadableStream } }).MediaStreamTrackProcessor;
    if (Processor && track && !ScreenCapture.pageFrames) {
      try {
        const { readable } = new Processor({ track });
        worker.postMessage({ type: "track", readable, every: FRAME_MS }, [readable as unknown as Transferable]);
        return;
      } catch { /* not transferable here: the page grabs the frames */ }
    }
    const video = document.createElement("video");
    video.muted = true;
    video.playsInline = true;
    video.srcObject = stream;
    await video.play().catch(() => {});
    if (this.stream !== stream) {
      video.srcObject = null;
      throw new DOMException("Screen sharing ended", "NotAllowedError");
    }
    this.video = video;
    this.canvas = document.createElement("canvas");
    this.timer = setInterval(() => this.grab(), FRAME_MS);
  }

  /** The frame shared now as PNG, with the reader's state on the last frame (上传画面). */
  async snapshot(): Promise<{ png: Blob; state: Record<string, unknown> | null } | null> {
    const state = this.last;
    let png: Blob | null = null;
    if (this.canvas) {
      const canvas = this.canvas;
      png = canvas.width ? await new Promise<Blob | null>((done) => canvas.toBlob(done, "image/png")) : null;
    } else if (this.worker) {
      const worker = this.worker;
      png = await new Promise<Blob | null>((done) => {
        this.shot?.(null);
        this.shot = done;
        worker.postMessage({ type: "snapshot" });
        setTimeout(() => { if (this.shot === done) { this.shot = null; done(null); } }, 15_000);
      });
    }
    return png ? { png, state } : null;
  }

  /** Tests: grab frames on the page even where the worker could read the track. */
  static pageFrames = false;

  private grab() {
    const video = this.video, canvas = this.canvas, worker = this.worker;
    if (!video || !canvas || !worker || this.busy) return;
    const w = video.videoWidth, h = video.videoHeight;
    if (!w || !h) return;
    if (canvas.width !== w) canvas.width = w;
    if (canvas.height !== h) canvas.height = h;
    const context = canvas.getContext("2d", { willReadFrequently: true });
    if (!context) return;
    context.drawImage(video, 0, 0, w, h);
    // getImageData returns a fresh, tightly packed buffer. Transfer it
    // directly instead of copying another full-resolution image every tick.
    const buffer = context.getImageData(0, 0, w, h).data.buffer;
    this.busy = true;
    worker.postMessage({ type: "frame", buffer, width: w, height: h, ts: performance.now() }, [buffer]);
  }

  stop() {
    if (this.timer) clearInterval(this.timer);
    this.timer = null;
    this.stream?.getTracks().forEach((t) => t.stop());
    this.stream = null;
    if (this.writing) this.finish();
    else this.worker?.terminate();
    this.worker = null;
    if (this.video) this.video.srcObject = null;
    this.video = null;
    this.canvas = null;
  }
}
