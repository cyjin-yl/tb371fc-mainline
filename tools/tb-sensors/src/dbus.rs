// SPDX-License-Identifier: AGPL-3.0-only
//! A D-Bus client for the four calls the screen helper needs. Little-endian, no fds.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const CALL: u8 = 1;
const RETURN: u8 = 2;
const ERROR: u8 = 3;
const SIGNAL: u8 = 4;
const CALL_LIMIT: Duration = Duration::from_secs(2);

pub struct Bus {
    stream: BufReader<UnixStream>,
    serial: u32,
    signal: bool,
}

pub struct Target {
    pub name: &'static str,
    pub path: &'static str,
}

fn align(b: &mut Vec<u8>, n: usize) {
    b.resize(b.len().next_multiple_of(n), 0);
}
fn string(b: &mut Vec<u8>, s: &str) {
    align(b, 4);
    b.extend((s.len() as u32).to_le_bytes());
    b.extend(s.as_bytes());
    b.push(0);
}
fn signature(b: &mut Vec<u8>, s: &str) {
    b.push(s.len() as u8);
    b.extend(s.as_bytes());
    b.push(0);
}
fn bad(what: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

fn encode(serial: u32, to: &Target, iface: &str, member: &str, sig: &str, body: &[u8]) -> Vec<u8> {
    let mut fields = Vec::new();
    for (code, kind, value) in
        [(1, "o", to.path), (6, "s", to.name), (2, "s", iface), (3, "s", member), (8, "g", sig)]
    {
        if value.is_empty() {
            continue;
        }
        align(&mut fields, 8);
        fields.push(code);
        signature(&mut fields, kind);
        if kind == "g" { signature(&mut fields, value) } else { string(&mut fields, value) }
    }
    let mut m = vec![b'l', CALL, 0, 1];
    m.extend((body.len() as u32).to_le_bytes());
    m.extend(serial.to_le_bytes());
    // The fields start at offset 16, so their own alignment holds in the message.
    m.extend((fields.len() as u32).to_le_bytes());
    m.extend(fields);
    align(&mut m, 8);
    m.extend(body);
    m
}

struct Received {
    kind: u8,
    reply_to: u32,
    body: Vec<u8>,
}

fn decode(r: &mut impl Read) -> io::Result<Received> {
    let mut head = [0; 16];
    r.read_exact(&mut head)?;
    if head[0] != b'l' {
        return Err(bad("big-endian message"));
    }
    let word = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let (body_len, fields_len) = (word(&head, 4) as usize, word(&head, 12) as usize);
    if body_len > 1 << 27 || fields_len > 1 << 26 {
        return Err(bad("message too long"));
    }
    let mut rest = vec![0; fields_len.next_multiple_of(8) + body_len];
    r.read_exact(&mut rest)?;
    let body = rest.split_off(fields_len.next_multiple_of(8));
    // Only REPLY_SERIAL (code 5, "u") is needed. It is fixed size; the others are skipped by type.
    let (mut i, mut reply_to) = (0, 0);
    while i + 8 <= fields_len {
        let (code, kind) = (rest[i], rest[i + 2]);
        i += 4;
        let len = word(&rest, i) as usize;
        match kind {
            b'u' => {
                if code == 5 {
                    reply_to = word(&rest, i);
                }
                i += 4;
            }
            b'g' => i += usize::from(rest[i]) + 2,
            _ => i += 4 + len + 1,
        }
        i = i.next_multiple_of(8);
    }
    Ok(Received { kind: head[1], reply_to, body })
}

impl Bus {
    pub fn connect(path: &str, uid: u32) -> io::Result<Bus> {
        let mut stream = BufReader::new(UnixStream::connect(path)?);
        let hex: String = uid.to_string().bytes().map(|b| format!("{b:02x}")).collect();
        stream.get_mut().write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())?;
        let mut line = String::new();
        stream.read_line(&mut line)?;
        if !line.starts_with("OK") {
            return Err(bad("the bus refused the login"));
        }
        stream.get_mut().write_all(b"BEGIN\r\n")?;
        let mut bus = Bus { stream, serial: 0, signal: false };
        bus.call(&DBUS, DBUS.name, "Hello", "", &[])?;
        Ok(bus)
    }

    pub fn call(&mut self, to: &Target, iface: &str, member: &str, sig: &str, body: &[u8]) -> io::Result<Vec<u8>> {
        self.serial += 1;
        self.stream.get_mut().write_all(&encode(self.serial, to, iface, member, sig, body))?;
        // Only while an answer is due: wait_signal() sleeps as long as it takes.
        self.stream.get_ref().set_read_timeout(Some(CALL_LIMIT))?;
        let reply = self.reply(member);
        self.stream.get_ref().set_read_timeout(None)?;
        reply
    }

    fn reply(&mut self, member: &str) -> io::Result<Vec<u8>> {
        loop {
            let m = decode(&mut self.stream)?;
            match m.kind {
                RETURN if m.reply_to == self.serial => return Ok(m.body),
                ERROR if m.reply_to == self.serial => {
                    let text = m.body.get(4..).unwrap_or_default();
                    return Err(bad(format!("{member}: {}", String::from_utf8_lossy(text).trim_end_matches('\0'))));
                }
                SIGNAL => self.signal = true,
                _ => {}
            }
        }
    }

    pub fn subscribe(&mut self, rule: &str) -> io::Result<()> {
        let mut body = Vec::new();
        string(&mut body, rule);
        self.call(&DBUS, DBUS.name, "AddMatch", "s", &body).map(drop)
    }

    /// Sleeps until a subscribed signal arrives, or returns at once if one came during a call.
    pub fn wait_signal(&mut self) -> io::Result<()> {
        while !self.signal {
            self.signal = decode(&mut self.stream)?.kind == SIGNAL;
        }
        self.signal = false;
        Ok(())
    }

    pub fn get_bool(&mut self, to: &Target, iface: &str, property: &str) -> io::Result<bool> {
        let mut body = Vec::new();
        string(&mut body, iface);
        string(&mut body, property);
        let r = self.call(to, PROPERTIES, "Get", "ss", &body)?;
        // Variant: signature "b" (3 bytes), padding, u32.
        match r.get(..8) {
            Some([1, b'b', 0, _, v, _, _, _]) => Ok(*v != 0),
            _ => Err(bad("not a boolean")),
        }
    }

    pub fn set_int(&mut self, to: &Target, iface: &str, property: &str, value: i32) -> io::Result<()> {
        let mut body = Vec::new();
        string(&mut body, iface);
        string(&mut body, property);
        signature(&mut body, "i");
        align(&mut body, 4);
        body.extend(value.to_le_bytes());
        self.call(to, PROPERTIES, "Set", "ssv", &body).map(drop)
    }
}

const DBUS: Target = Target { name: "org.freedesktop.DBus", path: "/org/freedesktop/DBus" };
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
