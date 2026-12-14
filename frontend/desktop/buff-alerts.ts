// Shared by the packet overlay and the browser capture. The caller supplies
// the observation clock, combat state and playback functions.
const ITEM_LATE = 1;   // grind_autobuff.ITEM_LATE: an item buff is used this long after the server ends it
export const AGAIN = 10;      // a warning is said once more this long after, if nothing was cast

type AlertBuff = {
  source: number; name: string | null; left: number; item_id: number | null;
  proc?: boolean; on?: number | null; ending?: boolean; uncertain?: boolean;
};
type Announce = (source: number, name: string | null) => void;

export class BuffAlerts {
  private warned = new Map<number, { ends: number; at: number; times: number; name: string | null }>();
  private items = new Map<number, { ends: number; name: string | null; at?: number }>();
  private procs: Map<number, number> | null = null;

  push(buffs: AlertBuff[], now: number, warn: number, fighting: boolean, say: Announce, chime: Announce) {
    // A Final Attack is announced each time it turns on (the server's `on` time, which
    // also catches a cancel and a new one between two state writes), not on every refresh.
    const first = this.procs === null, announced = this.procs ??= new Map();
    for (const b of buffs) {
      if (!b.proc || b.left <= 0 || !b.on || announced.get(b.source) === b.on) continue;
      announced.set(b.source, b.on);
      if (!first && fighting) chime(b.source, b.name);
    }
    // Each warning is said twice: again AGAIN seconds later if the buff was not cast (or
    // used) again by then. Final Attacks are never warned.
    const on = (source: number) => buffs.find(b => b.source === source && (b.left > 0 || b.ending));
    // An item buff ends when it leaves the list: the server's cancel (or ITEM_WAIT after its nominal end).
    for (const b of buffs) if (b.item_id && (b.left > 0 || b.ending)) this.items.set(b.source, { ends: now, name: b.name });
    for (const [source, item] of this.items) {
      if (on(source)) continue;   // still on, or used again
      if (now - item.ends > ITEM_LATE + AGAIN + 30) { this.items.delete(source); continue; }
      if (!fighting) continue;
      if (item.at === undefined && now - item.ends >= ITEM_LATE) { item.at = now; say(source, item.name); }
      else if (item.at !== undefined && now - item.at >= AGAIN) { this.items.delete(source); say(source, item.name); }
    }
    for (const b of buffs) {
      if (b.proc || b.item_id || b.uncertain || !fighting || warn <= 0) continue;
      // The end time drifts by a second between state writes; one warning per cast.
      const ends = now + b.left, said = this.warned.get(b.source);
      if (b.left > 0 && b.left <= warn && (said === undefined || Math.abs(said.ends - ends) > 5)) {
        this.warned.set(b.source, { ends, at: now, times: 1, name: b.name });
        say(b.source, b.name);
      }
    }
    for (const [source, said] of this.warned) {
      const current = on(source);
      if (current && Math.abs(now + current.left - said.ends) > 5) { this.warned.delete(source); continue; }   // cast again
      if (said.times >= 2 || now - said.at > AGAIN + 30) continue;
      if (fighting && now - said.at >= AGAIN) { said.times = 2; say(source, said.name); }
    }
  }
}
