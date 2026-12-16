//! Both directions share one authenticated-by-ownership TCP connection.
//! Keep transport state separate from the business ledger.
use crate::{
    business::{normalize, short, word},
    profile::{DES, KEY, SHUFFLE},
};
use cw_transport::{protocol, stream::Stream};
use des::{
    cipher::{BlockDecrypt, KeyInit},
    TdesEde2,
};
use std::collections::HashMap;

fn table(d: &[u8]) -> Option<HashMap<u16, u16>> {
    if d.len() < 14
        || d[..2] != [50, 0]
        || word(d, 2) as usize != d.len() - 6
        || !(d.len() - 6).is_multiple_of(8)
    {
        return None;
    }
    let cipher = TdesEde2::new((&DES).into());
    let mut buf = d[6..].to_vec();
    for block in buf.as_chunks_mut::<8>().0 {
        cipher.decrypt_block(block.into())
    }
    let text = std::str::from_utf8(buf.split(|x| *x == 0).next()?)
        .ok()?
        .trim_end_matches(' ');
    let mut fields = text.split('|');
    let count = fields.next()?.parse::<usize>().ok()?;
    let mut map = HashMap::new();
    for (index, value) in fields.enumerate() {
        if value.is_empty()
            || !value.bytes().all(|b| b.is_ascii_digit())
            || map
                .insert(value.parse().ok()?, index.try_into().ok()?)
                .is_some()
        {
            return None;
        }
    }
    (count == map.len()).then_some(map)
}
const GREETING: &[u8; 11] = &[19, 0, 1, 0, 1, 0, 0, 0, 1, 0, 48];
// Account for fragmented, successful local proxy replies. No forwarding,
// target selection, credential inspection, or generic search for magic bytes.
fn connect_end(data: &[u8]) -> Decode<Option<usize>> {
    // CONNECT may include informational responses before the final success.
    // Never scan past the cumulative header limit, even with fragmented input.
    let mut at = 0;
    let bounded = &data[..data.len().min(8192)];
    for _ in 0..5 {
        let header = &bounded[at..];
        let Some(i) = header.windows(4).position(|s| s == b"\r\n\r\n") else {
            return if data.len() >= 8192 {
                Err("proxy header limit")
            } else {
                Ok(None)
            };
        };
        if i < 12
            || !matches!(header.get(..9), Some(b"HTTP/1.1 " | b"HTTP/1.0 "))
            || !header[9..12].iter().all(u8::is_ascii_digit)
            || !matches!(header[12], b' ' | b'\r')
        {
            return Err("invalid proxy status");
        }
        at += i + 4;
        match header[9] {
            b'2' => return Ok(Some(at)),
            b'1' if &header[9..12] != b"101" => continue,
            _ => return Err("proxy refused"),
        }
    }
    Err("too many proxy responses")
}
pub fn initial(data: &[u8]) -> bool {
    !data.is_empty()
        && [&[19, 0, 1, 0][..], &[5, 0], &[5, 2], &[0, 90], b"HTTP/1."]
            .iter()
            .any(|p| data.starts_with(p) || p.starts_with(data))
}
fn greeting_at(data: &[u8]) -> Decode<Option<usize>> {
    let mut at = 0;
    for _ in 0..2 {
        let Some(n) = proxy_prefix(&data[at..])? else {
            return Ok(None);
        };
        if n == 0 {
            break;
        }
        at += n;
        if at > 8192 {
            return Err("proxy header limit");
        }
        if data.len() < at {
            return Ok(None);
        }
    }
    if data.len() < at + 21 {
        return Ok(None);
    }
    if data[at..at + 11] != *GREETING {
        return Err("unknown greeting");
    }
    Ok(Some(at))
}
fn proxy_prefix(data: &[u8]) -> Decode<Option<usize>> {
    let at = match data.first() {
        Some(0) => {
            if data.len() < 8 {
                return Ok(None);
            }
            if data[1] != 90 {
                return Err("SOCKS4 refused");
            }
            8
        }
        Some(5) => {
            if data.len() < 2 {
                return Ok(None);
            }
            // Only server status codes. Never inspect authentication fields.
            let head = match data[1] {
                0 => 2,
                2 if data.len() < 4 => return Ok(None),
                2 if data[2..4] == [1, 0] => 4,
                _ => return Err("unsupported SOCKS reply"),
            };
            let reply = &data[head..];
            if reply.len() < 4 {
                return Ok(None);
            }
            if reply[..3] != [5, 0, 0] {
                return Err("SOCKS refused");
            }
            head + match reply[3] {
                1 => 10,
                4 => 22,
                3 if reply.len() < 5 => return Ok(None),
                3 if reply[4] > 0 => 7 + reply[4] as usize,
                _ => return Err("invalid address type"),
            }
        }
        Some(b'H') => {
            let Some(head) = connect_end(data)? else {
                return Ok(None);
            };
            head
        }
        _ => 0,
    };
    Ok(Some(at))
}
#[derive(Default)]
struct Side {
    stream: Option<Stream>,
    syn: Option<u32>,
    buf: Vec<u8>,
    iv: Option<[u8; 4]>,
}
#[derive(Default)]
pub struct Connection {
    sides: [Side; 2],
    map: HashMap<u16, u16>,
}
pub enum Event {
    Server(Vec<u8>),
    Client(Option<u16>, Vec<u8>),
}
type Decode<T> = Result<T, &'static str>;
impl Connection {
    // The OS already reordered this direction. Use exactly the same frame
    // decoder as the passive path without duplicating TCP reconstruction.
    pub fn ordered(&mut self, client: bool, part: &[u8], t: f64) -> Decode<Vec<Event>> {
        let side = &mut self.sides[usize::from(client)];
        if client && side.iv.is_none() {
            return Ok(vec![]);
        }
        self.decode(client, part, t)
    }
    pub fn feed(
        &mut self,
        client: bool,
        seq: u32,
        flags: u8,
        data: &[u8],
        t: f64,
    ) -> Decode<Vec<Event>> {
        let side = &mut self.sides[usize::from(client)];
        if flags & 2 != 0 && side.syn != Some(seq) {
            *side = Side {
                syn: Some(seq),
                stream: Some(Stream::new(seq.wrapping_add(1).into())),
                iv: side.iv,
                ..Default::default()
            };
        }
        if data.is_empty() {
            return Ok(vec![]);
        }
        // A greeting can be the first owned packet of a fast loopback flow.
        if side.stream.is_none() && (!client && initial(data) || client && side.iv.is_some()) {
            side.stream = Some(Stream::new(seq.into()));
        }
        let Some(stream) = side.stream.as_mut() else {
            return Ok(vec![]);
        };
        let part = stream.feed(seq.wrapping_add(u32::from(flags & 2 != 0)), data, t)?;
        if stream.gap_since.is_some_and(|start| t - start > 5.) {
            return Err("TCP gap");
        }
        self.decode(client, &part, t)
    }
    fn decode(&mut self, client: bool, part: &[u8], t: f64) -> Decode<Vec<Event>> {
        let side = &mut self.sides[usize::from(client)];
        if side.buf.len() + part.len() > 1024 * 1024 {
            return Err("frame limit");
        }
        side.buf.extend_from_slice(part);
        if !client && side.iv.is_none() {
            let Some(at) = greeting_at(&side.buf)? else {
                return Ok(vec![]);
            };
            side.buf.drain(..at);
            let civ = side.buf[11..15].try_into().unwrap();
            side.iv = Some(side.buf[15..19].try_into().unwrap());
            side.buf.drain(..21);
            if at > 0 {
                self.sides[1].buf.clear()
            }
            self.sides[1].iv = Some(civ);
        }
        let mut out = Vec::new();
        for (index, s) in self.sides.iter_mut().enumerate() {
            let Some(mut iv) = s.iv else { continue };
            let mut offset = 0;
            while s.buf.len() - offset >= 4 {
                let tail = &s.buf[offset..];
                let Some(n) = protocol::header(tail, &iv, index == 1) else {
                    if let Some((skip, _, key)) =
                        protocol::align(tail, iv, &SHUFFLE, index == 1, None, 64)
                    {
                        offset += skip;
                        iv = key;
                        continue;
                    }
                    return Err("frame mismatch");
                };
                if tail.len() < n + 4 {
                    break;
                }
                let mut d = vec![0; n];
                protocol::decode(&mut d, &tail[4..4 + n], &iv, (index == 1).then_some(&KEY));
                iv = protocol::advance(&iv, &SHUFFLE);
                offset += n + 4;
                let op = short(&d, 0);
                if index == 1 {
                    out.push(Event::Client(
                        self.map.get(&op).map(|v| normalize(*v, t, 0, true)),
                        d,
                    ));
                } else {
                    if op == 50 {
                        if let Some(map) = table(&d) {
                            self.map = map
                        }
                    }
                    d[..2].copy_from_slice(&normalize(op, t, 0, false).to_le_bytes());
                    out.push(Event::Server(d));
                }
            }
            s.iv = Some(iv);
            s.buf.drain(..offset);
        }
        Ok(out)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_informational_response() {
        for bad in [
            b"HTTP/1.1 101 Switching Protocols\r\n\r\n".as_slice(),
            b"HTTP/1.1 103 Early Hints\r\n\r\nHTTP/1.1 403 Denied\r\n\r\n",
            b"HTTP/1.1 20\r\n\r\n",
        ] {
            assert!(greeting_at(bad).is_err())
        }
        assert!(connect_end(&b"HTTP/1.1 100 Continue\r\n\r\n".repeat(5)).is_err());
        assert!(connect_end(&[b'H'; 8192]).is_err());
        assert!(!initial(b""));
        assert!(!initial(b"GET "));
    }
    #[test]
    fn local_proxy_preamble_then_game() {
        let mut head = vec![5, 0, 5, 0, 0, 4];
        head.extend([0; 18]);
        for mut response in [
            head,
            vec![0, 90, 0, 0, 0, 0, 0, 0],
            vec![5, 2, 1, 0, 5, 0, 0, 3, 1, b'a', 0, 0],
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n\r\n".to_vec(),
            b"HTTP/1.0 204\r\n\r\n".to_vec(),
            b"HTTP/1.1 200 Connection established\r\n\r\n".to_vec(),
        ] {
            let mut c = Connection::default();
            for client in [true, false] {
                c.feed(client, 0, 2, &[], 0.).unwrap();
            }
            c.feed(true, 1, 16, &[5, 1, 0, 5, 1, 0], 0.).unwrap();
            response.extend(GREETING);
            response.extend(b"abcdabcd00");
            for (n, part) in response.chunks(2).enumerate() {
                c.feed(false, (1 + n * 2) as u32, 16, part, 0.).unwrap();
            }
            assert!(c.sides[1].buf.is_empty());
            assert_eq!(c.sides[1].iv, Some(*b"abcd"));
        }
        assert!(greeting_at(b"HTTP/1.1 403 Denied\r\n\r\n").is_err());
        assert!(greeting_at(&[5, 0, 5, 1, 0, 4]).is_err());
    }
    #[test]
    fn fast_loopback_connection_before_owner_refresh() {
        for header in [
            &[][..],
            &[0, 90, 0, 0, 0, 0, 0, 0],
            &[5, 0, 5, 0, 0, 1, 0, 0, 0, 0, 0, 0],
            b"HTTP/1.1 200 OK\r\n\r\n",
        ] {
            let mut data = header.to_vec();
            data.extend(GREETING);
            data.extend(b"abcdabcd00");
            for split in 1..data.len() {
                let mut c = Connection::default();
                let seq = u32::MAX - 5;
                c.feed(false, seq, 16, &data[..split], 0.).unwrap();
                assert!(c.sides[1].iv.is_none());
                c.feed(
                    false,
                    seq.wrapping_add(split as u32),
                    16,
                    &data[split..],
                    0.01,
                )
                .unwrap();
                assert_eq!(c.sides[1].iv, Some(*b"abcd"));
            }
        }
    }
    #[test]
    fn fragmented_greeting_both_directions_and_duplicate() {
        let mut c = Connection::default();
        let mut bytes = vec![19, 0, 1, 0, 1, 0, 0, 0, 1, 0, 48];
        bytes.extend(b"abcdabcd00");
        let mut all = Vec::new();
        for client in [false, true] {
            let seq = u32::MAX - 7;
            c.feed(client, seq, 2, &[], 0.).unwrap();
            let mut packet = if client { vec![] } else { bytes.clone() };
            let h = u16::from_le_bytes(*b"cd") ^ if client { 223 } else { 65534 };
            packet.extend(h.to_le_bytes());
            packet.extend((h ^ 4).to_le_bytes());
            let mut body = [0; 4];
            if client {
                protocol::decode(&mut body, b"test", b"abcd", Some(&KEY));
            } else {
                body = [97, 97, 98, 99]
            }
            packet.extend(body);
            for (i, part) in packet.chunks(3).enumerate() {
                let at = seq.wrapping_add((1 + i * 3) as u32);
                all.extend(c.feed(client, at, 16, part, 0.).unwrap());
                assert!(c.feed(client, at, 16, part, 0.).unwrap().is_empty())
            }
        }
        assert_eq!(all.len(), 2);
        assert!(matches!(&all[0],Event::Server(v) if v==&[0,0,1,2]));
        assert!(matches!(&all[1],Event::Client(None,v) if v==b"test"));
    }
}

// Local acceptance test only. No user packet data in the source tree or output.
#[cfg(test)]
#[test]
fn local_stream_reference() -> crate::Result<()> {
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    let Some(path) = std::env::var_os("CW_OFFLINE_REFERENCE") else {
        return Ok(());
    };
    let index: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let mut total = [0usize; 2];
    for file in index.as_array().unwrap() {
        let data = std::fs::read(file["path"].as_str().unwrap())?;
        let json: Value =
            serde_json::from_slice(data.strip_prefix(&[239, 187, 191]).unwrap_or(&data))?;
        for check in file["cases"].as_array().unwrap() {
            let row = |i: usize| &json[check["indices"][i].as_u64().unwrap() as usize];
            let mut c = Connection::default();
            for (i, count) in total.iter_mut().enumerate() {
                let client = i == 1;
                if check["indices"][i].is_null() {
                    continue;
                }
                let mut seq = u32::MAX - 255;
                c.feed(client, seq, 2, &[], 0.)?;
                seq = seq.wrapping_add(1);
                let mut digest = Sha256::new();
                let mut send = |data: &[u8]| -> crate::Result<()> {
                    for chunk in data.chunks(137) {
                        for event in c.feed(client, seq, 16, chunk, 0.)? {
                            match event {
                                Event::Server(b) if !client => digest.update(b),
                                Event::Client(_, b) if client => digest.update(b),
                                _ => return Err("flow mismatch".into()),
                            }
                            *count += 1;
                        }
                        seq = seq.wrapping_add(chunk.len() as u32);
                    }
                    Ok(())
                };
                if !client {
                    send(&hex::decode(row(i)["greeting_hex"].as_str().unwrap())?)?;
                }
                for msg in row(i)["messages"].as_array().unwrap() {
                    for key in ["header", "body"] {
                        send(&hex::decode(msg[key].as_str().unwrap())?)?;
                    }
                }
                assert!(
                    check["digest"][i] == hex::encode(digest.finalize()),
                    "decoded stream mismatch"
                );
            }
        }
    }
    assert!(total.iter().all(|n| *n > 0));
    println!(
        "Matched {} server frames and {} client frames",
        total[0], total[1]
    );
    Ok(())
}
