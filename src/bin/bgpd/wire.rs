//! Strict BGP-4 subset for a single-prefix, two-octet-AS lab session.
use ipnet::Ipv4Net;
use std::{
    io::{self, Read, Write},
    net::Ipv4Addr,
};

pub const OPEN: u8 = 1;
pub const UPDATE: u8 = 2;
pub const NOTIFICATION: u8 = 3;
pub const KEEPALIVE: u8 = 4;
const HEADER: usize = 19;
const LIMIT: usize = 4096;

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub fn write(out: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() > LIMIT - HEADER {
        return Err(invalid("message too long"));
    }
    let mut message = Vec::with_capacity(HEADER + payload.len());
    message.extend_from_slice(&[0xff; 16]);
    message.extend_from_slice(&((HEADER + payload.len()) as u16).to_be_bytes());
    message.push(kind);
    message.extend_from_slice(payload);
    out.write_all(&message)
}

pub fn read(input: &mut impl Read, expected: u8) -> io::Result<Vec<u8>> {
    let mut header = [0; HEADER];
    input.read_exact(&mut header)?;
    let len = u16::from_be_bytes([header[16], header[17]]) as usize;
    if header[..16] != [0xff; 16] || !(HEADER..=LIMIT).contains(&len) {
        return Err(invalid("invalid BGP marker or length"));
    }
    let mut data = vec![0; len - HEADER];
    input.read_exact(&mut data)?;
    if header[18] != expected {
        return Err(invalid("unexpected BGP message type"));
    }
    if expected == KEEPALIVE && !data.is_empty() {
        return Err(invalid("KEEPALIVE has a payload"));
    }
    Ok(data)
}

pub fn open(asn: u16, id: Ipv4Addr) -> Vec<u8> {
    let mut body = vec![4];
    body.extend_from_slice(&asn.to_be_bytes());
    // Hold time zero disables periodic keepalives for these short sessions.
    body.extend_from_slice(&[0, 0]);
    body.extend_from_slice(&id.octets());
    body.push(0);
    body
}

pub fn unicast(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified() && !ip.is_broadcast() && !ip.is_multicast()
}

pub fn check_open(body: &[u8], peer: u16, local_id: Ipv4Addr) -> io::Result<()> {
    let [4, hi, lo, 0, 0, a, b, c, d, 0] = *body else {
        return Err(invalid(
            "expected a BGP-4 OPEN with zero hold time and no options",
        ));
    };
    if u16::from_be_bytes([hi, lo]) != peer {
        return Err(invalid("unexpected peer AS"));
    }
    let id = Ipv4Addr::new(a, b, c, d);
    if !unicast(id) || id == local_id {
        return Err(invalid("invalid peer router ID"));
    }
    Ok(())
}

fn nlri(prefix: Ipv4Net) -> Vec<u8> {
    let bits = prefix.prefix_len();
    let mut encoded = vec![bits];
    encoded.extend_from_slice(&prefix.network().octets()[..usize::from(bits.div_ceil(8))]);
    encoded
}

pub fn withdraw(prefix: Ipv4Net) -> Vec<u8> {
    let addr = nlri(prefix);
    let mut body = (addr.len() as u16).to_be_bytes().to_vec();
    body.extend(addr);
    body.extend_from_slice(&[0, 0]);
    body
}

pub fn announce(prefix: Ipv4Net, asn: u16, hop: Ipv4Addr) -> Vec<u8> {
    let mut attrs = vec![0x40, 1, 1, 0, 0x40, 2, 4, 2, 1];
    attrs.extend_from_slice(&asn.to_be_bytes());
    attrs.extend_from_slice(&[0x40, 3, 4]);
    attrs.extend_from_slice(&hop.octets());
    let mut body = vec![0, 0];
    body.extend_from_slice(&(attrs.len() as u16).to_be_bytes());
    body.extend(attrs);
    body.extend(nlri(prefix));
    body
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub path: Vec<u16>,
    pub hop: Ipv4Addr,
}

pub fn import(body: &[u8], allowed: Ipv4Net, peer: u16, local: u16) -> io::Result<Route> {
    let [0, 0, hi, lo, rest @ ..] = body else {
        return Err(invalid("expected announcement"));
    };
    let (mut attrs, dest) = rest
        .split_at_checked(usize::from(u16::from_be_bytes([*hi, *lo])))
        .ok_or_else(|| invalid("truncated path attributes"))?;
    if dest != nlri(allowed) {
        return Err(invalid("prefix outside import policy"));
    }
    let mut origin = false;
    let mut path = None;
    let mut hop = None;
    while !attrs.is_empty() {
        let [0x40, kind, len, rest @ ..] = attrs else {
            return Err(invalid("unsupported attribute flags or truncated header"));
        };
        let (value, next) = rest
            .split_at_checked(*len as usize)
            .ok_or_else(|| invalid("truncated attribute"))?;
        match (*kind, value) {
            (1, [0..=2]) if !origin => origin = true,
            (2, [2, count, ases @ ..])
                if path.is_none() && *count > 0 && ases.len() == usize::from(*count) * 2 =>
            {
                let sequence: Vec<_> = ases
                    .chunks_exact(2)
                    .map(|p| u16::from_be_bytes([p[0], p[1]]))
                    .collect();
                if sequence.first() != Some(&peer)
                    || sequence.contains(&local)
                    || sequence.contains(&0)
                {
                    return Err(invalid("unexpected peer or loop in AS path"));
                }
                path = Some(sequence);
            }
            (3, [a, b, c, d]) if hop.is_none() => hop = Some(Ipv4Addr::new(*a, *b, *c, *d)),
            _ => return Err(invalid("duplicate, invalid or unsupported attribute")),
        }
        attrs = next;
    }
    if !origin {
        return Err(invalid("missing ORIGIN"));
    }
    Ok(Route {
        path: path.ok_or_else(|| invalid("missing AS_PATH"))?,
        hop: hop
            .filter(|ip| unicast(*ip))
            .ok_or_else(|| invalid("invalid NEXT_HOP"))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn known_wire_bytes() -> io::Result<()> {
        let prefix = "198.51.100.128/25"
            .parse()
            .map_err(|_| invalid("test prefix"))?;
        let hop = Ipv4Addr::new(192, 0, 2, 2);
        let mut frame = vec![];
        write(&mut frame, OPEN, &open(64513, hop))?;
        assert_eq!(&frame[..16], &[255; 16]);
        assert_eq!(&frame[16..], &[0, 29, 1, 4, 252, 1, 0, 0, 192, 0, 2, 2, 0]);
        assert_eq!(
            announce(prefix, 64513, hop),
            [
                0, 0, 0, 18, 64, 1, 1, 0, 64, 2, 4, 2, 1, 252, 1, 64, 3, 4, 192, 0, 2, 2, 25, 198,
                51, 100, 128
            ]
        );
        assert_eq!(withdraw(prefix), [0, 5, 25, 198, 51, 100, 128, 0, 0]);
        Ok(())
    }

    #[test]
    fn reject_invalid_frames() {
        for len in [0u16, 18, 4097, 65535] {
            let mut frame = [255; 19];
            frame[16..18].copy_from_slice(&len.to_be_bytes());
            frame[18] = KEEPALIVE;
            assert!(read(&mut &frame[..], KEEPALIVE).is_err());
        }
        let mut malformed = [0; 19];
        malformed[17] = 19;
        malformed[18] = KEEPALIVE;
        assert!(read(&mut &malformed[..], KEEPALIVE).is_err());
    }

    #[test]
    fn reject_truncation_wrong_peer_wrong_prefix_and_loops() -> io::Result<()> {
        let prefix = "203.0.113.0/24"
            .parse()
            .map_err(|_| invalid("test prefix"))?;
        let mut data = announce(prefix, 64513, Ipv4Addr::new(192, 0, 2, 2));
        for n in 0..data.len() {
            assert!(import(&data[..n], prefix, 64513, 64512).is_err());
        }
        assert!(import(&data, prefix, 64514, 64512).is_err());
        assert!(import(&data, Ipv4Net::default(), 64513, 64512).is_err());
        data[3] += 2;
        data[10] += 2;
        data[12] = 2;
        data.splice(15..15, 64512u16.to_be_bytes());
        assert!(import(&data, prefix, 64513, 64512).is_err());
        assert_eq!(import(&data, prefix, 64513, 64511)?.path, [64513, 64512]);
        Ok(())
    }
}
