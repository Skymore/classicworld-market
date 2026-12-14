// Grind tracker data from grind_desktop.GrindService (window.pywebview.api.grind)
// and its overlay (window.pywebview.api.state). Shapes follow grind_tracker.summarize.
import { language, tr } from './i18n';

export interface LootRow {
  alert?: boolean;
  /** 掉落分级提醒 on: stars (0-5) by its unit price; absent while off. */
  tier?: number;
  t: number; kind: string; item_id: number; name: string | null; quantity: number;
  priced?: boolean; unit: number; basis: string | null; value: number; stats?: { key: string; value: number }[] | null; notable: boolean;
  /** 物品排除: left out of the run's money (value 0, basis 不计入). */
  excluded?: boolean;
}
export interface Consumable { item_id: number; name: string | null; used: number; cost?: number; acquired?: number; remaining: number | null; per_hour: number | null; minutes_left: number | null;
  /** 物品排除: its use costs nothing in the run's money. */
  excluded?: boolean }
/** 物品排除: item IDs left out of a run's loot value / consumable cost (grind_tracker.Exclusions). */
export interface Exclusions { loot: number[]; used: number[] }
export type ExcludeKind = keyof Exclusions;
/** A valuable item that just fell for this character or its party (grind_tracker.ground_drop). */
export interface GroundDrop { t: number; object: number; item_id: number; name: string | null; value: number | null; by?: 'me' | 'party' | null; by_name?: string | null;
  gone?: number; how?: 'expired' | 'gone' | 'picked' | 'pet'; taker?: 'me' | 'party' | 'other' | null; taker_name?: string | null;
  /** false when the overlay neither pops it up nor announces it (a party kill with drop_party off, a
   * one-star drop); `listed` false: not on the ground list either. Older clients send neither: shown. */
  alert?: boolean; listed?: boolean;
  /** 掉落分级提醒 on: stars (1-5) by its unit price; absent while off. */
  tier?: number }
/** The player's own pet (grind_pets.view): fullness 0-100, out or back in the bag. */
export interface Pet { serial: string; item_id: number; name: string | null; level: number | null; fullness: number | null; out: boolean; hungry: boolean }
export interface Buff { icon?: string; approximate?: boolean; source: number; name: string | null; seconds: number; total: number; item_id: number | null; pinned?: boolean; proc?: boolean; on?: number | null; ending?: boolean }
export interface CombatRow {
  dps_5m?: number | null; kills_5m?: number; exp_received_5m?: number | null; kill_exp_5m?: number | null; exp_contribution_5m?: number | null; exp_yield_5m?: number | null;
  character_id: number; name: string | null; self: boolean; away: boolean; partial: boolean;
  kill_exp?: number | null; exp_received?: number | null; exp_contribution?: number | null; exp_yield?: number | null;
  damage: number | null; dps: number | null; average_dps: number | null; kills: number; hits: number;
}
export interface Segment { map_id: number; level: number | null; job: number | null; started_at: number; active_seconds: number; exp: number; kills: number; mesos: number }
export interface RunSummary {
  /** Valuable drops for the player or its party this run, dearest first (grind_tracker.finds). */
  finds?: { t: number; item_id: number; name: string | null; value: number | null; by?: 'me' | 'party' | null; by_name?: string | null }[];
  id: string; status: 'active' | 'paused' | 'ended'; pause_reason: string | null; in_combat?: boolean; channel_change?: string[];
  vitals?: { hp: number; max_hp: number; mp: number | null; max_mp: number | null; danger: number } | null;
  character: { key: unknown; name: string | null; level: number | null; job: number | null };
  job_name: string | null; level: number | null; level_start: number | null; exp_now: number | null; exp_percent: number | null;
  map_id: number | null; map_name?: string | null; started_at: number; ended_at: number | null;
  active_seconds: number; idle_seconds: number;
  exp: number; exp_per_hour: number | null; exp_per_hour_5m: number | null; exp_per_hour_1m: number | null;
  percent_per_hour: number | null; eta_seconds: number | null;
  kills: number; kills_per_hour: number | null; kills_estimated: boolean; deaths: number; exp_lost: number; gaps: number;
  mesos: number; item_value: number; consume_cost: number; mesos_spent: number; net: number; basic_value?: number;
  net_per_hour: number | null; net_per_hour_1m?: number | null; rate_history?: { t: number; clock?: number; exp: number; net: number }[]; cash_per_hour: number | null; pending_prices: number;
  loot?: LootRow[]; recent?: LootRow[]; consumables: Consumable[]; drops: { item_id: number; name: string | null; quantity: number }[];
  mobs: { mob_id: number; kills: number; name: string; attack_samples?: number; attack_distribution?: { attacks: number; kills: number }[] }[]; segments: Segment[];
  buffs: Buff[]; pets?: Pet[]; hp_lost: number; hp_drops: number;
  timeline?: { start: number; bucket: number; last?: number; first?: number; step?: number; window?: number; exp: number[]; net: number[]; times?: number[]; mesos?: number[]; basic?: number[]; cost?: number[]; other?: number[] };
  share_url?: string | null;
  attack_count: number; attacks: { skill: number; name: string; count: number; follow_up?: boolean }[]; casts: { skill: number; name: string; count: number }[];
  damage?: number | null; dps?: number | null; average_dps?: number | null;
  combat?: CombatRow[]; party_known?: boolean | null;
  /** 物品排除: the lists this record's money leaves out (an ended record keeps the ones it ended
   * with) and those items' names. Absent from records saved before the feature. */
  excluded?: Exclusions; item_names?: Record<string, string | null>;
}
export interface Live {
  alive_at: number; stale: boolean; runs: RunSummary[]; finished: RunSummary[]; recording: boolean;
  calibration: { label: string; state: string }[];
  characters: { name: string | null; level: number | null; job: number | null; map_id: number | null; buffs: Buff[]; pets?: Pet[]; drops?: GroundDrop[] }[];
  protocol_warning?: boolean;
}
export interface OverlaySettings {
  enabled: boolean; layout: 'slim' | 'compact' | 'standard' | 'detailed' | 'rail' | 'big'; theme: 'dark' | 'market' | 'cute' | 'maple'; opacity: number; scale: number;
  hide_in_capture: boolean; stream?: boolean; mouse_through?: boolean; x: number | null; y: number | null; fields: string[];
}
export interface GrindSettings {
  enabled: boolean; record_frames: boolean; upload: boolean; idle_seconds: number; end_after_seconds: number;
  start_events: number; start_window: number; price_basis: 'typical' | 'npc' | 'none';
  count_mesos_spent: boolean; min_upload_seconds: number; overlay: OverlaySettings;
  /** A change of grinding map starts a new record; one shorter than this goes back into the one before. */
  min_record_seconds?: number;
  buff_warn_seconds: number; buff_warn_version?: number; buff_sound: boolean; hp_warn?: boolean; auto_buff: boolean; auto_potion: boolean; hotkeys: Record<HotkeyAction, string>;
  /** 绩效模式: 积分 = 经验/1万 × exp_per_10k + 收益（金币 + 基础掉落价值）/1万 × income_per_10k. */
  performance?: { enabled: boolean; exp_per_10k: number; income_per_10k: number; cost_per_10k?: number; per_hour?: number; other_per_10k?: number };
  /** 物品排除: item IDs whose loot counts no value / whose use counts no cost (at most 100 each). */
  exclude_enabled?: boolean; exclude_loot?: number[]; exclude_used?: number[];
  /** Whether drops from a party member's kills alert too (default true). */
  drop_party?: boolean;
  /** 掉落分级提醒: drops alert in one to five stars by unit price (default true). */
  /** 掉落语音提醒: chime and spoken name of a valuable drop (default true). */
  drop_voice?: boolean;
  drop_tiers?: boolean;
}

/** The settings change that adds (`exclude`) or takes back `item` in one exclusion list. */
export function exclusionChange(settings: GrindSettings, kind: ExcludeKind, item: number, exclude: boolean) {
  const key = kind === 'loot' ? 'exclude_loot' : 'exclude_used';
  const now = settings[key] ?? [];
  const next = exclude ? [...new Set([...now, item])].sort((a, b) => a - b) : now.filter(id => id !== item);
  return { [key]: next } as Pick<GrindSettings, 'exclude_loot' | 'exclude_used'>;
}
export type HotkeyAction = 'overlay' | 'pause' | 'end';
export interface GrindState {
  live: Live | null; settings: GrindSettings; calibrating: boolean;
  calibration: { at: number; files: number; bytes: number; summary: { label: string; state: string }[] } | null;
  hotkey_errors?: Partial<Record<HotkeyAction, 'invalid' | 'taken'>>;
}

type Api = { grind?(name: string, value?: unknown): Promise<any>; state?(): Promise<any>; scale?(value: number): Promise<number>; fit?(height: number): Promise<unknown>; toggle?(name: string): Promise<boolean>; command?(action: string): Promise<boolean>; update?(): Promise<boolean>; regions?(regions: unknown[]): Promise<boolean> };
const api = () => ((window as { pywebview?: { api?: Api } }).pywebview?.api ?? null) as Api | null;
export const grind = (name: string, value?: unknown) => {
  const bridge = api();
  if (!bridge?.grind) return Promise.reject(new Error('unavailable'));
  return bridge.grind(name, value);
};
export const overlayState = () => {
  const bridge = api();
  if (!bridge?.state) return Promise.reject(new Error('unavailable'));
  return bridge.state() as Promise<{ live: Live | null; settings: GrindSettings; language?: 'zh' | 'en' | 'ko' | 'system'; update?: ClientUpdate | null }>;
};
/** A client update the collector window offers: ready_to_update, requested, restarting, … */
export interface ClientUpdate { state: string | null; version: string | null }
/** The overlay's update button: the collector window's own "update to vX". */
export const overlayUpdate = () => api()?.update?.() ?? Promise.reject(new Error('unavailable'));
/** Where the overlay's buttons are (CSS px): the client reads clicks from the system mouse. */
export const overlayRegions = (regions: unknown[]) => api()?.regions?.(regions) ?? Promise.reject(new Error('unavailable'));
/** The overlay's corner grip: the size the user dragged to. */
export const overlayScale = (value: number) => api()?.scale?.(value) ?? Promise.reject(new Error('unavailable'));
/** The card's height in CSS pixels; the overlay window takes it. */
export const overlayFit = (height: number) => api()?.fit?.(height) ?? Promise.reject(new Error('unavailable'));
/** The overlay's own switches; resolves to the new value. */
export const overlayCommand = (action: 'toggle' | 'end') => api()?.command?.(action) ?? Promise.reject(new Error('unavailable'));
export const overlayToggle = (name: 'buff_sound') => api()?.toggle?.(name) ?? Promise.reject(new Error('unavailable'));

/** 1.2万 / 3.4亿 in Chinese and Korean, 12K / 3.4M / 1.2B in English. */
export function big(value: number | null | undefined) {
  if (value == null || !Number.isFinite(value)) return '—';
  const sign = value < 0 ? '-' : '', n = Math.abs(value);
  const one = (x: number) => (x >= 100 ? String(Math.round(x)) : (Math.round(x * 10) / 10).toFixed(1).replace(/\.0$/, ''));
  if (language() === 'en') {
    if (n >= 1e9) return sign + one(n / 1e9) + 'B';
    if (n >= 1e6) return sign + one(n / 1e6) + 'M';
    if (n >= 1e4) return sign + one(n / 1e3) + 'K';
    return sign + Math.round(n).toLocaleString('en-US');
  }
  if (n >= 1e8) return sign + one(n / 1e8) + tr('亿', '億');
  if (n >= 1e4) return sign + one(n / 1e4) + tr('万', '만');
  return sign + (language() === 'zh' ? String(Math.round(n)) : Math.round(n).toLocaleString('en-US'));
}

/** "1:02:03" or "12:03". */
export function clock(seconds: number | null | undefined) {
  if (seconds == null || !Number.isFinite(seconds)) return '—';
  const s = Math.max(0, Math.round(seconds)), h = Math.floor(s / 3600);
  return `${h ? `${h}:` : ''}${String(Math.floor(s / 60) % 60).padStart(h ? 2 : 1, '0')}:${String(s % 60).padStart(2, '0')}`;
}

/** "2小时41分" / "2h 41m" for ETAs. */
export function duration(seconds: number | null | undefined) {
  if (seconds == null || !Number.isFinite(seconds) || seconds < 0) return '—';
  const m = Math.round(seconds / 60), h = Math.floor(m / 60);
  if (h >= 100) return tr('很久', 'a long time');
  return h ? tr(`${h}小时${m % 60}分`, `${h}h ${m % 60}m`) : tr(`${m}分钟`, `${m}m`);
}

export const percent = (value: number | null | undefined, digits = 2) =>
  value == null || !Number.isFinite(value) ? '—' : `${value.toFixed(digits)}%`;

export const STAT_LABELS: Record<string, [string, string]> = {
  str: ['力量', 'STR'], dex: ['敏捷', 'DEX'], int: ['智力', 'INT'], luk: ['运气', 'LUK'], hp: ['HP', 'HP'], mp: ['MP', 'MP'],
  weapon_attack: ['攻击', 'ATT'], magic_attack: ['魔攻', 'M.ATT'], accuracy: ['命中', 'ACC'], avoid: ['回避', 'AVOID'],
  speed: ['速度', 'Speed'], jump: ['跳跃', 'Jump'], critical_rate: ['暴击率', 'Crit'], critical_damage: ['暴伤', 'Crit dmg'],
};
/** "攻+3 敏+2": a dropped piece's non-defence attributes. */
export function statLine(stats: { key: string; value: number }[] | null | undefined) {
  return (stats || []).filter(s => STAT_LABELS[s.key]).map(s => `${tr(...STAT_LABELS[s.key])}+${s.value}`).join(' ');
}

/** Why a channel change would help, from the client (grind_tracker.channel_change). */
const CHANNEL_REASONS: Record<string, [string, string]> = {
  capture: ['游戏数据中断，记录已暂停', 'game data lost, recording paused'],
  keys: ['读不到键位，自动加 Buff 和喝药已暂停', 'no key table, auto buff and potions are off'],
  identity: ['击杀暂按经验估算', 'kills estimated from EXP'],
  attacks: ['看不到攻击数据，DPS 和技能统计缺失', 'no attack data, DPS and skills missing'],
  bags: ['读不到背包，战利品和消耗没在记', 'bags unknown, loot and consumables not counted'],
};
/** "请换一次频道：…" when a channel change would fix something, else null. */
export function channelPrompt(run: { channel_change?: string[] } | null | undefined) {
  const reasons = (run?.channel_change || []).map(code => CHANNEL_REASONS[code]).filter(Boolean);
  if (!reasons.length) return null;
  return tr('请换一次频道：', 'Change channel once: ') + reasons.map(r => tr(r[0], r[1])).join(tr('；', '; '));
}
export const PAUSE_LABELS: Record<string, [string, string]> = {
  map: ['离开地图', 'Left the map'], manual: ['手动暂停', 'Paused by you'], idle: ['空闲', 'Idle'], disconnect: ['连接中断', 'Disconnected'], end: ['已结束', 'Ended'],
};
export function statusLabel(run: RunSummary) {
  if (run.status === 'active') return tr('记录中', 'Recording');
  if (run.status === 'ended') return tr('已结束', 'Ended');
  return tr(...(PAUSE_LABELS[run.pause_reason || ''] || ['已暂停', 'Paused']));
}
export const mapLabel = (run: { map_name?: string | null; map_id: number | null }) =>
  run.map_name || (run.map_id != null ? tr(`地图 ${run.map_id}`, `Map ${run.map_id}`) : '—');

/** Buffs of the open run, else of the first character (buffs also run in town). */
export function currentBuffs(live: Live | null): Buff[] {
  const run = live?.runs?.[0];
  return (run?.buffs?.length ? run.buffs : live?.characters?.[0]?.buffs) || [];
}
/** Live buffs, plus pinned ones that ran out (shown greyed until recast). An item buff
 * counted down to 0 here stays as ending until the client's state drops it: it ends on
 * the server's cancel, often seconds later, and leaving the list between two state
 * writes announced it early, then again at the real end (2026-11-15: 速度药水 twice).
 * Only a row the state still counts down (seconds > 0): a pinned one that ran out comes
 * with 0 and is over; taking it for ending kept it on 将结束, never announced (v0.7.80). */
export const shownBuffs = (live: Live | null) =>
  currentBuffs(live).map(b => {
    const left = buffLeft(b, live);
    return { ...b, left, ending: b.ending || (!!b.item_id && b.seconds > 0 && left <= 0) };
  }).filter(b => b.left > 0 || b.pinned || b.ending);
/** Seconds left now: the state is written each second, so count down locally in between. */
export const buffLeft = (buff: Buff, live: Live | null) =>
  Math.max(0, buff.seconds - (live ? Date.now() / 1000 - live.alive_at : 0));

/** Points of a run's timeline as hourly rates. Rolling (step and window): each point is
 * the minute before it, every 10 s or so. Older runs: whole-minute buckets. */
export function timelineRates(line: { start: number; bucket: number; last?: number; first?: number; step?: number; window?: number; exp: number[]; net: number[]; times?: number[] }): { t: number; clock?: number; exp: number; net: number }[] {
  if (line.window && line.step) {
    // t: the run's time with pauses left out (the chart's x); times: the wall clock, sent
    // when there were pauses, for the time labels.
    const first = line.first ?? line.start + line.window, window = line.window;
    return line.exp.map((exp, i) => ({ t: Math.min(first + i * line.step!, first + (line.exp.length - 1) * line.step!), clock: line.times?.[i], exp: exp * 3600 / window, net: (line.net[i] || 0) * 3600 / window }));
  }
  return line.exp.map((exp, i) => {
    const span = i === line.exp.length - 1 && line.last ? line.last : line.bucket;
    return { t: line.start + (i + .5) * line.bucket, exp: exp * 3600 / span, net: (line.net[i] || 0) * 3600 / span };
  });
}
