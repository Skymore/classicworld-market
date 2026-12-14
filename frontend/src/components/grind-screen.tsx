// 网页读屏 on the 刷图 page: share the game window, the browser reads the status bar, the
// system messages, the quickslot and the minimap title. Signed in, the run is pushed to the
// account like a client's (live view, watch link, history); signed out, the site only prices it,
// and the finished run waits in this browser until the visitor signs in.
// The recording lives in this module, not in the component: moving around the site keeps it going.
import { useEffect, useState, useSyncExternalStore } from "react";
import { useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useWords, usePreferences } from "../providers";
import { big, signed, span } from "./grind-run";
import { SiteLink } from "./shell";
import { GrindWidget, openWidget } from "./grind-widget";
import { useAccountGrindSettings } from "../lib/grind-settings";
import { ScreenCapture, addEvents, addMapTitle, addQuickslot, addReading, endRun, holdRun, startRun, screenFighting, summary, type Miss, type ScreenRun, type ScreenSummary } from "../lib/grind-screen";
import { BuffAlerts } from "../../desktop/buff-alerts";
import { say, chime, sayLowHp, setVoiceBase } from "../../desktop/overlay-card";
import { language as currentLanguage, setTextLanguage, type Lang } from "../../desktop/i18n";
import type { Buff, GrindSettings, Live, LootRow, RunSummary } from "../../desktop/grind";
import type { BuffBoard, BuffView } from "../lib/grind-buffs";
import { buffClock } from "../lib/grind-clock";
import "./grind-screen.css";

/** The open run is pushed (or priced) this often (the live view refreshes every 10 s). */
const PUSH_MS = 10_000;
/** Shorter runs are dropped instead of kept as history. */
const MIN_SECONDS = 60;
/** A signed-out visitor's finished run, saved to the account once they sign in. */
const PENDING = "grind.screen.pending";
/** The first-visit guide has been seen. */
const GUIDED = "grind.screen.guided";

/** The site's pricing of a run (grind_runs::price_screen_run): loot in the order sent. */
type Priced = Partial<Omit<RunSummary, "loot">> & { loot?: { item_id: number | null; name: string | null; quantity: number; value?: number; basis?: string | null }[] };
type State = {
  frames?: "picking" | "writing" | "saving" | "failed" | number;
  on: boolean; busy: boolean; readable: boolean | null; error: string | null; error_kind: "save" | "reader" | "widget" | null;
  tick: number; widget: Window | null; finished: Priced | null; blocked: boolean; miss: Miss | null;
  /** 上传画面: sending, sent (its id) or failed. */
  upload: { busy?: boolean; id?: string; failed?: boolean } | null;
};

let state: State = { on: false, busy: false, readable: null, error: null, error_kind: null, tick: 0, widget: null, finished: null, blocked: false, miss: null, upload: null };
let capture: ScreenCapture | null = null;
let run: ScreenRun | null = null;
/** The site's latest pricing of the open run: item names, unit prices, the map. */
let priced: Priced | null = null;
let csrf = "";
let signedIn = false;
let queries: QueryClient | null = null;
let timer: ReturnType<typeof setInterval> | null = null;
let liveRequest: AbortController | null = null;
/** The account's 「BUFF 提前提醒」 seconds and sound switch, as the page last rendered them. */
let warnSeconds = 3, buffSound = true;
let board: BuffBoard | null = null;

let alerts = new BuffAlerts();
let hpSound = true, lowHp = false, worstHit = 0;
let widgetSettings: GrindSettings;
let hitMap: number | null = null;

function asBuff(b: BuffView): Buff {
  const known = b.identity, source = known?.source ?? 100_000_000 + b.id;
  return { source, name: known ? (currentLanguage() === "zh" ? known.zh : known.en) : "Buff",
    item_id: source < 0 ? -source : null, proc: known?.proc, on: b.cast,
    icon: known && !known.ambiguous ? undefined : b.icon ?? undefined, approximate: b.approximate,
    total: b.total || Math.max(1, b.left), seconds: b.left };
}

function danger(max: number) {
  const share = max * 0.4;
  return worstHit ? Math.min(max, Math.max(worstHit, Math.min(1.5 * worstHit, share))) : share;
}

let idleSeconds = 90;
const listeners = new Set<() => void>();

function set(next: Partial<State>) {
  state = { ...state, ...next };
  listeners.forEach((l) => l());
}

async function post(url: string, body: unknown, signal?: AbortSignal) {
  const response = await fetch(url, { method: "POST", credentials: "same-origin", signal,
    headers: { "Content-Type": "application/json", ...(csrf ? { "X-CSRF-Token": csrf } : {}) }, body: JSON.stringify(body) });
  if (!response.ok) throw new Error(String(response.status));
  return response.json();
}

function refresh() {
  void queries?.invalidateQueries({ queryKey: ["grind-live"] });
  void queries?.invalidateQueries({ queryKey: ["grind-runs"] });
}

function cancelLiveRequest() {
  liveRequest?.abort();
  liveRequest = null;
}

/** A response may take longer than one tick. Let it finish instead of
 * superseding every slow reply. The next tick always uses current totals. */
async function pushLive() {
  if (liveRequest || !run || run.level == null || state.busy) return;
  const current = run;
  const account = signedIn;
  const token = csrf;
  const totals = summary(current, Date.now() / 1000);
  const request = new AbortController();
  liveRequest = request;
  const timeout = setTimeout(() => request.abort(), 3 * PUSH_MS);
  try {
    const reply = account
      ? await post("/api/v1/grind/screen/live", { runs: [totals] }, request.signal)
      : await post("/api/v1/grind/screen/price", { run: totals }, request.signal);
    if (request.signal.aborted || current !== run || signedIn !== account || token !== csrf) return;
    if (account) void queries?.invalidateQueries({ queryKey: ["grind-live"] });
    const result = account ? reply?.runs?.[0] : reply?.run;
    if (result) {
      priced = result;
      set({ tick: state.tick + 1 });
    }
  } catch {
    // A failed live estimate never interrupts local recording.
  } finally {
    clearTimeout(timeout);
    if (liveRequest === request) liveRequest = null;
  }
}

const leave = (e: BeforeUnloadEvent) => { e.preventDefault(); };

/** 结束: this run is saved and the next one starts at once; the share and the widget stay open. */
async function end() {
  const current = run;
  if (!current) return;
  cancelLiveRequest();
  run = startRun(Date.now() / 1000);
  priced = null;
  set({ tick: state.tick + 1 });
  await save(current);
}

/** 停止共享 (or the browser's own stop): the share closes and the open run is saved. The widget stays. */
async function stop() {
  const current = run;
  cancelLiveRequest();
  finishFrames();
  capture?.stop();
  capture = null;
  board = null;
  run = null;
  if (timer) clearInterval(timer);
  timer = null;
  removeEventListener("beforeunload", leave);
  set({ on: false, readable: null });
  if (current) await save(current);
}

async function save(current: ScreenRun) {
  const now = Date.now() / 1000;
  const done = summary(endRun(current, now), now);
  const keep = done.active_seconds >= MIN_SECONDS && current.level != null;
  set({ busy: true });
  try {
    if (signedIn) {
      if (keep) await post("/api/v1/grind/screen/run", { run: done });
      else await post("/api/v1/grind/screen/live", { runs: [] });
      refresh();
    } else if (keep) {
      try { localStorage.setItem(PENDING, JSON.stringify(done)); } catch { /* private mode */ }
      const reply = await post("/api/v1/grind/screen/price", { run: done }).catch(() => null);
      set({ finished: (reply?.run as Priced | undefined) ?? (done as unknown as Priced) });
    }
  } catch {
    set({ error_kind: "save" });
  } finally {
    set({ busy: false });
  }
}

/** A run finished while signed out goes into the account once there is one. */
async function savePending() {
  let raw: string | null = null;
  try { raw = localStorage.getItem(PENDING); } catch { return; }
  if (!raw || !signedIn) return;
  localStorage.removeItem(PENDING);
  try {
    await post("/api/v1/grind/screen/run", { run: JSON.parse(raw) });
    set({ finished: null });
    refresh();
  } catch { localStorage.setItem(PENDING, raw); }
}

async function start() {
  if (capture || state.busy) return;
  set({ busy: true, error: null, error_kind: null, finished: null });
  let paintedAt = 0;
  const next = new ScreenCapture({
    onStep: (step) => {
      if (!run || !board || capture !== next) return;
      const now = Date.now() / 1000;
      run.idleSeconds = idleSeconds;
      if (priced?.map_id != null && hitMap !== priced.map_id) {
        worstHit = 0;
        hitMap = priced.map_id;
      }
      const previousLevel = run.level, previousLow = lowHp;
      const before = run.vitals;
      const hp = step.reading?.hp;
      if (hp && before && before.max_hp === hp[1] && now - run.last_at < 0.5 && hp[0] > 0) {
        worstHit = Math.max(worstHit, before.hp - hp[0]);
      }
      addReading(run, step.reading, now);
      addEvents(run, step.events, now);
      addQuickslot(run, step.quickslot, now);
      addMapTitle(run, step.map_title);
      const enabled = buffSound && widgetSettings.overlay.fields.includes("buffs");
      board.push(step.reading ? step.buffs ?? [] : null, now, enabled && screenFighting(run, now));
      const speak = enabled && screenFighting(run, now);
      if (step.reading) {
        const views = board.list();
        const active = views.filter(b => b.identity && (b.visible || b.identity.source > 0)).map(b => ({
          ...asBuff(b), left: b.left, uncertain: b.approximate || !b.visible,
          ending: b.identity!.source < 0 && b.visible && b.left <= 0,
        }));
        alerts.push(active, now, warnSeconds, speak, say, (source, name) =>
          chime(views.some(v => v.identity?.source === source && v.identity.ambiguous) ? 0 : source, name));
        if (hp) {
          const low = hp[0] > 0 && hp[0] < danger(hp[1]);
          if (low && !lowHp && !run.held && hpSound && buffSound) sayLowHp();
          lowHp = low;
        }
      }
      // Process every sample above, including sound and low-HP alerts.
      // The cards only need a quarter-second clock between visible events.
      const readable = !!step.reading;
      const miss = readable ? null : step.miss ?? null;
      const blocked = !!step.blocked;
      if (now >= paintedAt && now - paintedAt < 0.25 && !step.events.length &&
          previousLevel === run.level && previousLow === lowHp &&
          readable === state.readable && miss === state.miss && blocked === state.blocked) return;
      paintedAt = now;
      set({ readable, miss, blocked, tick: state.tick + 1 });
    },
    onEnded: () => { if (capture === next) void stop(); },
    onRecorded: (count, failed) => set({ frames: failed ? "failed" : count }),
    onError: (message) => set({ error: message, error_kind: "reader" }),
  });
  try {
    // Fetch the signatures alongside the chooser, without awaiting anything
    // before getDisplayMedia or dropping the first buff icons from the worker.
    const buffs = import("../lib/grind-buffs");
    void buffs.catch(() => {}); // the chooser can remain open or be cancelled
    await next.start(buffs);
    const { BuffBoard } = await buffs;
    board = new BuffBoard(() => warnSeconds);
  } catch (e) {
    next.stop();
    set({ busy: false });
    // NotAllowedError: the picker was cancelled.
    if ((e as Error)?.name !== "NotAllowedError") set({ error: String((e as Error)?.message || e), error_kind: "reader" });
    return;
  }
  capture = next;
  alerts = new BuffAlerts();
  worstHit = 0;
  lowHp = false;
  setVoiceBase("/web/grind/");
  // Only unrecognized icons use a grouped fallback, never a guessed skill name.
  board.onAttack = at => { if (run && !run.held) run.lastAttackAt = at; };
  board.onWarn = () => say(0, currentLanguage() === "zh" ? "Buff 即将结束" : "Buff ending");
  run = startRun(Date.now() / 1000);
  priced = null;
  timer = setInterval(() => {
    void pushLive();
    set({ tick: state.tick + 1 });
  }, PUSH_MS);
  addEventListener("beforeunload", leave);
  set({ on: true, busy: false, blocked: false, readable: null, miss: null, upload: null });
}

/** 上传画面: the frame shared now and the reader's state, kept on the site for debugging. */
async function uploadFrame() {
  if (!capture || state.upload?.busy) return;
  set({ upload: { busy: true } });
  try {
    const shot = await capture.snapshot();
    if (!shot) throw new Error("no frame");
    const meta = JSON.stringify({ ...shot.state, level: run?.level ?? null, active: Math.round(run?.active ?? 0),
      screen: [screen.width, screen.height, devicePixelRatio], agent: navigator.userAgent })
      .replace(/[^\x20-\x7e]/g, (c) => "\\u" + c.charCodeAt(0).toString(16).padStart(4, "0"));
    const response = await fetch("/api/v1/grind/screen/debug", { method: "POST", credentials: "same-origin",
      headers: { "Content-Type": "image/png", "X-Screen-Debug": meta, ...(csrf ? { "X-CSRF-Token": csrf } : {}) }, body: shot.png });
    if (!response.ok) throw new Error(String(response.status));
    set({ upload: { id: String((await response.json())?.id ?? "") } });
  } catch {
    set({ upload: { failed: true } });
  }
}

const picker = (globalThis as typeof globalThis & { showDirectoryPicker?: (options: { mode: "readwrite" }) => Promise<FileSystemDirectoryHandle> }).showDirectoryPicker;

function finishFrames() {
  if (state.frames === "writing") {
    set({ frames: "saving" });
    capture?.finish();
  } else if (state.frames === "picking") set({ frames: undefined });
}

async function recordFrames() {
  const session = capture;
  if (!session || !picker || run?.held) return;
  if (state.frames === "writing") return finishFrames();
  set({ frames: "picking" });
  try {
    const root = await picker.call(window, { mode: "readwrite" });
    const dir = await root.getDirectoryHandle("grind-" + Date.now() + "-" + crypto.randomUUID(), { create: true });
    if (session !== capture || state.frames !== "picking") return;
    session.record(dir);
    set({ frames: "writing" });
  } catch (e) {
    if (session === capture) set({ frames: (e as Error).name === "AbortError" ? undefined : "failed" });
  }
}

function toggle() {
  if (!run) return;
  finishFrames();
  holdRun(run, !run.held);
  set({ tick: state.tick + 1 });
}

async function widget() {
  if (state.widget && !state.widget.closed) { state.widget.focus(); return; }
  try {
    const win = await openWidget(widgetSettings);
    if (!win) throw new Error("blocked");
    win.addEventListener("pagehide", () => { if (state.widget === win) set({ widget: null }); }, { once: true });
    set({ widget: win, error_kind: state.error_kind === "widget" ? null : state.error_kind });
  } catch {
    set({ error_kind: "widget" });
  }
}

/** The open run as the client's overlay card reads it: this browser's live numbers with the
 * site's names and unit prices from the last push. */
export function overlayRun(local: ScreenSummary, p: Priced | null, deaths = 0, exp_lost = 0): RunSummary {
  const pricedLoot = p?.loot || [];
  const loot: LootRow[] = local.loot.map((row, i) => {
    const match = pricedLoot[i];
    const unit = match?.quantity ? (match.value || 0) / match.quantity : 0;
    return { t: row.t, kind: "item", item_id: match?.item_id ?? 0, name: match?.name ?? row.name, quantity: row.quantity,
      unit, basis: match?.basis ?? null, value: unit * row.quantity, priced: !!match?.item_id && unit > 0, notable: false };
  }).sort((a, b) => b.t - a.t);
  const consumables = local.consumables.map((row) => {
    const match = row.item_id != null ? (p?.consumables || []).find((c) => c.item_id === row.item_id) : undefined;
    const unit = match?.used ? (match.cost || 0) / match.used : 0;
    return { item_id: row.item_id ?? 0, name: row.estimated && match?.name ? "≈" + match.name : match?.name ?? null, used: row.used, cost: unit * row.used, remaining: row.remaining, per_hour: null, minutes_left: null };
  });
  const item_value = loot.reduce((n, row) => n + row.value, 0);
  const consume_cost = consumables.reduce((n, row) => n + row.cost, 0);
  const net = local.mesos + item_value - consume_cost;
  const hours = local.active_seconds / 3600;
  const net_per_hour = hours > 0 ? net / hours : null;
  return {
    ...local, status: local.status as RunSummary["status"],
    character: { key: null, name: null, level: local.level, job: null }, job_name: null,
    map_id: p?.map_id ?? null, map_name: p?.map_name ?? null, in_combat: local.status === "active" && !!run && screenFighting(run, Date.now() / 1000),
    kills: 0, kills_per_hour: null, kills_estimated: false, deaths, exp_lost, gaps: 0,
    item_value, consume_cost, mesos_spent: 0, net, net_per_hour, net_per_hour_1m: null, cash_per_hour: null, pending_prices: 0,
    rate_history: local.rate_history.map((point) => ({ ...point, net: net_per_hour ?? 0 })),
    loot, recent: loot.filter((row) => row.item_id), consumables, drops: [], mobs: [], segments: [], buffs: board?.list().map(asBuff) ?? [],
    hp_lost: 0, hp_drops: 0, attack_count: 0, attacks: [], casts: [],
    vitals: local.vitals ? { ...local.vitals, danger: danger(local.vitals.max_hp) } : null,
  };
}

const subscribe = (l: () => void) => { listeners.add(l); return () => { listeners.delete(l); }; };

/** The buffs on now: picture, a bar of the cast left, the time left; red under the warning line. */
/** Whether this page is reading the game window now (its live run is already on screen). */
export function useScreenRecording() {
  return useSyncExternalStore(subscribe, () => state.on, () => state.on);
}

export function BuffStrip({ buffs, big = false }: { buffs: BuffView[]; big?: boolean }) {
  if (!buffs.length) return null;
  return (
    <span className={"grind-buffs" + (big ? " big" : "")} data-screen-buffs>
      {buffs.map((b) => (
        <span key={b.id} className={"grind-buff" + (b.warn ? " warn" : "")} >
          {b.icon ? <img src={b.icon} alt="" /> : <i />}
          <span className="bar"><i style={{ width: `${Math.round((b.share ?? 1) * 100)}%` }} /></span>
          <small>{b.approximate ? "≈" : ""}{buffClock(b.left)}</small>
        </span>
      ))}
    </span>
  );
}

/** Three short steps, shown once and again from 「怎么用」. */
function Guide({ close }: { close(): void }) {
  const words = useWords();
  const [step, setStep] = useState(0);
  const steps = [
    [words("共享游戏窗口", "Share the game window"), words("在弹出框的「窗口」页选冒险岛。画面只在这台电脑上读取，不上传。", "Pick MapleStory on the Window tab. The picture is read on this computer and never uploaded.")],
    [words("打开小组件", "Open the widget"), words("置顶小窗显示经验、收益和血量，拖动边缘调整大小。", "An always-on-top window with EXP, profit and HP; drag its edges to resize.")],
    [words("打怪自动记录", "Grind, it records itself"), words("经验、金币、拾取和药水自动记下，结束后保存。没登录也能用，登录后这一场存进账号。", "EXP, mesos, pickups and potions are recorded and saved at the end. Works signed out; sign in to keep the run.")],
  ];
  const last = step === steps.length - 1;
  return (
    <div className="grind-guide" role="dialog" aria-label={steps[step][0]} data-screen-guide>
      <button className="x" aria-label={words("关闭", "Close")} onClick={close}>×</button>
      <b>{steps[step][0]}</b>
      <p>{steps[step][1]}</p>
      <footer>
        <span>{step + 1} / {steps.length}</span>
        {step > 0 && <button className="btn" onClick={() => setStep(step - 1)}>{words("上一步", "Back")}</button>}
        <button className="btn primary" onClick={() => (last ? close() : setStep(step + 1))} data-screen-guide-next>{last ? words("知道了", "Got it") : words("下一步", "Next")}</button>
      </footer>
    </div>
  );
}

export function ScreenTracker({ csrf: token, signedIn: account }: { csrf: string; signedIn: boolean }) {
  const words = useWords(), { language } = usePreferences(), en = language === "en";
  // Audio starts at capture time, before the widget or settings may mount.
  setTextLanguage(language as Lang);
  const [settings, saveSettings] = useAccountGrindSettings();
  widgetSettings = settings;
  idleSeconds = settings.idle_seconds ?? 90;
  warnSeconds = Math.max(0, settings.buff_warn_seconds ?? 3);
  buffSound = settings.buff_sound !== false;
  hpSound = settings.hp_warn !== false;
  queries = useQueryClient();
  csrf = token;
  signedIn = account;
  const s = useSyncExternalStore(subscribe, () => state, () => state);
  const [guide, setGuide] = useState(() => { try { return !localStorage.getItem(GUIDED); } catch { return false; } });
  useEffect(() => { if (account) void savePending(); }, [account]);
  if (!ScreenCapture.supported()) return null;
  const closeGuide = () => { setGuide(false); try { localStorage.setItem(GUIDED, "1"); } catch { /* private mode */ } };
  const now = Date.now() / 1000;
  const live = run ? summary(run, now) : null;
  const held = !!run?.held;
  const missing = s.miss === "blank" ? words("画面是黑的", "Blank picture") : s.miss === "text" ? words("读不出经验", "EXP not read") : words("找不到状态栏", "No status bar");
  const status = held || run?.idle ? words("已暂停", "Paused") : s.readable === false ? missing : live?.level == null ? words("读取中", "Reading") : words("记录中", "Recording");
  const card = s.widget && !s.widget.closed && live && live.level != null ? overlayRun(live, priced, run?.deaths, run?.exp_lost) : null;
  const overlayLive: Live = { alive_at: now, stale: false, runs: card ? [card] : [], finished: [], recording: true, calibration: [], characters: [] };
  const done = s.finished;
  return (
    <div className={"grind-screen" + (s.on ? " on" : "")} data-grind-screen>
      {!s.on && (
        <div className="grind-screen-step">
          <small>{words("第一步", "Step 1")}</small>
          <b>{words("共享冒险岛窗口", "Share the MapleStory window")}</b>
          <span className="hint">{words("浏览器读经验条、金币、拾取和药水，画面不上传。", "The browser reads EXP, mesos, pickups and potions; nothing is uploaded.")}</span>
        </div>
      )}
      {s.on && <b>{words("一根蕉·蕉记", "Banana · Jiaoji")}</b>}
      {s.on && priced?.map_name && <span className="map" data-screen-map>{priced.map_name}</span>}
      {s.on && live && (
        <span className="stats" data-screen-stats>
          <i className={s.readable === false || held ? "warn" : undefined}>{status}</i>
          {live.level != null && <span>Lv {live.level} <small>{live.exp_percent?.toFixed(2)}%</small></span>}
          <span><small>{words("经验", "EXP")}</small> {big(live.exp_per_hour, en)}<small>/{words("时", "h")}</small></span>
          <span><small>{words("时长", "Length")}</small> {span(live.active_seconds, en)}</span>
          {live.mesos > 0 && <span><small>{words("金币", "Mesos")}</small> +{big(live.mesos, en)}</span>}
          {live.vitals && <span><small>HP</small> {live.vitals.hp}/{live.vitals.max_hp}</span>}
          <BuffStrip buffs={board?.list() ?? []} />
        </span>
      )}
      <span className="actions">
        {s.on ? (
          <>
            <button className="btn" onClick={() => void widget()} data-screen-widget>{words("小组件", "Widget")}</button>
            <button className="btn" onClick={toggle} data-screen-pause>{held ? words("继续", "Resume") : words("暂停", "Pause")}</button>
            <button className="btn" onClick={() => void end()} data-screen-end>{words("结束本场", "End run")}</button>
            <button className="btn" onClick={() => void stop()} data-screen-stop>{words("停止共享", "Stop sharing")}</button>
            {picker && <button className="btn" data-screen-record disabled={held || s.frames === "picking" || s.frames === "saving"} onClick={() => void recordFrames()}>
              {s.frames === "writing" ? words("停止录帧", "Stop frames") : words("本地无损录帧", "Save PNG frames")}
            </button>}
            <button className="btn" disabled={!!s.upload?.busy} onClick={() => void uploadFrame()} data-screen-debug>{s.upload?.busy ? words("上传中…", "Uploading…") : words("上传画面", "Upload frame")}</button>
          </>
        ) : (
          <>
            <button className="btn" onClick={() => setGuide(true)} data-screen-help>{words("怎么用", "How it works")}</button>
            <button className="btn primary" disabled={s.busy} onClick={() => void start()} data-screen-start>{words("共享游戏窗口", "Share game window")}</button>
          </>
        )}
      </span>
      {guide && !s.on && <Guide close={closeGuide} />}
      {done && (
        <p className="grind-screen-done" data-screen-done>
          <span>{words("这一场", "This run")} {span(done.active_seconds ?? 0, en)} · {words("经验", "EXP")} {big(done.exp_per_hour ?? null, en)}/{words("时", "h")} · {words("净收益", "Net")} {signed(done.net ?? null, en)}</span>
          {!account && <SiteLink className="btn primary" href="/account">{words("登录保存这一场", "Sign in to keep it")}</SiteLink>}
        </p>
      )}
      {s.on && s.readable === false && s.miss === "blank" && !held && <p className="error" data-screen-blank>{words("共享到的画面是黑的：游戏请改成窗口模式，或改为共享整个屏幕。", "The shared picture is blank: run the game windowed, or share the whole screen.")}</p>}
      {s.frames === "writing" && <p>{words("正在保存共享画面到本机，约 1 GB/分钟。", "Saving shared frames locally, about 1 GB/min.")}</p>}
      {s.frames === "saving" && <p>{words("正在写入剩余画面…", "Finishing frames…")}</p>}
      {s.frames === "failed" && <p className="error">{words("录帧中断，请检查目录权限、磁盘空间和写入速度。", "Recording interrupted. Check permissions, free space and disk speed.")}</p>}
      {typeof s.frames === "number" && <p data-screen-saved>{words("本地已保存", "Frames saved locally")} {s.frames}</p>}
      {s.on && s.upload?.id && <p data-screen-uploaded>{words("画面已上传，编号", "Frame uploaded, id")} {s.upload.id}</p>}
      {s.on && s.upload?.failed && <p className="error">{words("画面上传失败，请稍后再试。", "Couldn't upload the frame; try again later.")}</p>}
      {s.on && live?.consumables.some(c => c.estimated) && <p>{words("非快捷栏柠檬用量根据 MP 恢复估算。", "Off-bar lemon use estimated from MP recovery.")}</p>}
      {s.on && s.blocked && <p className="error" data-screen-blocked>{words("拾取消息被遮挡，请移开悬浮窗或鼠标。", "Move the widget or pointer away from the pickup messages.")}</p>}
      {s.error_kind === "save" && <p className="error">{words("没能保存这一场；网站会在 15 分钟后按最后一次同步保存。", "Couldn't save the run; the site keeps its last synced state after 15 minutes.")}</p>}
      {s.error_kind === "reader" && <p className="error">{s.error}</p>}
      {s.error_kind === "widget" && <p className="error">{words("打不开小组件，请允许浏览器弹出窗口后重试。", "Couldn't open the widget; allow pop-ups and try again.")}</p>}
      {s.widget && !s.widget.closed && <GrindWidget win={s.widget} live={overlayLive} settings={settings} notice={s.blocked ? words("拾取消息被挡，请移开窗口或鼠标", "Move the widget or pointer off the messages") : null} toggleSound={() => saveSettings({ buff_sound: !buffSound })} command={(action) => (action === "end" ? void end() : toggle())} />}
    </div>
  );
}
