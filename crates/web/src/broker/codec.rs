//! MQTT 3.1.1 packets, written by hand: the broker's side (and, for its tests, the client's). Strict: a packet that
//! breaks a rule of the standard is an error and the connection is closed, never guessed at.
//!
//! - The remaining length takes at most 4 bytes and at most the limit given to [`take`]: a packet over it is refused
//!   as soon as its fixed header arrives, before its body is buffered.
//! - The fixed header's flags are checked (SUBSCRIBE and UNSUBSCRIBE `0x2`, the others `0`; PUBLISH: QoS 0, 1 or 2,
//!   no DUP at QoS 0).
//! - Strings are UTF-8 without U+0000; a PUBLISH topic is never empty and has no wildcard; SUBSCRIBE and
//!   UNSUBSCRIBE name at least one filter; a packet id is never 0.
//! - A CONNECT of MQTT 3.1 (`MQIsdp`, level 3) is taken as one of 3.1.1 (its packets are the same; Paho clients,
//!   the CAN Bridge's, try it after a 3.1.1 CONNECT was refused, so it must get the same answer: a wrong password is
//!   CONNACK 4 both times). Another protocol or level (MQTT 5) is [`ProtoError::Unacceptable`]: the broker answers
//!   CONNACK 1 to it.
//!
//! QoS 2 packets (PUBREC, PUBREL, PUBCOMP) are not spoken: [`ProtoError::Unsupported`].

use bytes::{Buf, BufMut, Bytes, BytesMut};

/// The protocol level of MQTT 3.1.1.
pub const LEVEL: u8 = 4;
/// The protocol level of MQTT 3.1 (taken as 3.1.1).
pub const LEVEL_31: u8 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Will {
    pub topic: String,
    pub payload: Bytes,
    pub qos: u8,
    pub retain: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connect {
    pub clean: bool,
    pub keepalive: u16,
    pub client_id: String,
    pub will: Option<Will>,
    pub username: Option<String>,
    pub password: Option<Bytes>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publish {
    pub dup: bool,
    pub qos: u8,
    pub retain: bool,
    pub topic: String,
    /// 0 at QoS 0.
    pub pkid: u16,
    pub payload: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    Connect(Connect),
    ConnAck { session_present: bool, code: u8 },
    Publish(Publish),
    PubAck(u16),
    Subscribe { pkid: u16, filters: Vec<(String, u8)> },
    SubAck { pkid: u16, codes: Vec<u8> },
    Unsubscribe { pkid: u16, filters: Vec<String> },
    UnsubAck(u16),
    PingReq,
    PingResp,
    Disconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtoError {
    /// The packet is longer than allowed.
    TooBig,
    /// The remaining length takes more than 4 bytes.
    BadLength,
    /// The fixed header's flags break the standard.
    BadFlags,
    /// A QoS of 3.
    BadQos,
    /// A string that is not UTF-8, or holds U+0000.
    BadUtf8,
    /// A PUBLISH topic that is empty or has a wildcard.
    BadTopic,
    /// Anything else that does not add up (lengths, a packet id of 0, an empty SUBSCRIBE).
    Malformed,
    /// A packet type this broker does not speak (QoS 2's, the reserved ones).
    Unsupported,
    /// A CONNECT of another protocol or level: answered CONNACK 1.
    Unacceptable,
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ProtoError::TooBig => "packet too big",
            ProtoError::BadLength => "bad remaining length",
            ProtoError::BadFlags => "bad header flags",
            ProtoError::BadQos => "QoS 3",
            ProtoError::BadUtf8 => "a string is not UTF-8",
            ProtoError::BadTopic => "bad topic",
            ProtoError::Malformed => "malformed packet",
            ProtoError::Unsupported => "packet type not supported",
            ProtoError::Unacceptable => "protocol not supported",
        })
    }
}

/// The fixed header at the start of `buf`: (first byte, remaining length, header length), `None` while incomplete.
fn header(buf: &[u8], max: usize) -> Result<Option<(u8, usize, usize)>, ProtoError> {
    let Some(&first) = buf.first() else { return Ok(None) };
    let mut len: usize = 0;
    let mut shift = 0;
    for i in 1..=4 {
        let Some(&b) = buf.get(i) else { return Ok(None) };
        len |= usize::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            if len > max {
                return Err(ProtoError::TooBig);
            }
            return Ok(Some((first, len, i + 1)));
        }
        shift += 7;
    }
    Err(ProtoError::BadLength)
}

/// One whole packet off the front of `buf`, `None` while it has not all arrived (nothing taken then: call again with
/// more bytes). `max` is the longest remaining length allowed.
pub fn take(buf: &mut BytesMut, max: usize) -> Result<Option<Packet>, ProtoError> {
    let Some((first, len, hlen)) = header(buf, max)? else { return Ok(None) };
    if buf.len() < hlen + len {
        return Ok(None);
    }
    buf.advance(hlen);
    let body = buf.split_to(len).freeze();
    decode(first, body).map(Some)
}

struct Reader {
    b: Bytes,
}

impl Reader {
    fn u8(&mut self) -> Result<u8, ProtoError> {
        if self.b.is_empty() {
            return Err(ProtoError::Malformed);
        }
        Ok(self.b.get_u8())
    }

    fn u16(&mut self) -> Result<u16, ProtoError> {
        if self.b.len() < 2 {
            return Err(ProtoError::Malformed);
        }
        Ok(self.b.get_u16())
    }

    fn bytes(&mut self) -> Result<Bytes, ProtoError> {
        let n = usize::from(self.u16()?);
        if self.b.len() < n {
            return Err(ProtoError::Malformed);
        }
        Ok(self.b.split_to(n))
    }

    fn string(&mut self) -> Result<String, ProtoError> {
        let b = self.bytes()?;
        let s = std::str::from_utf8(&b).map_err(|_| ProtoError::BadUtf8)?;
        if s.contains('\0') {
            return Err(ProtoError::BadUtf8);
        }
        Ok(s.to_string())
    }

    fn pkid(&mut self) -> Result<u16, ProtoError> {
        match self.u16()? {
            0 => Err(ProtoError::Malformed),
            n => Ok(n),
        }
    }

    fn done(&self) -> Result<(), ProtoError> {
        if self.b.is_empty() { Ok(()) } else { Err(ProtoError::Malformed) }
    }
}

fn decode(first: u8, body: Bytes) -> Result<Packet, ProtoError> {
    let kind = first >> 4;
    let flags = first & 0x0F;
    let mut r = Reader { b: body };
    let plain = |p: Packet, r: &Reader| -> Result<Packet, ProtoError> {
        if flags != 0 {
            return Err(ProtoError::BadFlags);
        }
        r.done()?;
        Ok(p)
    };
    match kind {
        1 => {
            if flags != 0 {
                return Err(ProtoError::BadFlags);
            }
            connect(&mut r)
        }
        2 => {
            if flags != 0 {
                return Err(ProtoError::BadFlags);
            }
            let ack = r.u8()?;
            let code = r.u8()?;
            r.done()?;
            if ack & 0xFE != 0 {
                return Err(ProtoError::Malformed);
            }
            Ok(Packet::ConnAck { session_present: ack & 1 == 1, code })
        }
        3 => {
            let qos = (flags >> 1) & 0x03;
            if qos == 3 {
                return Err(ProtoError::BadQos);
            }
            let dup = flags & 0x08 != 0;
            if dup && qos == 0 {
                return Err(ProtoError::BadFlags);
            }
            let topic = r.string()?;
            if topic.is_empty() || topic.contains(['+', '#']) {
                return Err(ProtoError::BadTopic);
            }
            let pkid = if qos > 0 { r.pkid()? } else { 0 };
            let payload = std::mem::take(&mut r.b);
            Ok(Packet::Publish(Publish { dup, qos, retain: flags & 1 == 1, topic, pkid, payload }))
        }
        4 => {
            let id = r.pkid()?;
            plain(Packet::PubAck(id), &r)
        }
        5..=7 => Err(ProtoError::Unsupported),
        8 => {
            if flags != 0x02 {
                return Err(ProtoError::BadFlags);
            }
            let pkid = r.pkid()?;
            let mut filters = Vec::new();
            while !r.b.is_empty() {
                let f = r.string()?;
                let q = r.u8()?;
                if q & 0xFC != 0 {
                    return Err(ProtoError::Malformed);
                }
                if q == 3 {
                    return Err(ProtoError::BadQos);
                }
                filters.push((f, q));
            }
            if filters.is_empty() {
                return Err(ProtoError::Malformed);
            }
            Ok(Packet::Subscribe { pkid, filters })
        }
        9 => {
            if flags != 0 {
                return Err(ProtoError::BadFlags);
            }
            let pkid = r.pkid()?;
            let codes = r.b.to_vec();
            if codes.is_empty() || codes.iter().any(|c| !matches!(c, 0 | 1 | 2 | 0x80)) {
                return Err(ProtoError::Malformed);
            }
            Ok(Packet::SubAck { pkid, codes })
        }
        10 => {
            if flags != 0x02 {
                return Err(ProtoError::BadFlags);
            }
            let pkid = r.pkid()?;
            let mut filters = Vec::new();
            while !r.b.is_empty() {
                filters.push(r.string()?);
            }
            if filters.is_empty() {
                return Err(ProtoError::Malformed);
            }
            Ok(Packet::Unsubscribe { pkid, filters })
        }
        11 => {
            let id = r.pkid()?;
            plain(Packet::UnsubAck(id), &r)
        }
        12 => plain(Packet::PingReq, &r),
        13 => plain(Packet::PingResp, &r),
        14 => plain(Packet::Disconnect, &r),
        _ => Err(ProtoError::Unsupported),
    }
}

fn connect(r: &mut Reader) -> Result<Packet, ProtoError> {
    let name = r.bytes()?;
    let level = r.u8()?;
    match (name.as_ref(), level) {
        (b"MQTT", LEVEL) | (b"MQIsdp", LEVEL_31) => {}
        (b"MQTT" | b"MQIsdp", _) => return Err(ProtoError::Unacceptable),
        _ => return Err(ProtoError::Malformed),
    }
    let flags = r.u8()?;
    if flags & 0x01 != 0 {
        return Err(ProtoError::Malformed);
    }
    let clean = flags & 0x02 != 0;
    let has_will = flags & 0x04 != 0;
    let will_qos = (flags >> 3) & 0x03;
    let will_retain = flags & 0x20 != 0;
    let has_pass = flags & 0x40 != 0;
    let has_user = flags & 0x80 != 0;
    if will_qos == 3 {
        return Err(ProtoError::BadQos);
    }
    if !has_will && (will_qos != 0 || will_retain) {
        return Err(ProtoError::Malformed);
    }
    if has_pass && !has_user {
        return Err(ProtoError::Malformed);
    }
    let keepalive = r.u16()?;
    let client_id = r.string()?;
    let will = if has_will {
        let topic = r.string()?;
        if topic.is_empty() || topic.contains(['+', '#']) {
            return Err(ProtoError::BadTopic);
        }
        let payload = r.bytes()?;
        Some(Will { topic, payload, qos: will_qos, retain: will_retain })
    } else {
        None
    };
    let username = if has_user { Some(r.string()?) } else { None };
    let password = if has_pass { Some(r.bytes()?) } else { None };
    r.done()?;
    Ok(Packet::Connect(Connect { clean, keepalive, client_id, will, username, password }))
}

fn put_len(out: &mut BytesMut, mut n: usize) {
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.put_u8(b);
        if n == 0 {
            break;
        }
    }
}

fn put_bytes(out: &mut BytesMut, b: &[u8]) {
    out.put_u16(b.len() as u16);
    out.put_slice(b);
}

/// The bytes of `p`, added to `out`. Strings longer than 65,535 bytes are cut (the broker never makes one: its topics
/// are at most [`super::topic::MAX_TOPIC`]).
pub fn encode(p: &Packet, out: &mut BytesMut) {
    let mut body = BytesMut::new();
    let first: u8 = match p {
        Packet::Connect(c) => {
            put_bytes(&mut body, b"MQTT");
            body.put_u8(LEVEL);
            let mut flags = 0u8;
            if c.clean {
                flags |= 0x02;
            }
            if let Some(w) = &c.will {
                flags |= 0x04 | (w.qos << 3);
                if w.retain {
                    flags |= 0x20;
                }
            }
            if c.password.is_some() {
                flags |= 0x40;
            }
            if c.username.is_some() {
                flags |= 0x80;
            }
            body.put_u8(flags);
            body.put_u16(c.keepalive);
            put_bytes(&mut body, c.client_id.as_bytes());
            if let Some(w) = &c.will {
                put_bytes(&mut body, w.topic.as_bytes());
                put_bytes(&mut body, &w.payload);
            }
            if let Some(u) = &c.username {
                put_bytes(&mut body, u.as_bytes());
            }
            if let Some(pw) = &c.password {
                put_bytes(&mut body, pw);
            }
            0x10
        }
        Packet::ConnAck { session_present, code } => {
            body.put_u8(u8::from(*session_present));
            body.put_u8(*code);
            0x20
        }
        Packet::Publish(x) => {
            put_bytes(&mut body, x.topic.as_bytes());
            if x.qos > 0 {
                body.put_u16(x.pkid);
            }
            body.put_slice(&x.payload);
            0x30 | (u8::from(x.dup) << 3) | (x.qos << 1) | u8::from(x.retain)
        }
        Packet::PubAck(id) => {
            body.put_u16(*id);
            0x40
        }
        Packet::Subscribe { pkid, filters } => {
            body.put_u16(*pkid);
            for (f, q) in filters {
                put_bytes(&mut body, f.as_bytes());
                body.put_u8(*q);
            }
            0x82
        }
        Packet::SubAck { pkid, codes } => {
            body.put_u16(*pkid);
            body.put_slice(codes);
            0x90
        }
        Packet::Unsubscribe { pkid, filters } => {
            body.put_u16(*pkid);
            for f in filters {
                put_bytes(&mut body, f.as_bytes());
            }
            0xA2
        }
        Packet::UnsubAck(id) => {
            body.put_u16(*id);
            0xB0
        }
        Packet::PingReq => 0xC0,
        Packet::PingResp => 0xD0,
        Packet::Disconnect => 0xE0,
    };
    out.put_u8(first);
    put_len(out, body.len());
    out.put_slice(&body);
}

/// [`encode`] into a buffer of its own.
pub fn to_bytes(p: &Packet) -> Bytes {
    let mut out = BytesMut::new();
    encode(p, &mut out);
    out.freeze()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;

    const MAX: usize = 64 * 1024;

    fn round(p: Packet) {
        let mut b = BytesMut::from(&to_bytes(&p)[..]);
        assert_eq!(take(&mut b, MAX).unwrap(), Some(p));
        assert!(b.is_empty());
    }

    pub(crate) fn samples() -> Vec<Packet> {
        vec![
            Packet::Connect(Connect {
                clean: true,
                keepalive: 30,
                client_id: "canbridge-x".into(),
                will: Some(Will {
                    topic: "screenmate/status".into(),
                    payload: Bytes::from_static(b"offline"),
                    qos: 1,
                    retain: true,
                }),
                username: Some("bridge".into()),
                password: Some(Bytes::from_static(b"secret")),
            }),
            Packet::Connect(Connect {
                clean: true,
                keepalive: 0,
                client_id: String::new(),
                will: None,
                username: None,
                password: None,
            }),
            Packet::ConnAck { session_present: false, code: 4 },
            Packet::Publish(Publish {
                dup: false,
                qos: 0,
                retain: true,
                topic: "a/b".into(),
                pkid: 0,
                payload: Bytes::from_static(b"{}"),
            }),
            Packet::Publish(Publish {
                dup: true,
                qos: 1,
                retain: false,
                topic: "a/b".into(),
                pkid: 7,
                payload: Bytes::new(),
            }),
            Packet::PubAck(9),
            Packet::Subscribe { pkid: 1, filters: vec![("a/+/c".into(), 1), ("x/#".into(), 0)] },
            Packet::SubAck { pkid: 1, codes: vec![1, 0x80] },
            Packet::Unsubscribe { pkid: 2, filters: vec!["a/+/c".into()] },
            Packet::UnsubAck(2),
            Packet::PingReq,
            Packet::PingResp,
            Packet::Disconnect,
        ]
    }

    #[test]
    fn every_packet_round_trips() {
        for p in samples() {
            round(p);
        }
    }

    #[test]
    fn a_packet_waits_for_its_bytes_and_takes_only_its_own() {
        let whole = to_bytes(&Packet::Subscribe { pkid: 3, filters: vec![("s/json/x".into(), 0)] });
        for cut in 0..whole.len() {
            let mut b = BytesMut::from(&whole[..cut]);
            assert_eq!(take(&mut b, MAX).unwrap(), None, "cut at {cut}");
            assert_eq!(b.len(), cut, "nothing taken");
        }
        let mut b = BytesMut::from(&whole[..]);
        b.extend_from_slice(&to_bytes(&Packet::PingReq));
        assert!(matches!(take(&mut b, MAX).unwrap(), Some(Packet::Subscribe { .. })));
        assert_eq!(take(&mut b, MAX).unwrap(), Some(Packet::PingReq));
    }

    #[test]
    fn a_long_packet_is_refused_at_its_header() {
        // 0x30, remaining length 100,000 (3 bytes): refused before any of its body came
        let mut b = BytesMut::from(&[0x30u8, 0xA0, 0x8D, 0x06][..]);
        assert_eq!(take(&mut b, MAX), Err(ProtoError::TooBig));
        let mut b = BytesMut::from(&[0x30u8, 0xFF, 0xFF, 0xFF, 0xFF, 0x01][..]);
        assert_eq!(take(&mut b, usize::MAX), Err(ProtoError::BadLength), "a fifth length byte");
    }

    #[test]
    fn broken_rules_are_errors() {
        let bad = |bytes: &[u8]| take(&mut BytesMut::from(bytes), MAX);
        // SUBSCRIBE with flags 0
        assert_eq!(bad(&[0x80, 6, 0, 1, 0, 1, b'a', 0]), Err(ProtoError::BadFlags));
        // an empty SUBSCRIBE
        assert_eq!(bad(&[0x82, 2, 0, 1]), Err(ProtoError::Malformed));
        // QoS 3 PUBLISH
        assert_eq!(bad(&[0x36, 3, 0, 1, b'a']), Err(ProtoError::BadQos));
        // DUP at QoS 0
        assert_eq!(bad(&[0x38, 3, 0, 1, b'a']), Err(ProtoError::BadFlags));
        // a wildcard in a PUBLISH topic, an empty one
        assert_eq!(bad(&[0x30, 3, 0, 1, b'#']), Err(ProtoError::BadTopic));
        assert_eq!(bad(&[0x30, 2, 0, 0]), Err(ProtoError::BadTopic));
        // packet id 0 at QoS 1
        assert_eq!(bad(&[0x32, 5, 0, 1, b'a', 0, 0]), Err(ProtoError::Malformed));
        // not UTF-8, U+0000
        assert_eq!(bad(&[0x30, 3, 0, 1, 0xFF]), Err(ProtoError::BadUtf8));
        assert_eq!(bad(&[0x30, 3, 0, 1, 0]), Err(ProtoError::BadUtf8));
        // QoS 2's packets and the reserved types
        assert_eq!(bad(&[0x50, 2, 0, 1]), Err(ProtoError::Unsupported));
        assert_eq!(bad(&[0xF0, 0]), Err(ProtoError::Unsupported));
        assert_eq!(bad(&[0x00, 0]), Err(ProtoError::Unsupported));
        // PINGREQ with a body
        assert_eq!(bad(&[0xC0, 1, 0]), Err(ProtoError::Malformed));
    }

    #[test]
    fn mqtt_3_1_is_taken_and_other_protocols_and_levels_are_unacceptable() {
        let connect = |name: &[u8], level: u8| {
            let mut body = vec![0, name.len() as u8];
            body.extend_from_slice(name);
            body.extend_from_slice(&[level, 0x02, 0, 30, 0, 1, b'x']);
            let mut b = vec![0x10, body.len() as u8];
            b.extend_from_slice(&body);
            take(&mut BytesMut::from(&b[..]), MAX)
        };
        assert!(matches!(connect(b"MQIsdp", 3), Ok(Some(Packet::Connect(_)))), "MQTT 3.1: taken as 3.1.1");
        assert_eq!(connect(b"MQIsdp", 4), Err(ProtoError::Unacceptable));
        assert_eq!(connect(b"MQTT", 5), Err(ProtoError::Unacceptable));
        assert_eq!(connect(b"MQTT", 3), Err(ProtoError::Unacceptable));
        assert_eq!(connect(b"HTTP", 4), Err(ProtoError::Malformed));
        assert!(matches!(connect(b"MQTT", 4), Ok(Some(Packet::Connect(_)))));
    }

    #[test]
    fn connect_flags_that_do_not_add_up_are_malformed() {
        let with_flags = |flags: u8| {
            let mut b = vec![0x10, 12, 0, 4, b'M', b'Q', b'T', b'T', 4, flags, 0, 30, 0, 0];
            b[1] = (b.len() - 2) as u8;
            take(&mut BytesMut::from(&b[..]), MAX)
        };
        assert_eq!(with_flags(0x03), Err(ProtoError::Malformed), "the reserved bit");
        assert_eq!(with_flags(0x42), Err(ProtoError::Malformed), "a password without a user name");
        assert_eq!(with_flags(0x0A), Err(ProtoError::Malformed), "a will QoS without a will");
        assert_eq!(with_flags(0x1E), Err(ProtoError::BadQos), "will QoS 3");
        assert!(matches!(with_flags(0x02), Ok(Some(Packet::Connect(_)))));
    }
}
