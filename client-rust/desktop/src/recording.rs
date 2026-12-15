//! Optional private, local-only recording. One bounded background writer.
//! Never place recordings in either upload queue.
use crate::{wire::Event, Result};
use flate2::{write::GzEncoder, Compression};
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
}
impl Row {
    fn line(self) -> Result<(f64, Vec<u8>)> {
        let (time, value) = match self {
            Self::Command(t, a) => (t, serde_json::json!({"t":t,"a":a})),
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
        let out = GzEncoder::new(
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
    worker: Option<thread::JoinHandle<Result<()>>>,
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
                        n += 1;
                        current = Some(File::new(&dir, t, n)?)
                    }
                    let f = current.as_mut().unwrap();
                    f.out.write_all(&line)?;
                    f.len += line.len()
                }
                if let Some(f) = current {
                    f.finish()?
                }
                Ok(())
            })?;
        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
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
            self.failed |= !matches!(w.join(), Ok(Ok(())))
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
