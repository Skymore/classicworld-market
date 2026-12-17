//! Bounded, live-only presentation. Replay and synthetic tests never speak.
use crate::{business::Stats, prices::Book};
use std::sync::mpsc::{self, SyncSender};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
// The overlay already speaks drops and Buff warnings on its one-second poll.
// Use native speech for headless capture or if the WebView stops responding.
static LAST_OVERLAY: Mutex<Option<Instant>> = Mutex::new(None);
pub fn overlay_poll() {
    *LAST_OVERLAY.lock().unwrap() = Some(Instant::now());
}
fn overlay_speaking(last: Option<Instant>, now: Instant) -> bool {
    last.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(3))
}
#[test]
fn speech_fallback() {
    let now = Instant::now();
    assert!(!overlay_speaking(None, now));
    assert!(overlay_speaking(Some(now), now + Duration::from_secs(2)));
    assert!(!overlay_speaking(Some(now), now + Duration::from_secs(3)));
}
fn speaker() -> SyncSender<String> {
    let (tx, rx) = mpsc::sync_channel::<String>(4);
    std::thread::spawn(move || {
        use windows::{
            core::PCWSTR,
            Win32::{Media::Speech::*, System::Com::*},
        };
        // The COM voice lives and is released on this thread only. Mark all
        // market names as plain text, never speech markup.
        unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
                return;
            }
            if let Ok(voice) = CoCreateInstance::<_, ISpVoice>(&SpVoice, None, CLSCTX_INPROC_SERVER)
            {
                for msg in rx {
                    let _ = voice.Speak(
                        PCWSTR(crate::wide(&msg).as_ptr()),
                        SPF_IS_NOT_XML.0 as u32,
                        None,
                    );
                }
            }
            CoUninitialize();
        }
    });
    tx
}
pub fn tier(id: u32, price: Option<f64>, tiers: bool) -> u8 {
    let shown = id / 1_000_000 == 1 || matches!(id / 10000, 204 | 207 | 233);
    if !tiers {
        return if shown || price.is_some_and(|n| n >= 500000.) {
            2
        } else {
            0
        };
    }
    let Some(v) = price else {
        return if shown { 2 } else { 0 };
    };
    if v > 1000000. {
        5
    } else if v >= 500000. {
        4
    } else if v >= 100000. {
        3
    } else if v >= 30000. {
        2
    } else {
        u8::from(shown)
    }
}
pub struct Display {
    pub(crate) book: Book,
    prices: crate::prices::Refresh,
    voice: Option<SyncSender<String>>,
    recent: String,
    until: f64,
}
impl Display {
    pub fn new() -> Self {
        Self {
            book: Book::load(),
            prices: Default::default(),
            voice: None,
            recent: String::new(),
            until: 0.,
        }
    }
    fn say(&mut self, msg: String) {
        let _ = self.voice.get_or_insert_with(speaker).try_send(msg);
    }
    pub fn render(&mut self, s: &mut Stats, t: f64, buffs: &[i32], out: &mut String) {
        self.prices.poll(s, &mut self.book, t);
        let rules = &s.rules;
        let field = |key: &str| rules.overlay.fields.iter().any(|f| f == key);
        let has_overlay = overlay_speaking(*LAST_OVERLAY.lock().unwrap(), Instant::now());
        if rules.buff_sound && !(has_overlay && field("buffs")) {
            for id in buffs
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
            {
                let message = if id < 0 {
                    format!("{} 已结束", self.book.name(id.unsigned_abs()))
                } else if crate::details::proc(id as u32) {
                    format!("{} 已触发", crate::assist::name(id))
                } else {
                    format!("请补充 {}", crate::assist::name(id))
                };
                self.say(message);
            }
        }
        while let Some((id, qty, party)) = s.alerts.pop_front() {
            if party && !rules.drop_party
                || qty != 0
                    && rules
                        .override_for(id, false)
                        .is_some_and(|(_, v)| v == "不计入")
            {
                continue;
            }
            let price = if qty == 0 {
                self.book.ground_price(id, None)
            } else {
                self.book.price(id, false)
            };
            let stars = tier(
                id,
                if rules.drop_tiers || qty == 0 {
                    price
                } else {
                    price.map(|p| p * qty as f64)
                },
                rules.drop_tiers,
            );
            if stars == 0 || stars == 1 && qty != 0 {
                continue;
            }
            let what = if qty > 0 {
                "拾取"
            } else if party {
                "队友掉落"
            } else {
                "掉落"
            };
            let name = self.book.name(id);
            if stars >= 2 && rules.drop_voice && !has_overlay {
                self.say(format!("{what} {name}"))
            }
            self.recent = format!(
                "{what} {} {name}    {}",
                if rules.drop_tiers {
                    "★".repeat(stars as usize)
                } else {
                    String::new()
                },
                price.map_or("缺价".into(), |p| format!("{p:.0}"))
            );
            self.until = t + 8.;
        }
        if self.until > t {
            out.push_str(&format!("\r\n{}", self.recent))
        }
        let Some(run) = s.current_run(t) else { return };
        let mut hud = Vec::new();
        if field("time") {
            hud.push(format!("有效 {:.0} 秒", run.active))
        }
        if field("exp_rate") {
            hud.push(if run.active >= 30. {
                format!("经验/时 {:.0}", run.net_exp() as f64 * 3600. / run.active)
            } else {
                "经验/时 —".to_owned()
            })
        }
        if field("level") {
            hud.push(format!(
                "等级 {}  职业 {}",
                run.level.unwrap_or(0),
                run.job.unwrap_or(0)
            ))
        }
        if field("kills") {
            hud.push(format!("击杀 {}", run.kills))
        }
        if field("dps") {
            let dps = run
                .team
                .local_dps(t)
                .filter(|_| s.phase(run.ledger_id()) == Some(true));
            hud.push(dps.map_or_else(|| "伤害/秒 —".to_owned(), |v| format!("伤害/秒 {v:.0}")))
        }
        if field("potions") {
            hud.push(format!("消耗 {}", run.used))
        }
        if field("profit") || rules.performance.enabled {
            let (loot, cost, missing) = self.book.value(&run, s);
            if field("profit") {
                hud.push(format!(
                    "净收益 {:.0}  缺价 {missing}",
                    run.mesos as f64 + loot - cost - run.mesos_spent as f64
                ))
            }
            if rules.performance.enabled {
                hud.push(format!(
                    "绩效 {:.2}",
                    rules.performance.points(
                        run.net_exp(),
                        run.mesos,
                        loot,
                        self.book.basic(&run),
                        cost,
                        run.active
                    )
                ))
            }
        }
        if field("buffs") && !buffs.is_empty() {
            hud.push(format!(
                "即将到期 {}",
                buffs
                    .iter()
                    .map(|v| crate::assist::name(*v))
                    .collect::<Vec<_>>()
                    .join(" ")
            ))
        }
        if field("recent") && self.until > t {
            hud.push(self.recent.clone())
        }
        let cols = match rules.overlay.layout.as_str() {
            "rail" => 1,
            "compact" => 4,
            _ => 2,
        };
        for pair in hud.chunks(cols) {
            out.push_str("\r\n· ");
            out.push_str(&pair.join("    "))
        }
    }
}
#[test]
fn tier_thresholds() {
    for (n, t) in [
        (29999., 1),
        (30000., 2),
        (100000., 3),
        (500000., 4),
        (1000000., 4),
        (1000001., 5),
    ] {
        assert_eq!(tier(1000001, Some(n), true), t)
    }
    assert_eq!(tier(4000000, None, true), 0);
    assert_eq!(tier(2040000, None, true), 2);
}
