//! Client addresses: whether one is on the home network, and the key failed sign-ins are counted under.
//!
//! The home network here is what can't be routed from the internet: loopback, the private IPv4 ranges, link-local,
//! and IPv6 unique local addresses. The web layer decides which address a request comes from (the socket's, or the one
//! a proxy of the owner's list, [`Net`], names in `X-Forwarded-For`) and passes the answer in
//! [`crate::Client::local`], so this is the default, not the only rule.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// IPv4 addresses inside IPv6 (`::ffff:a.b.c.d`) as the IPv4 address they are, so one address has one spelling.
pub fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

fn local_v4(a: Ipv4Addr) -> bool {
    // 127/8 loopback, 10/8, 172.16/12, 192.168/16 private, 169.254/16 link-local
    a.is_loopback() || a.is_private() || a.is_link_local()
}

fn local_v6(a: Ipv6Addr) -> bool {
    let first = a.segments()[0];
    a.is_loopback()
        // fc00::/7: unique local addresses (the IPv6 private range)
        || (first & 0xfe00) == 0xfc00
        // fe80::/10: link-local
        || (first & 0xffc0) == 0xfe80
}

/// Whether an address is on the local network: loopback, private (10/8, 172.16/12, 192.168/16, fc00::/7) or
/// link-local (169.254/16, fe80::/10), for IPv4 and IPv6 (IPv4 written inside IPv6 included).
pub fn is_local(ip: IpAddr) -> bool {
    match canonical(ip) {
        IpAddr::V4(a) => local_v4(a),
        IpAddr::V6(a) => local_v6(a),
    }
}

/// An address as it arrives in a socket or a header: with or without a port (`192.0.2.1:443`, `[2001:db8::1]:443`),
/// with an IPv6 zone (`fe80::1%eth0`), IPv4 inside IPv6. `None`: not an address.
pub fn parse_address(text: &str) -> Option<IpAddr> {
    let s = text.trim();
    if s.is_empty() || s.len() > 100 {
        return None;
    }
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Some(canonical(ip));
    }
    if let Ok(sa) = s.parse::<std::net::SocketAddr>() {
        return Some(canonical(sa.ip()));
    }
    // a bracketed IPv6 without a port, or with a zone (`[fe80::1%eth0]:443`): nothing but a port after the bracket
    let inner = match s.strip_prefix('[') {
        Some(r) => {
            let (inner, rest) = r.split_once(']')?;
            if !(rest.is_empty() || rest.strip_prefix(':').is_some_and(|p| p.parse::<u16>().is_ok())) {
                return None;
            }
            inner
        }
        None => s,
    };
    // a zone is for IPv6 only, and is a name or a number
    let (addr, zone) = inner.split_once('%').map_or((inner, None), |(a, z)| (a, Some(z)));
    if zone.is_some_and(|z| z.is_empty() || !z.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))) {
        return None;
    }
    // (a plain address was read above: here it is bracketed or has a zone, which IPv4 never has)
    match addr.parse::<IpAddr>().ok()? {
        v6 @ IpAddr::V6(_) => Some(canonical(v6)),
        IpAddr::V4(_) => None,
    }
}

/// An address or a range of them (`192.0.2.5`, `192.0.2.0/24`, `2001:db8::/64`), as the owner's list of reverse proxies
/// names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Net {
    /// The first address of the range.
    first: IpAddr,
    bits: u8,
}

/// An address's first `bits` bits, the rest 0.
fn masked(ip: IpAddr, bits: u8) -> IpAddr {
    match ip {
        IpAddr::V4(a) => {
            let m = u32::MAX.checked_shl(32 - u32::from(bits.min(32))).unwrap_or(0);
            IpAddr::V4(Ipv4Addr::from(u32::from(a) & m))
        }
        IpAddr::V6(a) => {
            let m = u128::MAX.checked_shl(128 - u32::from(bits.min(128))).unwrap_or(0);
            IpAddr::V6(Ipv6Addr::from(u128::from(a) & m))
        }
    }
}

impl Net {
    /// Reads an address or a range. `None`: not one, or one so wide (an IPv4 range below /8, an IPv6 one below /7)
    /// that it is no list of proxies.
    pub fn parse(text: &str) -> Option<Net> {
        let (addr, bits) = text.trim().split_once('/').map_or((text.trim(), None), |(a, b)| (a, Some(b)));
        let first = canonical(addr.parse::<IpAddr>().ok()?);
        let (least, most) = if first.is_ipv4() { (8, 32) } else { (7, 128) };
        let bits = match bits {
            None => most,
            Some(b) if b.bytes().all(|c| c.is_ascii_digit()) => b.parse::<u8>().ok()?,
            Some(_) => return None,
        };
        (least..=most).contains(&bits).then(|| Net { first: masked(first, bits), bits })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = canonical(ip);
        ip.is_ipv4() == self.first.is_ipv4() && masked(ip, self.bits) == self.first
    }
}

impl std::fmt::Display for Net {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let one = if self.first.is_ipv4() { 32 } else { 128 };
        if self.bits == one { write!(f, "{}", self.first) } else { write!(f, "{}/{}", self.first, self.bits) }
    }
}

/// The key failed tries from an address are counted under: the address itself for IPv4, the /64 for IPv6 (one home
/// or one server gets a whole /64, so counting single IPv6 addresses would let it try 2^64 times).
pub(crate) fn throttle_key(ip: IpAddr) -> String {
    match canonical(ip) {
        IpAddr::V4(a) => a.to_string(),
        IpAddr::V6(a) => {
            let s = a.segments();
            format!("{}/64", Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_range_holds_its_addresses_and_no_others() {
        let net = |s: &str| Net::parse(s).unwrap();
        let ip = |s: &str| parse_address(s).unwrap();
        assert!(net("192.0.2.5").contains(ip("192.0.2.5")) && net("192.0.2.5").contains(ip("::ffff:192.0.2.5")));
        assert!(!net("192.0.2.5").contains(ip("192.0.2.6")));
        assert!(net("192.0.2.77/25").contains(ip("192.0.2.127")) && !net("192.0.2.77/25").contains(ip("192.0.2.128")));
        assert!(net("2001:db8::/64").contains(ip("2001:db8::ffff:1")));
        assert!(!net("2001:db8::/64").contains(ip("2001:db8:0:1::1")));
        assert!(!net("2001:db8::/64").contains(ip("192.0.2.5")));
        // as they are kept
        let kept: Vec<String> = [" 192.0.2.77/24 ", "192.0.2.5/32", "2001:DB8:0::1", "::ffff:192.0.2.9"]
            .iter()
            .map(|s| net(s).to_string())
            .collect();
        assert_eq!(kept, ["192.0.2.0/24", "192.0.2.5", "2001:db8::1", "192.0.2.9"]);
        // not a range, or nearly the whole internet
        for bad in ["", "nas.lan", "192.0.2.0/33", "192.0.2.0/", "192.0.2.0/+24", "0.0.0.0/0", "::/0"] {
            assert_eq!(Net::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn ipv6_counts_by_its_64() {
        let a = parse_address("2001:db8:1:2:aaaa::1").unwrap();
        let b = parse_address("2001:db8:1:2:bbbb::2").unwrap();
        let c = parse_address("2001:db8:1:3::1").unwrap();
        assert_eq!(throttle_key(a), "2001:db8:1:2::/64");
        assert_eq!(throttle_key(a), throttle_key(b));
        assert_ne!(throttle_key(a), throttle_key(c));
        assert_eq!(throttle_key(parse_address("::ffff:192.0.2.7").unwrap()), "192.0.2.7");
    }
}
