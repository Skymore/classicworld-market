// PyO3 0.22 wrappers convert PyErr into PyErr.
#![allow(clippy::useless_conversion)]
//! Read-only client transport bindings.
mod facts;
mod history;
mod ip;
#[cfg(windows)]
mod native;
mod protocol;

#[cfg(windows)]
#[pyclass(module = "cw_transport")]
struct Receiver(native::Source);

#[cfg(windows)]
#[pymethods]
impl Receiver {
    #[new]
    fn new() -> PyResult<Self> {
        Ok(Self(native::Source::new()?))
    }
    fn status(&self) -> (usize, usize, usize, usize, i32, u64) {
        let (v4, v6, local) = self.0.counts();
        (
            v4,
            v6,
            local,
            self.0.failed,
            self.0.last_error,
            self.0.changes,
        )
    }
    fn poll<'py>(
        &mut self,
        py: Python<'py>,
    ) -> PyResult<Option<(Bound<'py, PyBytes>, String, String)>> {
        let Some(d) = py.allow_threads(|| self.0.poll())? else {
            return Ok(None);
        };
        let (local, sender) = if d.local.is_ipv4() {
            (String::new(), String::new())
        } else {
            (d.local.to_string(), d.sender.to_string())
        };
        Ok(Some((PyBytes::new_bound(py, &d.data), local, sender)))
    }
}

#[cfg(windows)]
#[pyfunction]
fn restore_v6<'py>(
    py: Python<'py>,
    data: &[u8],
    local: &str,
    sender: &str,
    flows: Vec<native::Flow>,
) -> Option<Bound<'py, PyBytes>> {
    native::restore_v6(data, local.parse().ok()?, sender.parse().ok()?, &flows)
        .map(|packet| PyBytes::new_bound(py, &packet))
}
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

const LIMIT: usize = 1024 * 1024;
const MAX_SEGMENTS: usize = 512;
type Segment = (usize, Vec<u8>);

#[pyclass(module = "cw_transport")]
struct Stream {
    #[pyo3(get, set)]
    next: u32,
    #[pyo3(get, set)]
    gap_since: Option<f64>,
    segments: Vec<Segment>,
    queued: usize,
}

#[pymethods]
impl Stream {
    #[new]
    fn new(seq: u64) -> Self {
        Self {
            next: seq as u32,
            gap_since: None,
            segments: Vec::new(),
            queued: 0,
        }
    }

    // Snapshot, never an alias to the live queue.
    #[getter]
    fn pending<'py>(&self, py: Python<'py>) -> Vec<(usize, Bound<'py, PyBytes>)> {
        self.segments
            .iter()
            .map(|(at, bytes)| (*at, PyBytes::new_bound(py, bytes)))
            .collect()
    }

    #[setter]
    fn set_pending(&mut self, parts: Vec<(usize, Bound<'_, PyBytes>)>) -> PyResult<()> {
        // Validate a handoff before replacing any current state.
        let mut restored = Self::new(self.next.into());
        for (at, bytes) in parts {
            if at == 0 || bytes.as_bytes().is_empty() {
                return Err(PyValueError::new_err("Invalid pending segment"));
            }
            restored.insert(at, bytes.as_bytes())?;
        }
        self.segments = restored.segments;
        self.queued = restored.queued;
        Ok(())
    }

    fn feed<'py>(
        &mut self,
        py: Python<'py>,
        seq: u32,
        mut data: &[u8],
        now: f64,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let delta = seq.wrapping_sub(self.next) as i32;
        if delta < 0 {
            data = &data[data.len().min(delta.unsigned_abs() as usize)..];
        }
        let at = delta.max(0) as usize;
        if self.segments.is_empty() && at == 0 && data.len() <= LIMIT {
            self.next = self.next.wrapping_add(data.len() as u32);
            self.gap_since = None;
            return Ok(PyBytes::new_bound(py, data));
        }
        if !data.is_empty() {
            self.insert(at, data)?;
        }
        let mut result = Vec::new();
        let mut used = 0;
        for (offset, bytes) in &self.segments {
            if *offset > result.len() {
                break;
            }
            let skip = result.len() - offset;
            if skip < bytes.len() {
                result.extend_from_slice(&bytes[skip..]);
            }
            self.queued -= bytes.len();
            used += 1;
        }
        if used > 0 {
            self.segments.drain(..used);
            self.next = self.next.wrapping_add(result.len() as u32);
            for (offset, _) in &mut self.segments {
                *offset -= result.len();
            }
        }
        if self.segments.is_empty() {
            self.gap_since = None;
        } else {
            self.gap_since.get_or_insert(now);
        }
        Ok(PyBytes::new_bound(py, &result))
    }
}

impl Stream {
    fn insert(&mut self, at: usize, data: &[u8]) -> PyResult<()> {
        if at > LIMIT {
            return Err(PyValueError::new_err("TCP gap exceeds limit"));
        }
        for (pos, old) in &self.segments {
            if *pos == at && old == data {
                return Ok(());
            }
            if *pos >= at + data.len() {
                break;
            }
            let lo = at.max(*pos);
            let hi = (at + data.len()).min(pos + old.len());
            if hi > lo && old[lo - pos..hi - pos] != data[lo - at..hi - at] {
                return Err(PyValueError::new_err("Conflicting TCP overlap"));
            }
        }
        if self.segments.len() >= MAX_SEGMENTS || self.queued + data.len() > LIMIT {
            return Err(PyValueError::new_err("TCP reassembly limit"));
        }
        let idx = self.segments.partition_point(|(pos, _)| *pos <= at);
        self.segments.insert(idx, (at, data.to_vec()));
        self.queued += data.len();
        Ok(())
    }
}

fn fixed<const N: usize>(input: &[u8]) -> PyResult<&[u8; N]> {
    input
        .try_into()
        .map_err(|_| PyValueError::new_err("Invalid protocol parameter length"))
}

type Decoded<'a> = (Bound<'a, PyBytes>, Bound<'a, PyBytes>);

#[pyfunction]
fn decode_server<'py>(
    py: Python<'py>,
    wire: &[u8],
    iv: &[u8],
    shuffle: &[u8],
) -> PyResult<Decoded<'py>> {
    if wire.len() > 65535 {
        return Err(PyValueError::new_err("Invalid server frame"));
    }
    decode_body(py, wire, iv, shuffle, None)
}

#[pyfunction]
#[pyo3(signature=(data,iv,shuffle,key=None))]
fn read_frame<'py>(
    py: Python<'py>,
    data: &[u8],
    iv: &[u8],
    shuffle: &[u8],
    key: Option<&[u8]>,
) -> PyResult<Option<Decoded<'py>>> {
    let n = protocol::header(data, fixed(iv)?, key.is_some()).ok_or_else(|| {
        PyValueError::new_err(if key.is_some() {
            "Client frame/IV mismatch"
        } else {
            "Frame/IV mismatch; reconnect required"
        })
    })?;
    data.get(4..4 + n)
        .map(|wire| decode_body(py, wire, iv, shuffle, key))
        .transpose()
}

fn decode_body<'py>(
    py: Python<'py>,
    wire: &[u8],
    iv: &[u8],
    shuffle: &[u8],
    key: Option<&[u8]>,
) -> PyResult<Decoded<'py>> {
    let iv = fixed(iv)?;
    let key = key.map(fixed).transpose()?;
    let next = protocol::advance(iv, fixed(shuffle)?);
    let plain = PyBytes::new_bound_with(py, wire.len(), |out| {
        protocol::decode(out, wire, iv, key);
        Ok(())
    })?;
    Ok((plain, PyBytes::new_bound(py, &next)))
}

#[pyfunction]
#[pyo3(signature=(data,iv,shuffle,client,attempts,start=None))]
fn alignment<'py>(
    py: Python<'py>,
    data: &[u8],
    iv: &[u8],
    shuffle: &[u8],
    client: bool,
    attempts: usize,
    start: Option<usize>,
) -> PyResult<Option<(usize, usize, Bound<'py, PyBytes>)>> {
    let iv = *fixed(iv)?;
    let table = fixed(shuffle)?;
    Ok(py
        .allow_threads(|| protocol::align(data, iv, table, client, start, attempts))
        .map(|(at, lost, key)| (at, lost, PyBytes::new_bound(py, &key))))
}

#[pyfunction]
fn equipment_ends(body: &[u8], count: usize, capacity: u16) -> Option<Vec<usize>> {
    protocol::equipment(body, count, capacity)
}

// Fast path for FrameLog's schema only. Commands, old formats and malformed
// records go to the existing reader, including its recovery rules.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame<'a> {
    t: f64,
    s: &'a str,
    h: &'a str,
    n: Option<u32>,
    c: Option<u8>,
    i: Option<i64>,
}

#[pyfunction]
fn frame_record<'py>(py: Python<'py>, line: &[u8]) -> PyResult<Option<Bound<'py, PyDict>>> {
    let Ok(frame) = serde_json::from_slice::<Frame>(line) else {
        return Ok(None);
    };
    let row = PyDict::new_bound(py);
    row.set_item("t", frame.t)?;
    row.set_item("s", frame.s)?;
    row.set_item("h", frame.h)?;
    if let Some(n) = frame.n {
        row.set_item("n", n)?;
    }
    if let Some(c) = frame.c {
        row.set_item("c", c)?;
    }
    if let Some(i) = frame.i {
        row.set_item("i", i)?;
    }
    Ok(Some(row))
}

#[pymodule]
fn cw_transport(module: &Bound<'_, PyModule>) -> PyResult<()> {
    #[cfg(windows)]
    {
        module.add_class::<Receiver>()?;
        module.add_function(wrap_pyfunction!(restore_v6, module)?)?;
    }
    facts::install(module)?;
    module.add_class::<history::Recording>()?;
    module.add_function(wrap_pyfunction!(ip::tcp_header, module)?)?;
    module.add_class::<Stream>()?;
    module.add_function(wrap_pyfunction!(read_frame, module)?)?;
    module.add_function(wrap_pyfunction!(alignment, module)?)?;
    module.add_function(wrap_pyfunction!(equipment_ends, module)?)?;
    module.add_function(wrap_pyfunction!(decode_server, module)?)?;
    module.add_function(wrap_pyfunction!(frame_record, module)?)?;
    Ok(())
}
