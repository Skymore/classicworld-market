//! Per-user settings. Read old preferences only when there is no native file, or on explicit import.
//! Only the documented fields are serialized; never copy unknown/private data.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::{Arc, LazyLock, RwLock},
};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Overlay {
    pub enabled: bool,
    pub layout: String,
    pub theme: String,
    pub opacity: f64,
    pub scale: f64,
    pub hide_in_capture: bool,
    pub stream: bool,
    pub mouse_through: bool,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub fields: Vec<String>,
}
impl Default for Overlay {
    fn default() -> Self {
        Self {
            enabled: true,
            layout: "slim".into(),
            theme: "dark".into(),
            opacity: 0.92,
            scale: 1.,
            hide_in_capture: false,
            stream: false,
            mouse_through: false,
            x: None,
            y: None,
            fields: [
                "time", "exp_rate", "profit", "level", "buffs", "potions", "recent",
            ]
            .map(String::from)
            .into(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Performance {
    pub enabled: bool,
    pub exp_per_10k: f64,
    pub income_per_10k: f64,
    pub cost_per_10k: f64,
    pub other_per_10k: f64,
    pub per_hour: f64,
}
impl Default for Performance {
    fn default() -> Self {
        Self {
            enabled: false,
            exp_per_10k: 1.,
            income_per_10k: 1.,
            cost_per_10k: 1.,
            other_per_10k: 0.,
            per_hour: 0.,
        }
    }
}
impl Performance {
    pub fn points(
        &self,
        exp: i64,
        mesos: u64,
        loot: f64,
        basic: f64,
        cost: f64,
        active: f64,
    ) -> f64 {
        (exp as f64 * self.exp_per_10k + (mesos as f64 + basic) * self.income_per_10k
            - cost * self.cost_per_10k
            + (loot - basic).max(0.) * self.other_per_10k)
            / 10000.
            + active / 3600. * self.per_hour
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub overlay: String,
    pub pause: String,
    pub end: String,
}
impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            overlay: "Ctrl+Alt+O".into(),
            pause: "Ctrl+Alt+P".into(),
            end: "Ctrl+Alt+E".into(),
        }
    }
}
pub fn binding(s: &str) -> Result<Option<(u32, u32)>> {
    if s.trim().is_empty() {
        return Ok(None);
    }
    let mut mods = 0;
    let mut key = None;
    for x in s.split('+') {
        let name = x.trim().to_ascii_uppercase();
        let m = match name.as_str() {
            "ALT" => 1,
            "CONTROL" | "CTRL" => 2,
            "SHIFT" => 4,
            "WIN" => 8,
            _ => 0,
        };
        if m != 0 {
            if mods & m != 0 {
                return Err("重复修饰键".into());
            }
            mods |= m;
            continue;
        }
        let k = if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
            name.as_bytes()[0] as u32
        } else if let Some(n) = name
            .strip_prefix('F')
            .and_then(|n| n.parse::<u32>().ok())
            .filter(|v| (1..=24).contains(v))
        {
            111 + n
        } else {
            match name.as_str() {
                "SPACE" => 32,
                "HOME" => 36,
                "END" => 35,
                "INSERT" => 45,
                "DELETE" => 46,
                "PAGEUP" => 33,
                "PAGEDOWN" => 34,
                _ => return Err("热键格式错误".into()),
            }
        };
        if key.replace(k).is_some() {
            return Err("每组热键只能有一个主键".into());
        }
    }
    let k = key.ok_or("缺少主键")?;
    if (mods == 0 && k < 112) || k == 123 || (mods == 3 && k == 122) {
        return Err("热键与系统或跑店停止键冲突".into());
    }
    Ok(Some((mods, k)))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub sweep: SweepLimits,
    pub theme: String,
    pub language: String,
    pub price_basis: String,
    pub loot_prices: BTreeMap<u32, f64>,
    pub use_prices: BTreeMap<u32, f64>,
    pub exclude_enabled: bool,
    pub exclude_loot: BTreeSet<u32>,
    pub exclude_used: BTreeSet<u32>,
    pub count_mesos_spent: bool,
    pub performance: Performance,
    pub enabled: bool,
    pub record_frames: bool,
    pub upload: bool,
    pub start_events: usize,
    pub start_window: u32,
    pub idle_seconds: u32,
    pub end_after_seconds: u32,
    pub min_record_seconds: u32,
    pub min_upload_seconds: u32,
    pub hp_warn: bool,
    pub buff_sound: bool,
    pub buff_warn_seconds: u32,
    pub buff_warn_version: u8,
    pub drop_party: bool,
    pub drop_tiers: bool,
    pub drop_voice: bool,
    pub auto_buff: bool,
    pub auto_potion: bool,
    pub hotkeys: Hotkeys,
    pub overlay: Overlay,
    pub scan_cycles: u16,
    pub scan_resume: bool,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SweepLimits {
    pub allow_web_start: bool,
    pub max_spend: u64,
    pub max_order: u64,
    pub reserve_mesos: u64,
}
impl SweepLimits {
    pub fn allows(&self, plan: &serde_json::Value) -> bool {
        match plan["scan"]["mode"].as_str() {
            Some("priority") => true,
            Some("market") => self.allow_web_start && self.max_spend > 0,
            Some("recent") => {
                self.allow_web_start
                    && self.max_spend > 0
                    && matches!(
                        plan["scan"]["recent_minutes"].as_u64(),
                        Some(10 | 30 | 60 | 360 | 1440)
                    )
            }
            _ => false,
        }
    }
    pub fn order(&self, budget: u64, spent: u64) -> u64 {
        let mut limit = if self.max_spend == 0 {
            budget
        } else {
            budget.min(self.max_spend)
        };
        limit = limit.saturating_sub(spent);
        if self.max_order > 0 {
            limit = limit.min(self.max_order)
        }
        limit
    }
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            language: "zh".into(),
            price_basis: "typical".into(),
            loot_prices: Default::default(),
            use_prices: Default::default(),
            exclude_enabled: false,
            exclude_loot: Default::default(),
            exclude_used: Default::default(),
            count_mesos_spent: true,
            performance: Default::default(),
            enabled: true,
            record_frames: true,
            upload: true,
            start_events: 3,
            start_window: 60,
            idle_seconds: 90,
            end_after_seconds: 600,
            min_record_seconds: 60,
            min_upload_seconds: 300,
            hp_warn: true,
            buff_sound: true,
            buff_warn_seconds: 3,
            buff_warn_version: 2,
            drop_party: true,
            drop_tiers: true,
            drop_voice: true,
            auto_buff: false,
            auto_potion: false,
            hotkeys: Default::default(),
            overlay: Default::default(),
            sweep: Default::default(),
            scan_cycles: 1,
            scan_resume: true,
        }
    }
}
impl Settings {
    pub fn parse(input: &str) -> Result<Self> {
        if input.len() > 262144 {
            return Err("设置文件超过 256 KiB".into());
        }
        let mut v: serde_json::Value = serde_json::from_str(input.trim_start_matches('\u{feff}'))?;
        if v.get("allow_web_start").is_some() {
            let prefs: SweepLimits = serde_json::from_value(v)?;
            v = serde_json::json!({"sweep":prefs});
        }
        let obj = v.as_object_mut().ok_or("应选择刷图 settings.json")?;
        let known = serde_json::to_value(Self::default())?;
        if !obj.keys().any(|k| known.get(k).is_some()) {
            return Err("没有可识别的设置".into());
        }
        for k in ["exclude_loot", "exclude_used"] {
            if let Some(val) = obj.get_mut(k) {
                let mut ids = val
                    .as_array()
                    .ok_or("排除项需要编号数组")?
                    .iter()
                    .filter_map(|id| id.as_u64())
                    .filter(|id| (1..=9999999).contains(id))
                    .collect::<BTreeSet<_>>();
                while ids.len() > 100 {
                    ids.pop_last();
                }
                *val = serde_json::to_value(ids)?;
            }
        }
        let mut s: Self = serde_json::from_value(v.clone())?;
        if [s.sweep.max_spend, s.sweep.max_order, s.sweep.reserve_mesos]
            .iter()
            .any(|&n| n > 1_000_000_000_000)
        {
            return Err("扫货金额超过 1 万亿".into());
        }
        if v.get("buff_warn_version")
            .is_none_or(|v| v.as_u64().unwrap_or(1) < 2)
        {
            s.buff_warn_seconds = 3;
            s.buff_warn_version = 2
        }
        if v.get("drop_voice").is_none() {
            s.drop_voice = s.buff_sound
        }
        if !matches!(s.theme.as_str(), "light" | "dark" | "system")
            || !matches!(s.language.as_str(), "system" | "zh" | "en" | "ko")
        {
            return Err("主窗口主题或语言不支持".into());
        }
        if !matches!(s.price_basis.as_str(), "typical" | "none" | "npc")
            || !(2..=20).contains(&s.start_events)
            || !(1..=3600).contains(&s.start_window)
            || !(20..=900).contains(&s.idle_seconds)
            || !(60..=7200).contains(&s.end_after_seconds)
            || s.min_upload_seconds > 86400
            || s.min_record_seconds > 3600
            || s.buff_warn_seconds > 120
            || s.scan_cycles > 1000
        {
            return Err("估价、时间或循环次数超出范围".into());
        }
        for map in [&s.loot_prices, &s.use_prices] {
            if map.len() > 2000
                || map
                    .iter()
                    .any(|(&id, &n)| !(1..=9999999).contains(&id) || !(0.0..=1e13).contains(&n))
            {
                return Err("编号或自定义单价不合法".into());
            }
        }
        let o = &mut s.overlay;
        if !(0.1..=1.).contains(&o.opacity)
            || !(0.5..=3.).contains(&o.scale)
            || o.fields.len() > 48
            || o.fields
                .iter()
                .any(|v| v.len() > 40 || !v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            return Err("悬浮窗设置不合法".into());
        }
        if o.stream {
            o.hide_in_capture = false
        }
        let p = &s.performance;
        if [
            p.exp_per_10k,
            p.income_per_10k,
            p.cost_per_10k,
            p.other_per_10k,
            p.per_hour,
        ]
        .iter()
        .any(|v| v.abs() > 1e9)
        {
            return Err("绩效系数过大".into());
        }
        // Registration reports an error on the individual field. A conflict
        // must not prevent the user from loading or editing the other settings.
        Ok(s)
    }
    pub fn read(path: &Path) -> Result<Self> {
        if fs::metadata(path)?.len() > 262144 {
            return Err("设置文件过大".into());
        }
        Self::parse(&fs::read_to_string(path)?)
    }
    // Desktop preferences and grind settings used to be separate files.
    // Import either one without resetting the other, regardless of order.
    fn merge_import(&self, input: &str) -> Result<Self> {
        let imported = Self::parse(input)?;
        let raw: serde_json::Value = serde_json::from_str(input.trim_start_matches('\u{feff}'))?;
        let mut next = serde_json::to_value(self)?;
        let clean = serde_json::to_value(&imported)?;
        if raw.get("allow_web_start").is_some() {
            next["sweep"] = clean["sweep"].clone();
        } else {
            for (key, value) in raw.as_object().ok_or("设置格式错误")? {
                if clean.get(key).is_none() {
                    continue;
                }
                if matches!(key.as_str(), "overlay" | "hotkeys" | "performance") {
                    for sub in value.as_object().ok_or("设置格式错误")?.keys() {
                        if let Some(v) = clean[key].get(sub) {
                            next[key][sub] = v.clone();
                        }
                    }
                } else {
                    next[key] = clean[key].clone();
                }
            }
            if raw.get("buff_sound").is_some() && raw.get("drop_voice").is_none() {
                next["drop_voice"] = clean["drop_voice"].clone();
            }
        }
        Self::parse(&next.to_string())
    }
    fn from_legacy(root: &Path) -> Self {
        let mut prefs = Self::default();
        // Filter by the owning file as well as by the destination schema.
        // A desktop appearance file must not change accounting or purchase limits.
        for (path, appearance) in [
            ("captures/grind/settings.json", false),
            ("desktop-settings.json", true),
        ] {
            let load = || -> Result<serde_json::Value> {
                let file = root.join(path);
                if fs::metadata(&file)?.len() > 262144 {
                    return Err("设置文件过大".into());
                }
                Ok(serde_json::from_str(
                    fs::read_to_string(file)?.trim_start_matches('\u{feff}'),
                )?)
            };
            let Ok(serde_json::Value::Object(mut fields)) = load() else {
                continue;
            };
            fields.retain(|k, _| match k.as_str() {
                "theme" | "language" => appearance,
                "sweep" | "allow_web_start" | "scan_cycles" | "scan_resume" => false,
                _ => !appearance,
            });
            if let Ok(s) =
                prefs.merge_import(&serde_json::Value::Object(fields.clone()).to_string())
            {
                prefs = s;
            } else {
                // A damaged field in a legacy file is local to that field.
                for (key, v) in fields {
                    if let Ok(s) = prefs.merge_import(&serde_json::json!({(key): v}).to_string()) {
                        prefs = s;
                    }
                }
            }
        }
        if let Ok(s) = Self::read(&root.join("captures/sweep/settings.json")) {
            prefs.sweep = s.sweep;
        }
        prefs
    }
    pub fn import(&self, path: &Path) -> Result<Self> {
        if fs::metadata(path)?.len() > 262144 {
            return Err("设置文件过大".into());
        }
        self.merge_import(&fs::read_to_string(path)?)
    }
    pub fn text(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?.replace('\n', "\r\n"))
    }
    pub fn save(self) -> Result<()> {
        let dir = crate::home()?;
        fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!(
            "settings-{}-{}.part",
            std::process::id(),
            crate::now()
        ));
        let mut file = fs::File::create_new(&tmp)?;
        let result = (|| -> Result<()> {
            serde_json::to_writer_pretty(&mut file, &self)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, dir.join("settings.json"))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result?;
        *ACTIVE.write().unwrap() = Arc::new(self);
        Ok(())
    }
    pub fn override_for(&self, id: u32, used: bool) -> Option<(f64, &'static str)> {
        if self.exclude_enabled
            && if used {
                self.exclude_used.contains(&id)
            } else {
                self.exclude_loot.contains(&id)
            }
        {
            return Some((0., "不计入"));
        }
        if !used && self.price_basis == "none" {
            return Some((0., "不计"));
        }
        (if used {
            &self.use_prices
        } else {
            &self.loot_prices
        })
        .get(&id)
        .map(|v| (*v, "自定义"))
    }
}
static ACTIVE: LazyLock<RwLock<Arc<Settings>>> =
    LazyLock::new(|| RwLock::new(Arc::new(Settings::default())));
pub fn current() -> Arc<Settings> {
    ACTIVE.read().unwrap().clone()
}
pub fn init() -> Result<()> {
    let path = crate::home()?.join("settings.json");
    if path.try_exists()? {
        *ACTIVE.write().unwrap() = Arc::new(Settings::read(&path)?)
    } else if let Some(base) = path.parent() {
        let prefs = Settings::from_legacy(&base.with_file_name("ClassicWorldMarket"));
        *ACTIVE.write().unwrap() = Arc::new(prefs);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_sweep_limits_stay_separate_and_bounded() -> Result<()> {
        let old = Settings {
            auto_buff: true,
            theme: "dark".into(),
            ..Default::default()
        };
        let plan = serde_json::json!({"scan":{"mode":"recent","recent_minutes":10}});
        assert!(!old.sweep.allows(&plan));
        let raw = r#"{"allow_web_start":true,"max_spend":100,"max_order":20,"reserve_mesos":7}"#;
        let next = old.merge_import(raw)?;
        assert_eq!(next.theme, "dark");
        assert!(next.auto_buff);
        assert_eq!(next.sweep.order(200, 0), 20);
        assert_eq!(next.sweep.order(200, 91), 9);
        assert_eq!(next.sweep.order(60, 61), 0);
        assert!(next.sweep.allows(&plan));
        assert!(!next
            .sweep
            .allows(&serde_json::json!({"scan":{"mode":"recent","recent_minutes":90}})));
        assert_eq!(
            next.merge_import(r#"{"idle_seconds":100}"#)?.sweep,
            next.sweep
        );
        for val in ["true", "-1", "1000000000001", "null"] {
            assert!(Settings::parse(&raw.replace(":100,", &format!(":{val},"))).is_err())
        }
        Ok(())
    }
    #[test]
    fn desktop_import_is_independent() {
        let a = Settings::default()
            .merge_import(r#"{"auto_buff":true,"price_basis":"npc"}"#)
            .unwrap();
        let b = a
            .merge_import(r#"{"language":"ko","theme":"dark","other":"unused"}"#)
            .unwrap();
        assert!(b.auto_buff && b.price_basis == "npc" && b.theme == "dark" && b.language == "ko");
        let c = b.merge_import(r#"{"price_basis":"none"}"#).unwrap();
        assert!(c.theme == "dark" && c.language == "ko" && c.auto_buff);
        assert!(c.merge_import(r#"{"language":"bad"}"#).is_err());
    }
    #[test]
    fn old_files_are_independent_and_overrides_survive_partial_import() -> Result<()> {
        let root = std::env::temp_dir().join(crate::account::random()?);
        fs::create_dir_all(root.join("captures/grind"))?;
        fs::create_dir_all(root.join("captures/sweep"))?;
        fs::write(
            root.join("captures/grind/settings.json"),
            r#"{"hotkeys":{"pause":"bad"},"theme":"dark","exclude_loot":[42],"buff_sound":false,"overlay":{"opacity":0.8,"x":-20},"idle_seconds":-1,"upload":false}"#,
        )?;
        fs::write(
            root.join("desktop-settings.json"),
            r#"{"language":"ko","upload":true,"record_frames":false,"sweep":{"max_order":88}}"#,
        )?;
        fs::write(
            root.join("captures/sweep/settings.json"),
            r#"{"allow_web_start":false,"max_spend":123,"max_order":30,"reserve_mesos":5}"#,
        )?;
        let a = Settings::from_legacy(&root);
        assert!(a.overlay.enabled && a.record_frames && !a.upload && !a.drop_voice);
        assert_eq!(a.language, "ko");
        assert_eq!(a.theme, "system");
        assert_eq!(a.hotkeys.pause, "bad");
        assert_eq!(a.sweep.max_order, 30);
        let b = a.merge_import(r#"{"overlay":{"y":40},"hotkeys":{"end":""}}"#)?;
        assert_eq!(
            (b.overlay.x, b.overlay.y, b.overlay.opacity),
            (Some(-20), Some(40), 0.8)
        );
        assert_eq!(b.hotkeys.pause, "bad");
        assert_eq!(b.hotkeys.end, "");
        assert!(b.exclude_loot.contains(&42));
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn legacy_and_price_priority() {
        let s=Settings::parse(r#"{"buff_warn_seconds":10,"buff_sound":false,"exclude_enabled":true,"exclude_loot":[2,1,1,null,false,-1],"loot_prices":{"1":199,"3":0},"unused_secret":"x"}"#).unwrap();
        assert_eq!(s.buff_warn_seconds, 3);
        assert!(!s.drop_voice);
        assert_eq!(s.override_for(1, false), Some((0., "不计入")));
        assert_eq!(s.override_for(3, false), Some((0., "自定义")));
        assert!(!s.text().unwrap().contains("unused_secret"));
        assert_eq!(s.exclude_loot.len(), 2);
        assert_eq!(
            Settings::parse(&s.text().unwrap()).unwrap().loot_prices,
            s.loot_prices
        );
        assert!(Settings::parse(r#"{"use_prices":{"1":-1}}"#).is_err());
        assert_eq!(
            s.performance
                .points(10000, 8000, 5000., 2000., 3000., 3600.),
            1.7
        );
    }
    #[test]
    fn hotkey_safety() {
        assert_eq!(binding("Ctrl+Alt+O").unwrap(), Some((3, 79)));
        assert_eq!(binding("").unwrap(), None);
        assert!(binding("ctrl+alt+f11").is_err());
        assert!(binding("Shift+F12").is_err());
        let k = Hotkeys::default();
        assert_eq!(
            [k.overlay, k.pause, k.end],
            ["Ctrl+Alt+O", "Ctrl+Alt+P", "Ctrl+Alt+E"]
        );
    }
}
