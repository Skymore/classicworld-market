//! Local, disposable migration index. Files remain in their original folder.
//! Only verified summaries and source IDs are cached, never raw packets,
//! user names, account identifiers, plaintext titles or complete upload bodies.
use super::*;
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::{BufWriter, Write},
    path::PathBuf,
    time::{Duration, Instant},
};
const INDEX: &str = "market-v1.jsonl.gz";
const MAX_RECORDS: usize = 1_000_000;
#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Stamp(u64, u64);
fn stamp(m: &Metadata) -> Stamp {
    Stamp(m.file_size(), m.last_write_time())
}

#[derive(Serialize, Deserialize)]
struct Raw {
    name: String,
    stamp: Option<Stamp>,
}
impl Raw {
    fn current(root: &Path, name: &str) -> Option<Self> {
        named(name, "raw_shop_", ".jsonl")?;
        let meta = root.join(name).symlink_metadata().ok().filter(regular);
        Some(Self {
            name: name.into(),
            stamp: meta.as_ref().map(stamp),
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    source: String,
    stamp: Stamp,
    event: String,
    at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shop: Option<Visit>,
}
#[derive(Serialize, Deserialize)]
struct Visit {
    shop_id: u32,
    session: SessionKey,
    // None means no timeline entry. (0,0) means a recognized invalidation.
    context: Option<Place>,
    location: Option<Place>,
    items: u16,
    units: u64,
    price_sum: u64,
    stock_sum: u64,
    bundle_sum: u64,
    equipped: u16,
    owner: bool,
    stall: bool,
    recovered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    raw: Option<Box<Raw>>,
}
fn context(v: Option<Option<Place>>) -> Option<Place> {
    v.map(Option::unwrap_or_default)
}
fn record_type(name: &str) -> Option<&'static str> {
    if named(name, "shop_", ".json").is_some() {
        Some("shop")
    } else if named(name, "presence_", ".json").is_some() {
        Some("presence")
    } else if named(name, "roster_", ".json").is_some() {
        Some("roster")
    } else {
        None
    }
}
impl Record {
    fn current(&self, root: &Path, meta: &Stamp, timeline: &Timeline) -> bool {
        if &self.stamp != meta {
            return false;
        }
        let Some(shop) = &self.shop else {
            return true;
        };
        if context(timeline.lookup(&shop.session, self.at)) != shop.context {
            return false;
        }
        if let Some(r) = &shop.raw {
            return Raw::current(root, &r.name).is_some_and(|now| now.stamp == r.stamp);
        }
        true
    }
    fn build(
        root: &Path,
        file: &str,
        meta: Stamp,
        kind: &str,
        timeline: &Timeline,
    ) -> Option<Self> {
        let data = read(&root.join(file)).ok()?;
        let (event, at, shop) = if kind == "shop" {
            let decoded = snapshot(root, &data, timeline)?;
            let p = &decoded.payload;
            let rows = p["items"].as_array()?;
            let raw = if data["owner"].is_null() {
                data["raw_source"]
                    .as_str()
                    .and_then(|s| Raw::current(root, s))
                    .map(Box::new)
            } else {
                None
            };
            let visit = Visit {
                shop_id: p["shop_id"].as_u64()?.try_into().ok()?,
                session: decoded.session,
                context: context(decoded.context),
                location: fallback(&p["location"]),
                items: rows.len().try_into().ok()?,
                price_sum: rows.iter().filter_map(|r| r["price"].as_u64()).sum(),
                stock_sum: rows.iter().filter_map(|r| r["stock"].as_u64()).sum(),
                bundle_sum: rows.iter().filter_map(|r| r["bundle"].as_u64()).sum(),
                units: rows
                    .iter()
                    .map(|r| r["stock"].as_u64().unwrap_or(0) * r["bundle"].as_u64().unwrap_or(0))
                    .sum(),
                equipped: rows
                    .iter()
                    .filter(|r| r["equipment"]["status"] == "candidate")
                    .count() as u16,
                owner: p.get("owner").is_some(),
                stall: p.get("stall").is_some(),
                recovered: decoded.recovered,
                raw,
            };
            (
                p["observation_id"].as_str()?.to_owned(),
                p["observed_at"].as_f64()?,
                Some(visit),
            )
        } else {
            let event = evidence(kind, data)?;
            (
                event["event_id"].as_str()?.to_owned(),
                event["observed_at"].as_f64()?,
                None,
            )
        };
        Some(Self {
            source: file.to_owned(),
            stamp: meta,
            event,
            at,
            shop,
        })
    }
}

#[derive(Default)]
struct Counts {
    shops: u64,
    rows: u64,
    owners: u64,
    repaired: u64,
    stalls: u64,
    located: u64,
    rosters: u64,
    departures: u64,
    duplicate: u64,
    skipped: u64,
    reused: u64,
}
impl Counts {
    fn add(&mut self, r: &Record, kind: &str) {
        if let Some(s) = &r.shop {
            self.shops += 1;
            self.rows += u64::from(s.items);
            self.owners += u64::from(s.owner);
            self.repaired += u64::from(s.recovered);
            self.stalls += u64::from(s.stall);
            self.located += u64::from(s.location.is_some());
        } else if kind == "roster" {
            self.rosters += 1;
        } else {
            self.departures += 1;
        }
    }
    fn summary(&self) -> String {
        format!("市场历史 {} 次访问，{} 条商品，{} 条店主信息（补回 {} 条），{} 条房间信息，{} 个摊位，{} 份名单，{} 次离场。复用 {} 条，重复 {} 条，跳过 {} 条。",
        self.shops,self.rows,self.owners,self.repaired,self.located,self.stalls,self.rosters,self.departures,self.reused,self.duplicate,self.skipped)
    }
}

// The scanner may have hundreds of thousands of immutable source files.
// Read one cached record at a time; directory stamps and dedup IDs are the
// only data retained for the whole operation.
struct Previous {
    input: BufReader<GzDecoder<File>>,
    bytes: Vec<u8>,
    row: Option<Record>,
}
impl Previous {
    fn open(path: &Path) -> Result<Self> {
        let mut prev = Self {
            input: BufReader::new(GzDecoder::new(File::open(path)?)),
            bytes: Vec::new(),
            row: None,
        };
        prev.advance()?;
        Ok(prev)
    }
    fn advance(&mut self) -> Result<()> {
        self.row = None;
        if line(&mut self.input, &mut self.bytes, 2048)? == 0 {
            return Ok(());
        }
        let r: Record = serde_json::from_slice(&self.bytes)?;
        let kind = record_type(&r.source).ok_or("索引来源无效")?;
        if r.event.len() != if kind == "shop" { 64 } else { 32 }
            || !r.event.bytes().all(|c| c.is_ascii_hexdigit())
            || r.shop.is_some() != (kind == "shop")
        {
            return Err("索引内容无效".into());
        }
        self.row = Some(r);
        Ok(())
    }
    fn matching(&mut self, name: &str) -> Result<Option<Record>> {
        while self.row.as_ref().is_some_and(|r| r.source.as_str() < name) {
            self.advance()?;
        }
        if self.row.as_ref().is_some_and(|r| r.source == name) {
            let r = self.row.take();
            self.advance()?;
            return Ok(r);
        }
        Ok(None)
    }
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct FileId(u8, [u8; 16]);
impl FileId {
    const KINDS: [&'static str; 3] = ["presence", "roster", "shop"];
    fn parse(name: &str) -> Option<Self> {
        let (kind, token) = name.split_once('_')?;
        let code = Self::KINDS.iter().position(|&k| k == kind)?;
        Some(Self(code as u8, named(token, "", ".json")?))
    }
    fn name(&self) -> String {
        format!(
            "{}_{}.json",
            Self::KINDS[self.0 as usize],
            hex::encode(self.1)
        )
    }
}

fn index(root: &Path, dir: &Path, mut progress: impl FnMut(String) -> bool) -> Result<Counts> {
    if !progress("正在读取市场历史".into()) {
        return Err("已取消".into());
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".migration.lock"))?;
    lock.try_lock().map_err(|_| "市场历史正在重算")?;
    let timeline = Timeline::load(root, &mut progress)?;
    let target = dir.join(INDEX);
    let mut counts = Counts::default();
    let mut files = Vec::new();
    let mut update = Instant::now();
    for item in fs::read_dir(root)? {
        let entry = item?;
        if update.elapsed() >= Duration::from_millis(500) {
            if !progress(format!("已找到市场记录 {} 条", files.len())) {
                return Err("已取消".into());
            }
            update = Instant::now();
        }
        let Some(id) = entry.file_name().to_str().and_then(FileId::parse) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            counts.skipped += 1;
            continue;
        };
        if !regular(&meta) {
            counts.skipped += 1;
            continue;
        }
        if files.len() >= MAX_RECORDS {
            return Err("单个市场目录超过一百万条记录，未替换已有索引".into());
        }
        files.push((id, stamp(&meta)));
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut old = if target.try_exists()? {
        if !regular(&target.symlink_metadata()?) {
            return Err("市场索引必须是普通文件".into());
        }
        Previous::open(&target).ok()
    } else {
        None
    };
    let mut seen = HashSet::with_capacity(files.len());
    let mut prefix = 0;
    let mut output = None;
    let tmp = dir.join(format!(
        ".market-{}-{}.part",
        std::process::id(),
        crate::now().to_bits()
    ));
    let mut guard = None;
    let mut start = |prefix: u64| -> Result<GzEncoder<BufWriter<File>>> {
        let file = File::create_new(&tmp)?;
        guard = Some(Temp(tmp.clone()));
        let mut out = GzEncoder::new(
            BufWriter::with_capacity(128 * 1024, file),
            Compression::fast(),
        );
        if prefix > 0 {
            let mut input = GzDecoder::new(File::open(&target)?).take(prefix);
            if std::io::copy(&mut input, &mut out)? != prefix {
                return Err("原索引已变化".into());
            }
        }
        Ok(out)
    };
    for (id, meta) in files {
        if update.elapsed() >= Duration::from_millis(500) {
            if !progress(format!(
                "已核对市场记录 {} 条，复用 {} 条",
                seen.len(),
                counts.reused
            )) {
                return Err("已取消".into());
            }
            update = Instant::now();
        }
        let name = id.name();
        let kind = FileId::KINDS[id.0 as usize];
        let prior = old
            .as_ref()
            .and_then(|o| o.row.as_ref().map(|r| (r.source == name, o.bytes.len())));
        let previous = match old.as_mut().map(|s| s.matching(&name)) {
            Some(Ok(v)) => v.filter(|r| r.current(root, &meta, &timeline)),
            _ => {
                old = None;
                None
            }
        };
        if output.is_none() && (previous.is_none() || !matches!(prior, Some((true, _)))) {
            output = Some(start(prefix)?);
        }
        let row = if let Some(r) = previous {
            counts.reused += 1;
            r
        } else {
            let Some(r) = Record::build(root, &name, meta, kind, &timeline) else {
                counts.skipped += 1;
                continue;
            };
            r
        };
        let mut event = [0; 32];
        hex::decode_to_slice(&row.event, &mut event[..row.event.len() / 2])?;
        if !seen.insert((id.0, event)) {
            counts.duplicate += 1;
            continue;
        }
        counts.add(&row, kind);
        if let Some(out) = output.as_mut() {
            serde_json::to_writer(&mut *out, &row)?;
            out.write_all(b"\n")?;
        } else if let Some((_, n)) = prior {
            prefix += n as u64;
        }
    }
    if !progress(format!("已核对市场记录 {} 条", seen.len())) {
        return Err("已取消".into());
    }
    if output.is_none() && old.as_ref().is_none_or(|o| o.row.is_some()) {
        output = Some(start(prefix)?);
    }
    drop(old);
    if let Some(writer) = output {
        let mut file = writer.finish()?;
        file.flush()?;
        file.get_ref().sync_all()?;
        drop(file);
        fs::rename(&tmp, &target)?;
    }
    drop(guard);
    Ok(counts)
}
pub fn migrate(
    folder: &Path,
    destination: &Path,
    progress: impl FnMut(String) -> bool,
) -> Result<String> {
    let root = folder.canonicalize()?;
    let local = |path: &Path| {
        path.to_str()
            .and_then(|s| s.strip_prefix(r"\\?\"))
            .is_some_and(|s| s.as_bytes().get(1) == Some(&b':'))
    };
    if !local(&root)
        || !root.is_dir()
        || !root.file_name().is_some_and(|name| {
            name == "captures" || name == "market_live" || name == "market_passive_live"
        })
    {
        return Err("请选择本地旧采集目录".into());
    }
    if destination.starts_with(folder) {
        return Err("索引目录不能写入旧采集目录".into());
    }
    fs::create_dir_all(destination)?;
    let destination = destination.canonicalize()?;
    if !local(&destination)
        || destination.starts_with(&root)
        || destination.ends_with("pending")
        || destination.ends_with("statistics")
    {
        return Err("请选择独立的本地市场历史目录".into());
    }
    let dir = destination.join(hex::encode(key(&root.to_string_lossy().to_lowercase())));
    fs::create_dir_all(&dir)?;
    if dir.symlink_metadata()?.file_attributes() & 0x400 != 0 {
        return Err("市场索引不支持链接目录".into());
    }
    Ok(index(&root, &dir, progress)?.summary())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn seed(root: &Path, id: u8, t: usize) -> Result<String> {
        let name = format!("shop_{id:032x}.json");
        let file = json!({"session":"private-session","time":t,"shop_id":55,"title":"private-title","owner":{"character_id":3,"name":"private_player","parser":"cw_shop_owner_v1"},
        "items":[{"category":2,"slot":7,"item_id":2000001,"price_mesos_candidate":10,"bundle_quantity_candidate":30,"available_quantity_candidate":12}]});
        fs::write(root.join(&name), serde_json::to_vec(&file)?)?;
        Ok(name)
    }
    #[test]
    fn incremental_index_is_private_atomic_and_deduplicates() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("cw-local-market-{}", crate::account::random()?));
        let source = dir.join("captures");
        let out = dir.join("market-history");
        fs::create_dir_all(&source)?;
        fs::create_dir(&out)?;
        let names = [
            seed(&source, 1, 10)?,
            seed(&source, 2, 20)?,
            seed(&source, 3, 30)?,
        ];
        let old = fs::read(source.join(&names[0]))?;
        let path = out.join(INDEX);
        let a = index(&source, &out, |_| true)?;
        assert_eq!((a.shops, a.owners, a.rows, a.located), (3, 3, 3, 0));
        let b = index(&source, &out, |_| true)?;
        assert_eq!(b.reused, 3);
        let mut plain = String::new();
        GzDecoder::new(File::open(&path)?).read_to_string(&mut plain)?;
        assert!(!plain.contains("private"));
        let first = Previous::open(&path)?.row.unwrap().shop.unwrap();
        assert_eq!(
            (
                first.units,
                first.price_sum,
                first.stock_sum,
                first.bundle_sum
            ),
            (360, 10, 12, 30)
        );
        let mut map = vec![0u8; 103];
        map[..2].copy_from_slice(&0x1a9u16.to_le_bytes());
        map[10] = 9;
        map[36..40].copy_from_slice(&80002003u32.to_le_bytes());
        let meta = json!({"session":"private-session","time":15,"evidence":{"length":103,"prefix_hex":hex::encode(&map)}});
        fs::write(source.join("map_observations.jsonl"), format!("{meta}\n"))?;
        let c = index(&source, &out, |_| true)?;
        assert_eq!((c.reused, c.located, c.shops), (1, 2, 3));
        let checkpoint = fs::read(&path)?;
        let duplicate = seed(&source, 4, 20)?;
        assert!(index(&source, &out, |text| !text.starts_with("已核对")).is_err());
        assert_eq!(fs::read(&path)?, checkpoint);
        assert_eq!(index(&source, &out, |_| true)?.duplicate, 1);
        fs::remove_file(source.join(duplicate))?;
        fs::remove_file(source.join(&names[1]))?;
        let d = index(&source, &out, |_| true)?;
        assert_eq!((d.shops, d.reused), (2, 2));
        assert_eq!(fs::read(source.join(&names[0]))?, old);
        fs::write(&path, b"corrupt")?;
        let e = index(&source, &out, |_| true)?;
        assert_eq!((e.shops, e.reused), (2, 0));
        assert!(migrate(&source, &source.join("cache"), |_| true).is_err());
        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn opt_in_small_archive_index() -> Result<()> {
        let Some(work) = std::env::var_os("CW_MARKET_BENCH") else {
            return Ok(());
        };
        let root = PathBuf::from(std::env::var_os("USERPROFILE").ok_or("profile")?)
            .join("Documents/MapleStory/network_captures/market_passive_live");
        let dest =
            PathBuf::from(work).join(format!("market-history-{}", crate::account::random()?));
        for _ in 0..2 {
            let start = Instant::now();
            let report = migrate(&root, &dest, |_| true)?;
            eprintln!("History benchmark {:?}: {report}", start.elapsed());
        }
        fs::remove_dir_all(dest)?;
        Ok(())
    }
}
