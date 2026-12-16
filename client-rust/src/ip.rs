//! Bounded, stateless parsing. Keep the payload in the caller until process
//! ownership has been checked. Never concatenate IP fragments as TCP segments.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

fn formatted(ip: IpAddr) -> String {
    let IpAddr::V6(addr) = ip else {
        return ip.to_string();
    };
    // Match Python ipaddress / the ownership table for v4-mapped sockets.
    if addr.to_ipv4_mapped().is_some() {
        let parts = addr.segments();
        format!("::ffff:{:x}:{:x}", parts[6], parts[7])
    } else {
        addr.to_string()
    }
}

pub type Header = (String, u16, String, u16, u32, u8, usize, usize);

#[cfg_attr(feature = "python", pyo3::pyfunction)]
pub fn tcp_header(raw: &[u8]) -> Option<Header> {
    let (a, p, b, q, seq, flags, at, end) = tcp_view(raw)?;
    Some((formatted(a), p, formatted(b), q, seq, flags, at, end))
}
pub type TcpView = (IpAddr, u16, IpAddr, u16, u32, u8, usize, usize);
/// Retain binary addresses on the native path. Only legacy Python callers
/// require textual addresses, including their mapped IPv6 spelling.
pub fn tcp_view(raw: &[u8]) -> Option<TcpView> {
    if raw.len() < 40 {
        return None;
    }
    let be16 = |i: usize| u16::from_be_bytes([raw[i], raw[i + 1]]);
    let (offset, total) = match raw[0] >> 4 {
        4 => {
            let at = usize::from(raw[0] & 15) * 4;
            if raw[9] != 6 || at < 20 || be16(6) & 0x3fff != 0 {
                return None;
            }
            (at, usize::from(be16(2)))
        }
        6 => {
            let total = 40 + usize::from(be16(4));
            let packet = raw.get(..total)?;
            let (mut proto, mut at) = (packet[6], 40);
            for _ in 0..8 {
                if proto == 6 {
                    break;
                }
                if !matches!(proto, 0 | 43 | 60) || at + 2 > total {
                    return None;
                }
                proto = packet[at];
                at += 8 * (1 + usize::from(packet[at + 1]));
            }
            if proto != 6 {
                return None;
            }
            (at, total)
        }
        _ => return None,
    };
    if total > raw.len() || offset + 20 > total {
        return None;
    }
    let size = 4 * usize::from(raw[offset + 12] >> 4);
    if size < 20 || offset + size > total {
        return None;
    }
    let (src, dst) = if raw[0] >> 4 == 4 {
        let ip =
            |i: usize| IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(&raw[i..i + 4]).unwrap()));
        (ip(12), ip(16))
    } else {
        (
            IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&raw[8..24]).ok()?)),
            IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&raw[24..40]).ok()?)),
        )
    };
    let seq = u32::from_be_bytes(raw[offset + 4..offset + 8].try_into().unwrap());
    Some((
        src,
        be16(offset),
        dst,
        be16(offset + 2),
        seq,
        raw[offset + 13],
        offset + size,
        total,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds_and_extensions() {
        let mut raw = [0; 70];
        raw[0] = 0x60;
        raw[5] = 30;
        raw[6] = 60;
        raw[40] = 6;
        raw[60] = 0x50;
        for n in 0..70 {
            assert!(tcp_header(&raw[..n]).is_none())
        }
        assert_eq!(tcp_header(&raw).unwrap().6, 68);
        raw[6] = 44;
        assert!(tcp_header(&raw).is_none());
        raw[6] = 60;
        raw[41] = 255;
        assert!(tcp_header(&raw).is_none());
        raw.fill(0);
        raw[0] = 0x45;
        raw[3] = 40;
        raw[9] = 6;
        raw[32] = 0x50;
        assert_eq!(tcp_header(&raw).unwrap().7, 40);
        raw[6] = 32;
        assert!(tcp_header(&raw).is_none());
    }
}
