//! Streaming replay of closed recordings. Offsets always count uncompressed
//! bytes, including control records. The live, still growing file stays outside.
use crate::Frame;
use flate2::read::MultiGzDecoder;
use pyo3::{
    prelude::*,
    types::{PyBytes, PyDict, PyList},
};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::PathBuf,
};

#[pyclass(module = "cw_transport")]
pub struct Recording {
    input: BufReader<io::Take<MultiGzDecoder<BufReader<File>>>>,
    offset: u64,
    latest: u32,
}
fn hex(bytes: &[u8]) -> Option<Vec<u8>> {
    let (pairs, odd) = bytes.as_chunks::<2>();
    if !odd.is_empty() {
        return None;
    }
    fn nibble(v: u8) -> Option<u8> {
        match v {
            b'0'..=b'9' => Some(v - b'0'),
            b'a'..=b'f' => Some(v - b'a' + 10),
            b'A'..=b'F' => Some(v - b'A' + 10),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(pairs.len());
    for [a, b] in pairs {
        out.push(nibble(*a)? << 4 | nibble(*b)?)
    }
    Some(out)
}

impl Recording {
    fn block(&mut self) -> io::Result<Vec<u8>> {
        // Read several whole lines with the GIL released. Ignore an incomplete
        // final line, including one cut by the recorded handoff boundary.
        let mut block = Vec::with_capacity(128 * 1024);
        while block.len() < 64 * 1024 {
            let n = (&mut self.input)
                .take(1024 * 1024)
                .read_until(b'\n', &mut block)?;
            if n == 0 {
                break;
            }
            if !block.ends_with(b"\n") {
                if n == 1024 * 1024 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Oversize recording line",
                    ));
                }
                block.truncate(block.len() - n);
                break;
            }
        }
        Ok(block)
    }
}

#[pymethods]
impl Recording {
    #[new]
    #[pyo3(signature=(path,latest,limit=None))]
    fn new(path: PathBuf, latest: u32, limit: Option<u64>) -> io::Result<Self> {
        let gz = MultiGzDecoder::new(BufReader::new(File::open(path)?));
        Ok(Self {
            input: BufReader::new(gz.take(limit.unwrap_or(u64::MAX))),
            offset: 0,
            latest,
        })
    }
    fn batch<'py>(&mut self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let block = py.allow_threads(|| self.block())?;
        let items = PyList::empty_bound(py);
        for line in block.split_inclusive(|&b| b == b'\n') {
            self.offset += line.len() as u64;
            // Only bypass renumbering when the stored map is already current.
            // Malformed hex, commands and unknown schemas use the legacy path.
            let parsed = serde_json::from_slice::<Frame>(line).ok().and_then(|f| {
                if f.n != Some(self.latest) || self.latest == 0 {
                    return None;
                }
                let body = hex(f.h.as_bytes())?;
                Some((f, body))
            });
            if let Some((f, body)) = parsed {
                let r = PyDict::new_bound(py);
                r.set_item(pyo3::intern!(py, "t"), f.t)?;
                r.set_item(pyo3::intern!(py, "s"), f.s)?;
                r.set_item(pyo3::intern!(py, "n"), self.latest)?;
                if let Some(c) = f.c {
                    r.set_item(pyo3::intern!(py, "c"), c)?;
                }
                if let Some(i) = f.i {
                    r.set_item(pyo3::intern!(py, "i"), i)?;
                }
                items.append((self.offset, r, PyBytes::new_bound(py, &body)))?;
            } else {
                items.append((self.offset, PyBytes::new_bound(py, line), py.None()))?;
            }
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_hex() {
        assert_eq!(hex(b"01aBFF"), Some(vec![1, 171, 255]));
        assert_eq!(hex(b"01z0"), None);
        assert_eq!(hex(b"01a"), None);
    }
}
