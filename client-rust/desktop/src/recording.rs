//! Optional private, local-only recording. One bounded background writer.
//! Never place recordings in either upload queue.
use crate::{wire::Event, Result};
use flate2::{write::GzEncoder, Compression, GzBuilder};
use std::{
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, SyncSender},
    thread,
};
enum Row {
    Frame(f64, String, bool, Option<u16>, Vec<u8>),
    Command(f64, &'static str),
    ResumeGap(f64, String, String),
    Disconnect(f64, String),
}
impl Row {
    fn line(self) -> Result<(f64, Vec<u8>)> {
        let (time, value) = match self {
            Self::ResumeGap(t, s, previous) => (
                t,
                serde_json::json!({"t":t,"s":s,"previous":previous,"a":"resume_gap"}),
            ),
            Self::Command(t, a) => (t, serde_json::json!({"t":t,"a":a})),
            Self::Disconnect(t, s) => (t, serde_json::json!({"t":t,"s":s,"a":"disconnect"})),
            Self::Frame(t, s, c, i, data) => {
                let n = crate::profile::VERSIONS
                    .partition_point(|x| x.0 <= t)
                    .max(1);
                (
                    t,
                    serde_json::json!({"t":t,"s":s,"c":u8::from(c),"i":i,"n":n,"h":hex::encode(data)}),
                )
            }
        };
        let mut line = serde_json::to_vec(&value)?;
        line.push(10);
        Ok((time, line))
    }
}
// Only our own newly generated, closed volumes participate in the
// legacy 30-day retention policy. A matching glob is insufficient:
// pre-existing recordings, imports, renamed archives and .part files stay.
const RETENTION: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 3600);
const MANAGED: &[u8] = b"OneBanana local frames 30d";
fn expire(dir: &Path, now: std::time::SystemTime) {
    use std::io::Read;
    let Ok(entries) = dir.read_dir() else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("frames_") || !name.ends_with(".jsonl.gz") {
            continue;
        }
        let Ok(m) = entry.metadata() else { continue };
        let old = |stamp: std::io::Result<std::time::SystemTime>| {
            stamp.is_ok_and(|t| now.duration_since(t).is_ok_and(|d| d > RETENTION))
        };
        if !m.is_file() || m.file_type().is_symlink() || !old(m.modified()) || !old(m.created()) {
            continue;
        }
        let Ok(f) = fs::File::open(entry.path()) else {
            continue;
        };
        let gzip = flate2::read::GzDecoder::new(f.take(512));
        if gzip
            .header()
            .is_some_and(|h| h.comment() == Some(MANAGED) && h.filename() == Some(name.as_bytes()))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}
struct File {
    temp: PathBuf,
    path: PathBuf,
    out: GzEncoder<BufWriter<fs::File>>,
    start: f64,
    len: usize,
}
impl File {
    fn new(dir: &Path, t: f64, n: u32) -> Result<Self> {
        let path = dir.join(format!(
            "frames_{:016}_{}_{n:06}.jsonl.gz",
            (t * 1000.) as u64,
            std::process::id()
        ));
        let temp = path.with_extension("part");
        let out = GzBuilder::new()
            .filename(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .ok_or("录像名称无效")?
                    .as_bytes(),
            )
            .comment(MANAGED)
            .write(
                BufWriter::new(fs::File::create_new(&temp)?),
                Compression::fast(),
            );
        Ok(Self {
            temp,
            path,
            out,
            start: t,
            len: 0,
        })
    }
    fn finish(self) -> Result<()> {
        let mut f = self.out.finish()?;
        f.flush()?;
        f.get_ref().sync_all()?;
        drop(f);
        fs::hard_link(&self.temp, self.path)?;
        fs::remove_file(self.temp)?;
        Ok(())
    }
}
#[derive(Default)]
pub struct Recorder {
    tx: Option<SyncSender<Row>>,
    worker: Option<thread::JoinHandle<Result<Vec<String>>>>,
    pub completed: Vec<String>,
    pub failed: bool,
}
impl Recorder {
    pub fn start(dir: PathBuf, enabled: bool) -> Result<Self> {
        if !enabled {
            return Ok(Self::default());
        }
        fs::create_dir_all(&dir)?;
        let (tx, rx) = mpsc::sync_channel::<Row>(256);
        let worker = thread::Builder::new()
            .name("recording".into())
            .spawn(move || {
                let mut files = Vec::new();
                let mut current: Option<File> = None;
                let mut n = 0;
                for row in rx {
                    let (t, line) = row.line()?;
                    if current.as_ref().is_some_and(|f| {
                        f.len + line.len() > 48 * 1024 * 1024 || t - f.start >= 3600.
                    }) {
                        current.take().unwrap().finish()?;
                    }
                    if current.is_none() {
                        expire(&dir, std::time::SystemTime::now());
                        n += 1;
                        let file = File::new(&dir, t, n)?;
                        files.push(
                            file.path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .ok_or("录像名称无效")?
                                .to_owned(),
                        );
                        current = Some(file)
                    }
                    let f = current.as_mut().unwrap();
                    f.out.write_all(&line)?;
                    f.len += line.len()
                }
                if let Some(f) = current {
                    f.finish()?
                }
                Ok(files)
            })?;
        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
            completed: Vec::new(),
            failed: false,
        })
    }
    fn send(&mut self, row: Row) {
        if self.tx.as_ref().is_some_and(|tx| tx.try_send(row).is_err()) {
            self.failed = true;
            self.tx = None;
        }
    }
    pub fn event(&mut self, t: f64, name: &str, e: &Event) {
        if self.tx.is_none() {
            return;
        }
        let (c, i, d) = match e {
            Event::Client(i, d) => (true, *i, d),
            Event::Server(d) => (false, None, d),
        };
        self.send(Row::Frame(t, name.to_owned(), c, i, d.clone()))
    }
    pub fn command(&mut self, t: f64, a: &'static str) {
        self.send(Row::Command(t, a))
    }
    pub fn disconnect(&mut self, t: f64, session: &str) {
        if self.active() {
            self.send(Row::Disconnect(t, session.to_owned()));
        }
    }
    pub(crate) fn resume_gap(&mut self, t: f64, session: &str, previous: String) {
        if self.active() {
            self.send(Row::ResumeGap(t, session.to_owned(), previous));
        }
    }
    pub fn active(&self) -> bool {
        self.tx.is_some() && !self.failed
    }
    pub fn stop(&mut self, t: f64) {
        if self.active() {
            self.command(t, "end");
            self.tx = None;
        }
    }
    pub fn close(&mut self) -> bool {
        self.tx = None;
        if let Some(w) = self.worker.take() {
            match w.join() {
                Ok(Ok(files)) if !self.failed => self.completed = files,
                _ => self.failed = true,
            }
        }
        !self.failed
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        self.close();
    }
}
#[test]
fn only_expire_closed_managed_volumes_after_thirty_days() -> Result<()> {
    use std::time::{Duration, SystemTime};
    let dir = std::env::temp_dir().join(crate::account::random()?);
    fs::create_dir(&dir)?;
    let file = File::new(&dir, 1., 1)?;
    let owned = file.path.clone();
    file.finish()?;
    let renamed = dir.join("frames_1_2_3.jsonl.gz");
    fs::copy(&owned, &renamed)?;
    let legacy = dir.join("frames_2_3_4.jsonl.gz");
    GzEncoder::new(fs::File::create_new(&legacy)?, Compression::fast()).finish()?;
    let part = dir.join("frames_1_2_3.jsonl.part");
    fs::copy(&owned, &part)?;
    let now = SystemTime::now();
    expire(&dir, now + RETENTION - Duration::from_secs(3600));
    assert!(owned.exists());
    expire(&dir, now + RETENTION + Duration::from_secs(3600));
    assert!(!owned.exists());
    assert!(renamed.exists() && legacy.exists() && part.exists());
    fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn replay_rotated_frames_and_commands() -> Result<()> {
    let dir =
        std::env::temp_dir().join(format!("ob-frames-{}-{}", std::process::id(), crate::now()));
    let mut r = Recorder::start(dir.clone(), true)?;
    r.event(1., "test", &Event::Server(vec![1, 0]));
    r.command(3., "pause");
    r.event(3602., "test", &Event::Client(Some(20), vec![2, 0]));
    r.stop(3603.);
    assert!(!r.active());
    r.event(3604., "test", &Event::Server(vec![1, 0]));
    assert!(r.close());
    assert_eq!(r.completed.len(), 2);
    assert!(r.completed.iter().all(|s| dir.join(s).is_file()));
    let mut s = crate::business::Stats::default();
    let files = fs::read_dir(&dir)?.collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(files.len(), 2);
    for f in files {
        crate::replay::run(&f.path(), &mut s)?;
        fs::remove_file(f.path())?
    }
    fs::remove_dir(dir)?;
    assert_eq!((s.frames, s.client, s.commands, s.rejected), (2, 1, 2, 0));
    Ok(())
}
