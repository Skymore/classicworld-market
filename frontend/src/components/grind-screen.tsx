// 网页读屏 on the 刷图 page: share the game window, the browser reads the status bar (level and
// EXP %), and the run is pushed to the account like a client's (live view, watch link, history).
// The recording lives in this module, not in the component: moving around the site keeps it going.
import { useSyncExternalStore } from "react";
import { useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useWords, usePreferences } from "../providers";
import { big, span } from "./grind-run";
import { ScreenCapture, addEvents, addMapTitle, addQuickslot, addReading, endRun, startRun, summary, type ScreenRun } from "../lib/grind-screen";
import "./grind-screen.css";

/** The open run is pushed this often (the live view refreshes every 10 s). */
const PUSH_MS = 10_000;
/** Shorter runs are dropped instead of kept as history. */
const MIN_SECONDS = 60;

type State = { on: boolean; busy: boolean; readable: boolean | null; error: string | null; error_kind: "save" | "reader" | null; tick: number };

let state: State = { on: false, busy: false, readable: null, error: null, error_kind: null, tick: 0 };
let capture: ScreenCapture | null = null;
let run: ScreenRun | null = null;
let csrf = "";
let queries: QueryClient | null = null;
let timer: ReturnType<typeof setInterval> | null = null;
const listeners = new Set<() => void>();

function set(next: Partial<State>) {
  state = { ...state, ...next };
  listeners.forEach((l) => l());
}

async function post(url: string, body: unknown) {
  const response = await fetch(url, { method: "POST", credentials: "same-origin",
    headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf }, body: JSON.stringify(body) });
  if (!response.ok) throw new Error(String(response.status));
  return response.json();
}

function refresh() {
  void queries?.invalidateQueries({ queryKey: ["grind-live"] });
  void queries?.invalidateQueries({ queryKey: ["grind-runs"] });
}

const leave = (e: BeforeUnloadEvent) => { e.preventDefault(); };

async function stop() {
  const current = run;
  capture?.stop();
  capture = null;
  run = null;
  if (timer) clearInterval(timer);
  timer = null;
  removeEventListener("beforeunload", leave);
  set({ on: false, readable: null });
  if (!current) return;
  const now = Date.now() / 1000;
  const done = summary(endRun(current, now), now);
  set({ busy: true });
  try {
    if (done.active_seconds >= MIN_SECONDS && current.level != null) await post("/api/v1/grind/screen/run", { run: done });
    else await post("/api/v1/grind/screen/live", { runs: [] });
    refresh();
  } catch {
    set({ error_kind: "save" });
  } finally { set({ busy: false }); }
}

async function start() {
  set({ error: null, error_kind: null });
  const next = new ScreenCapture({
    onStep: (step) => {
      if (!run) return;
      const now = Date.now() / 1000;
      addReading(run, step.reading, now);
      addEvents(run, step.events, now);
      addQuickslot(run, step.quickslot, now);
      addMapTitle(run, step.map_title);
      set({ readable: !!step.reading, tick: state.tick + 1 });
    },
    onEnded: () => void stop(),
    onError: (message) => set({ error: message, error_kind: "reader" }),
  });
  try {
    await next.start();
  } catch (e) {
    // NotAllowedError: the picker was cancelled.
    if ((e as Error)?.name !== "NotAllowedError") set({ error: String((e as Error)?.message || e), error_kind: "reader" });
    return;
  }
  capture = next;
  run = startRun(Date.now() / 1000);
  timer = setInterval(() => {
    if (run && run.level != null) {
      post("/api/v1/grind/screen/live", { runs: [summary(run, Date.now() / 1000)] })
        .then(() => void queries?.invalidateQueries({ queryKey: ["grind-live"] }))
        .catch(() => { /* the next push retries */ });
    }
    set({ tick: state.tick + 1 });
  }, PUSH_MS);
  addEventListener("beforeunload", leave);
  set({ on: true, readable: null });
}

const subscribe = (l: () => void) => { listeners.add(l); return () => { listeners.delete(l); }; };

export function ScreenTracker({ csrf: token }: { csrf: string }) {
  const words = useWords(), { language } = usePreferences(), en = language === "en";
  queries = useQueryClient();
  csrf = token;
  const s = useSyncExternalStore(subscribe, () => state, () => state);
  if (!ScreenCapture.supported()) return null;
  const live = run ? summary(run, Date.now() / 1000) : null;
  const status = s.readable === false ? words("找不到状态栏", "No status bar") : live?.level == null ? words("读取中", "Reading") : words("记录中", "Recording");
  return (
    <div className={"grind-screen" + (s.on ? " on" : "")} data-grind-screen>
      <b>{words("网页读屏", "Screen reader")}</b>
      {s.on && live?.map_titles[0] && <span className="map" data-screen-map>{live.map_titles[0].name}</span>}
      {!s.on && <span className="hint">{words("共享游戏窗口，浏览器读经验条记录这一场，画面不上传。", "Share the game window; the browser reads the EXP bar. The picture is not uploaded.")}</span>}
      {s.on && live && (
        <span className="stats" data-screen-stats>
          <i className={s.readable === false ? "warn" : undefined}>{status}</i>
          {live.level != null && <span>Lv {live.level} <small>{live.exp_percent?.toFixed(2)}%</small></span>}
          <span><small>{words("经验", "EXP")}</small> {big(live.exp_per_hour, en)}<small>/{words("时", "h")}</small></span>
          <span><small>{words("时长", "Length")}</small> {span(live.active_seconds, en)}</span>
          {live.mesos > 0 && <span><small>{words("金币", "Mesos")}</small> +{big(live.mesos, en)}</span>}
          {live.vitals && <span><small>HP</small> {live.vitals.hp}/{live.vitals.max_hp}</span>}
        </span>
      )}
      {s.on
        ? <button className="btn" onClick={() => void stop()} data-screen-stop>{words("结束", "Stop")}</button>
        : <button className="btn primary" disabled={s.busy} onClick={() => void start()} data-screen-start>{words("共享游戏窗口", "Share game window")}</button>}
      {s.error_kind === "save" && <p className="error">{words("没能保存这一场；网站会在 15 分钟后按最后一次同步保存。", "Couldn't save the run; the site keeps its last synced state after 15 minutes.")}</p>}
      {s.error_kind === "reader" && <p className="error">{s.error}</p>}
    </div>
  );
}
