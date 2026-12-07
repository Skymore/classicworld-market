// 网页读屏: a grind run recorded on the website from a shared game window. The worker
// (web/grind/reader-worker.js, server/crates/grind-reader-wasm) reads the status bar's level and
// "[59.89%]" from each frame; this file turns those readings into a run summary in the shape the
// client sends (grind_tracker.summarize, EXP fields only). The picture never leaves the browser.
import { expToNext } from "./exp-table.ts";

export type Reading = { level: number | null; exp_percent: number };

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
  exp_lost: number;
  deaths: number;
  /** A changed value waits for the same reading again before it counts. */
  pending: Reading | null;
  history: { t: number; clock: number; exp: number }[];
  next_point: number;
  ended_at: number | null;
};

export function newRunId() {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export function startRun(now: number, id = newRunId()): ScreenRun {
  return { id, started_at: now, level: null, level_start: null, exp_percent: null, seen_at: null, last_at: now, active: 0,
    gains: [], exp: 0, exp_lost: 0, deaths: 0, pending: null, history: [], next_point: HISTORY_STEP, ended_at: null };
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
  const gap = now - run.last_at;
  if (gap > 0 && gap <= GAP_SECONDS && run.seen_at != null) run.active += gap;
  run.last_at = now;
  const level = reading.level ?? run.level;
  if (level == null) return run;
  const read: Reading & { level: number } = { level, exp_percent: reading.exp_percent };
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

export function endRun(run: ScreenRun, now: number): ScreenRun {
  if (run.ended_at == null) run.ended_at = now;
  return run;
}

/** The run in the client's summary shape (what /api/v1/grind/screen/live and /run take). */
export function summary(run: ScreenRun, now: number) {
  const ended = run.ended_at != null;
  const paused = !ended && now - run.last_at > GAP_SECONDS;
  const hours = run.active / 3600;
  const average = hours > 0 ? run.exp / hours : null;
  const recent = rate(run, 300);
  const need = expToNext(run.level);
  const current = run.level != null && run.exp_percent != null ? expAt(run.level, run.exp_percent) : null;
  const speed = recent || average;
  return {
    id: run.id,
    status: ended ? "ended" : paused ? "paused" : "active",
    pause_reason: paused ? "screen" : null,
    started_at: run.started_at,
    ended_at: ended ? run.ended_at : null,
    active_seconds: Math.round(run.active),
    idle_seconds: Math.max(0, Math.round((ended ? run.ended_at! : now) - run.started_at - run.active)),
    level: run.level,
    level_start: run.level_start,
    exp: Math.round(run.exp),
    exp_now: current == null ? null : Math.round(current),
    exp_percent: run.exp_percent,
    exp_per_hour: average,
    exp_per_hour_5m: recent,
    exp_per_hour_1m: ended || paused ? null : rate(run, RATE_WINDOW),
    percent_per_hour: average && need ? (average / need) * 100 : null,
    eta_seconds: need && current != null && speed ? ((need - current) / speed) * 3600 : null,
    rate_history: run.history,
  };
}

export type ScreenSummary = ReturnType<typeof summary>;

/** Frames sent to the worker this often (the status bar changes a few times a second at most). */
export const FRAME_MS = 500;

export type CaptureEvents = {
  onReading: (reading: Reading | null, ms: number) => void;
  onEnded: () => void;
  onError: (message: string) => void;
};

/** The shared window and the reader worker; `stop()` ends both. */
export class ScreenCapture {
  private stream: MediaStream | null = null;
  private video: HTMLVideoElement | null = null;
  private worker: Worker | null = null;
  private timer: ReturnType<typeof setInterval> | null = null;
  private busy = false;
  private canvas: HTMLCanvasElement | null = null;
  private events: CaptureEvents;
  private spare: ArrayBuffer | null = null;

  constructor(events: CaptureEvents) {
    this.events = events;
  }

  static supported() {
    return typeof navigator !== "undefined" && !!navigator.mediaDevices?.getDisplayMedia && typeof Worker !== "undefined";
  }

  async start() {
    const stream = await navigator.mediaDevices.getDisplayMedia({
      video: { frameRate: { ideal: 5, max: 10 } } as MediaTrackConstraints,
      audio: false,
    });
    this.stream = stream;
    const track = stream.getVideoTracks()[0];
    track?.addEventListener("ended", () => { this.stop(); this.events.onEnded(); });
    const video = document.createElement("video");
    video.muted = true;
    video.playsInline = true;
    video.srcObject = stream;
    await video.play().catch(() => {});
    this.video = video;
    this.canvas = document.createElement("canvas");
    const worker = new Worker("/web/grind/reader-worker.js?v=20261207-status-1", { type: "module" });
    worker.onmessage = (ev) => {
      const m = ev.data || {};
      if (m.buffer) this.spare = m.buffer;
      if (m.type === "error") {
        this.busy = false;
        this.events.onError(m.message);
      } else if (m.type === "step") {
        this.busy = false;
        const s = m.step?.status;
        this.events.onReading(s ? { level: s.level ?? null, exp_percent: s.exp_percent } : null, m.ms);
      }
    };
    this.worker = worker;
    this.timer = setInterval(() => this.grab(), FRAME_MS);
  }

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
    const data = context.getImageData(0, 0, w, h).data;
    const buffer = this.spare && this.spare.byteLength === data.byteLength ? this.spare : new ArrayBuffer(data.byteLength);
    this.spare = null;
    new Uint8Array(buffer).set(data);
    this.busy = true;
    worker.postMessage({ type: "frame", buffer, width: w, height: h, ts: performance.now() }, [buffer]);
  }

  stop() {
    if (this.timer) clearInterval(this.timer);
    this.timer = null;
    this.stream?.getTracks().forEach((t) => t.stop());
    this.stream = null;
    this.worker?.terminate();
    this.worker = null;
    if (this.video) this.video.srcObject = null;
    this.video = null;
    this.canvas = null;
  }
}
