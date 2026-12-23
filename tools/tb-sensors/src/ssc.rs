// SPDX-License-Identifier: AGPL-3.0-only
//! Wire format of the Qualcomm sensor core (SSC): protobuf inside QMI messages.
//! Pure code without I/O. The QMI layout is from libqmi's qmi-service-ssc.json, the
//! messages from libssc's .proto files, the hall event from the tablet's sns_hall.proto.

/// QMI service number of the sensor core.
pub const SERVICE: u32 = 400;

const QMI_REQUEST: u8 = 0;
const QMI_RESPONSE: u8 = 2;
const QMI_INDICATION: u8 = 4;
const QMI_CONTROL: u16 = 0x20;
const QMI_REPORT_SMALL: u16 = 0x21;
const QMI_REPORT_LARGE: u16 = 0x22;

const MSG_SUID_REQUEST: u32 = 512;
const MSG_ON_CHANGE: u32 = 514;
const MSG_SUID_EVENT: u32 = 768;
const MSG_HALL_EVENT: u32 = 770;

/// Sensor id. The lookup sensor, which finds the others by data type, has a fixed one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Suid {
    pub low: u64,
    pub high: u64,
}
const LOOKUP: Suid = Suid { low: 0xabab_abab_abab_abab, high: 0xabab_abab_abab_abab };

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Sensors of a data type. Empty: the hub does not have one (yet).
    Sensors { data_type: String, ids: Vec<Suid> },
    /// A magnet is near the hall sensor. `status` 0 marks a sample from before the part settled.
    Hall { id: Suid, near: bool, status: u64 },
}

#[derive(Debug, PartialEq)]
pub enum Message {
    /// Answer to a request: QMI result and error code.
    Result { txn: u16, result: u16, error: u16 },
    Events(Vec<Event>),
    Other,
}

// Protobuf, only the parts these messages use.

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}
fn put_int(out: &mut Vec<u8>, field: u8, v: u64) {
    out.push(field << 3);
    varint(out, v);
}
fn put_f32bits(out: &mut Vec<u8>, field: u8, v: u32) {
    out.push(field << 3 | 5);
    out.extend(v.to_le_bytes());
}
fn put_f64bits(out: &mut Vec<u8>, field: u8, v: u64) {
    out.push(field << 3 | 1);
    out.extend(v.to_le_bytes());
}
fn put_bytes(out: &mut Vec<u8>, field: u8, v: &[u8]) {
    out.push(field << 3 | 2);
    varint(out, v.len() as u64);
    out.extend(v);
}

enum Value<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

/// Walks the fields of a protobuf message; ends at the first malformed one.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }
    fn varint(&mut self) -> Option<u64> {
        let mut v = 0;
        for shift in (0..64).step_by(7) {
            let b = self.take(1)?[0];
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = (u64, Value<'a>);
    fn next(&mut self) -> Option<Self::Item> {
        let key = self.varint()?;
        let value = match key & 7 {
            0 => Value::Int(self.varint()?),
            1 => Value::Int(u64::from_le_bytes(self.take(8)?.try_into().ok()?)),
            2 => {
                let n = usize::try_from(self.varint()?).ok()?;
                Value::Bytes(self.take(n)?)
            }
            5 => Value::Int(u32::from_le_bytes(self.take(4)?.try_into().ok()?).into()),
            _ => return None,
        };
        Some((key >> 3, value))
    }
}

fn suid(bytes: &[u8]) -> Suid {
    let mut id = Suid { low: 0, high: 0 };
    for (field, value) in Fields(bytes) {
        match (field, value) {
            (1, Value::Int(v)) => id.low = v,
            (2, Value::Int(v)) => id.high = v,
            _ => {}
        }
    }
    id
}

fn request(txn: u16, id: Suid, msg_id: u32, payload: &[u8]) -> Vec<u8> {
    let mut uid = Vec::new();
    put_f64bits(&mut uid, 1, id.low);
    put_f64bits(&mut uid, 2, id.high);
    let mut config = Vec::new();
    put_int(&mut config, 1, 1); // client processor: the application CPUs
    put_int(&mut config, 2, 0); // delivery: wake the CPUs, as the stock wake-up sensor does
    let mut body = Vec::new();
    put_bytes(&mut body, 2, payload);
    let mut pb = Vec::new();
    put_bytes(&mut pb, 1, &uid);
    put_f32bits(&mut pb, 2, msg_id);
    put_bytes(&mut pb, 3, &config);
    put_bytes(&mut pb, 4, &body);

    let mut tlvs = vec![0x01];
    tlvs.extend((pb.len() as u16 + 2).to_le_bytes());
    tlvs.extend((pb.len() as u16).to_le_bytes());
    tlvs.extend(pb);
    tlvs.extend([0x10, 1, 0, 1]); // reports as "large" indications

    let mut msg = vec![QMI_REQUEST];
    msg.extend(txn.to_le_bytes());
    msg.extend(QMI_CONTROL.to_le_bytes());
    msg.extend((tlvs.len() as u16).to_le_bytes());
    msg.extend(tlvs);
    msg
}

/// Asks for the sensors of a data type, and to be told when that list changes.
pub fn find(txn: u16, data_type: &str) -> Vec<u8> {
    let mut pb = Vec::new();
    put_bytes(&mut pb, 1, data_type.as_bytes());
    put_int(&mut pb, 2, 1); // report later changes
    put_int(&mut pb, 3, 1); // only the default sensor of the type
    request(txn, LOOKUP, MSG_SUID_REQUEST, &pb)
}

/// Starts an on-change sensor. It sends its current state, then every change.
pub fn enable_on_change(txn: u16, id: Suid) -> Vec<u8> {
    request(txn, id, MSG_ON_CHANGE, &[])
}

fn events(report: &[u8]) -> Vec<Event> {
    let mut id = Suid { low: 0, high: 0 };
    let mut out = Vec::new();
    for (field, value) in Fields(report) {
        match (field, value) {
            (1, Value::Bytes(b)) => id = suid(b),
            (2, Value::Bytes(b)) => {
                let (mut msg_id, mut payload) = (0, &[][..]);
                for (field, value) in Fields(b) {
                    match (field, value) {
                        (1, Value::Int(v)) => msg_id = v as u32,
                        (3, Value::Bytes(v)) => payload = v,
                        _ => {}
                    }
                }
                out.extend(event(id, msg_id, payload));
            }
            _ => {}
        }
    }
    out
}

fn event(id: Suid, msg_id: u32, payload: &[u8]) -> Option<Event> {
    if id == LOOKUP && msg_id == MSG_SUID_EVENT {
        let (mut data_type, mut ids) = (String::new(), Vec::new());
        for (field, value) in Fields(payload) {
            match (field, value) {
                (1, Value::Bytes(b)) => data_type = String::from_utf8_lossy(b).into_owned(),
                (2, Value::Bytes(b)) => ids.push(suid(b)),
                _ => {}
            }
        }
        return Some(Event::Sensors { data_type, ids });
    }
    if id != LOOKUP && msg_id == MSG_HALL_EVENT {
        let (mut near, mut status) = (None, 0);
        for (field, value) in Fields(payload) {
            match (field, value) {
                (1, Value::Int(v)) => near = Some(v == 1),
                (2, Value::Int(v)) => status = v,
                _ => {}
            }
        }
        return Some(Event::Hall { id, near: near?, status });
    }
    None
}

/// Decodes one QMI message from the sensor core.
pub fn parse(msg: &[u8]) -> Message {
    parse_checked(msg).unwrap_or(Message::Other)
}

fn parse_checked(msg: &[u8]) -> Option<Message> {
    let u16_at = |b: &[u8], i: usize| Some(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?]));
    let (txn, id) = (u16_at(msg, 1)?, u16_at(msg, 3)?);
    let mut rest = msg.get(7..7 + usize::from(u16_at(msg, 5)?))?;
    let tlv = |want: u8| {
        while let Some((&tag, _)) = rest.split_first() {
            let len = usize::from(u16_at(rest, 1)?);
            let value = rest.get(3..3 + len)?;
            rest = &rest[3 + len..];
            if tag == want {
                return Some(value);
            }
        }
        None
    };
    let mut tlv = tlv;
    match (msg[0], id) {
        (QMI_RESPONSE, QMI_CONTROL) => {
            let v = tlv(2)?;
            Some(Message::Result { txn, result: u16_at(v, 0)?, error: u16_at(v, 2)? })
        }
        (QMI_INDICATION, QMI_REPORT_SMALL | QMI_REPORT_LARGE) => {
            let v = tlv(2)?;
            let report = v.get(2..2 + usize::from(u16_at(v, 0)?))?;
            Some(Message::Events(events(report)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indication(id: Suid, msg_id: u32, payload: &[u8]) -> Vec<u8> {
        let mut uid = Vec::new();
        put_f64bits(&mut uid, 1, id.low);
        put_f64bits(&mut uid, 2, id.high);
        let mut ev = Vec::new();
        put_f32bits(&mut ev, 1, msg_id);
        put_f64bits(&mut ev, 2, 12345);
        put_bytes(&mut ev, 3, payload);
        let mut pb = Vec::new();
        put_bytes(&mut pb, 1, &uid);
        put_bytes(&mut pb, 2, &ev);
        let mut tlvs = vec![1, 8, 0, 9, 0, 0, 0, 0, 0, 0, 0, 2];
        tlvs.extend((pb.len() as u16 + 2).to_le_bytes());
        tlvs.extend((pb.len() as u16).to_le_bytes());
        tlvs.extend(pb);
        let mut m = vec![QMI_INDICATION, 0, 0, 0x22, 0];
        m.extend((tlvs.len() as u16).to_le_bytes());
        m.extend(tlvs);
        m
    }

    #[test]
    fn find_request_bytes() {
        let mut want = vec![0, 1, 0, 0x20, 0, 54, 0, 1, 47, 0, 45, 0, 0x0a, 18, 0x09];
        want.extend([0xab; 8]);
        want.push(0x11);
        want.extend([0xab; 8]);
        want.extend([0x15, 0, 2, 0, 0, 0x1a, 4, 0x08, 1, 0x10, 0]);
        want.extend([0x22, 12, 0x12, 10, 0x0a, 4]);
        want.extend(b"hall");
        want.extend([0x10, 1, 0x18, 1, 0x10, 1, 0, 1]);
        assert_eq!(find(1, "hall"), want);
    }

    #[test]
    fn events_from_the_hub() {
        let id = Suid { low: 0x1122, high: 0x3344 };
        let mut uid = Vec::new();
        put_f64bits(&mut uid, 1, id.low);
        put_f64bits(&mut uid, 2, id.high);
        let mut found = Vec::new();
        put_bytes(&mut found, 1, b"hall");
        put_bytes(&mut found, 2, &uid);
        assert_eq!(
            parse(&indication(LOOKUP, 768, &found)),
            Message::Events(vec![Event::Sensors { data_type: "hall".into(), ids: vec![id] }])
        );
        assert_eq!(
            parse(&indication(id, 770, &[0x08, 1, 0x10, 3])),
            Message::Events(vec![Event::Hall { id, near: true, status: 3 }])
        );
        // Configuration events of the same sensor are not state.
        assert_eq!(parse(&indication(id, 768, &[0x08, 1])), Message::Events(vec![]));
        assert_eq!(
            parse(&[2, 7, 0, 0x20, 0, 7, 0, 2, 4, 0, 1, 0, 3, 0]),
            Message::Result { txn: 7, result: 1, error: 3 }
        );
    }

    #[test]
    fn truncated_messages_do_not_panic() {
        let m = indication(LOOKUP, 768, &[0x0a, 4, b'h', b'a', b'l', b'l', 0x12, 200]);
        for n in 0..m.len() {
            parse(&m[..n]);
        }
        for i in 0..m.len() {
            let mut bad = m.clone();
            bad[i] = 0xff;
            parse(&bad);
        }
    }
}
