#![forbid(unsafe_code)]
//! Plugin side of the tracking channel protocol, `docs/tracking-channel.md`:
//! frames, handshake and signatures. No I/O.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use x25519_dalek::{X25519_BASEPOINT_BYTES, x25519};

const MAGIC: &[u8; 8] = b"TRKTRACK";
const VERSION: u16 = 1;
const CLIENT_HELLO: u8 = 1;
const SERVER_HELLO: u8 = 2;
const DATA: u8 = 16;
const TAG: usize = 32;
/// Largest frame body from the daemon.
const MAX_IN: usize = 4_096;
/// Largest frame body to the daemon.
const MAX_OUT: usize = 65_600;
type Key = [u8; 32];

/// Why the connection has to be closed; shown in the game log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    Frame,
    Hello,
    Version,
    Key,
    Signature,
    Sequence,
}

fn mac(key: &[u8], parts: &[&[u8]]) -> Result<Hmac<Sha256>, Bad> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| Bad::Key)?;
    for part in parts {
        mac.update(part);
    }
    Ok(mac)
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> Result<Key, Bad> {
    Ok(mac(key, parts)?.finalize().into_bytes().into())
}

fn frame(kind: u8, body: &[u8]) -> Result<Vec<u8>, Bad> {
    let length = u32::try_from(body.len().saturating_add(1)).map_err(|_| Bad::Frame)?;
    Ok([&length.to_le_bytes(), [kind].as_slice(), body].concat())
}

/// Takes the next complete frame out of `buf`; `None` until it is complete.
pub fn next_frame(buf: &mut Vec<u8>) -> Result<Option<(u8, Vec<u8>)>, Bad> {
    let Some((head, rest)) = buf.split_first_chunk::<4>() else { return Ok(None) };
    let length = usize::try_from(u32::from_le_bytes(*head)).map_err(|_| Bad::Frame)?;
    if length == 0 || length > MAX_IN.saturating_add(1) {
        return Err(Bad::Frame);
    }
    let Some((kind, body)) = rest.get(..length).and_then(<[u8]>::split_first) else { return Ok(None) };
    let found = (*kind, body.to_vec());
    buf.drain(..length.saturating_add(4));
    Ok(Some(found))
}

pub struct Handshake {
    secret: Key,
    hello: Vec<u8>,
}

impl Handshake {
    /// `secret` must be fresh random bytes. Returns the bytes to send too.
    pub fn start(secret: Key) -> Result<(Self, Vec<u8>), Bad> {
        let version = VERSION.to_le_bytes();
        let public = x25519(secret, X25519_BASEPOINT_BYTES);
        let hello = [MAGIC.as_slice(), &version, &version, &public].concat();
        let bytes = frame(CLIENT_HELLO, &hello)?;
        Ok((Self { secret, hello }, bytes))
    }

    pub fn finish(self, kind: u8, body: &[u8]) -> Result<(Receiver, Sender), Bad> {
        if kind != SERVER_HELLO {
            return Err(Bad::Hello);
        }
        let (signed, tag) = body.split_last_chunk::<TAG>().ok_or(Bad::Hello)?;
        let rest = signed.strip_prefix(MAGIC).ok_or(Bad::Hello)?;
        let (version, key) = rest.split_first_chunk::<2>().ok_or(Bad::Hello)?;
        let key = Key::try_from(key).map_err(|_| Bad::Hello)?;
        if u16::from_le_bytes(*version) != VERSION {
            return Err(Bad::Version);
        }
        let shared = x25519(self.secret, key);
        if shared == [0; 32] {
            return Err(Bad::Key);
        }
        let transcript = [&self.hello, signed].concat();
        let master = hmac(b"trukari-tracking/1", &[&shared, &transcript])?;
        mac(&hmac(&master, &[b"server hello"])?, &[&transcript])?.verify_slice(tag).map_err(|_| Bad::Signature)?;
        Ok((
            Receiver { key: hmac(&master, &[b"to plugin"])?, next: 0 },
            Sender { key: hmac(&master, &[b"to daemon"])?, next: 0 },
        ))
    }
}

pub struct Receiver {
    key: Key,
    next: u64,
}

impl Receiver {
    /// The JSON text of a data frame. Close the connection after an error.
    pub fn open<'a>(&mut self, kind: u8, body: &'a [u8]) -> Result<&'a [u8], Bad> {
        if kind != DATA {
            return Err(Bad::Frame);
        }
        let (signed, tag) = body.split_last_chunk::<TAG>().ok_or(Bad::Frame)?;
        mac(&self.key, &[&[DATA], signed])?.verify_slice(tag).map_err(|_| Bad::Signature)?;
        let (seq, payload) = signed.split_first_chunk::<8>().ok_or(Bad::Frame)?;
        if u64::from_le_bytes(*seq) != self.next {
            return Err(Bad::Sequence);
        }
        self.next = self.next.checked_add(1).ok_or(Bad::Sequence)?;
        Ok(payload)
    }
}

pub struct Sender {
    key: Key,
    next: u64,
}

impl Sender {
    /// Complete data frame. A payload that is too large uses no number.
    pub fn seal(&mut self, payload: &[u8]) -> Result<Vec<u8>, Bad> {
        let seq = self.next.to_le_bytes();
        let tag = hmac(&self.key, &[&[DATA], &seq, payload])?;
        let body = [seq.as_slice(), payload, &tag].concat();
        if body.len() > MAX_OUT {
            return Err(Bad::Frame);
        }
        self.next = self.next.checked_add(1).ok_or(Bad::Sequence)?;
        frame(DATA, &body)
    }
}

/// Daemon side for the tests of this crate.
#[cfg(test)]
pub mod test_daemon {
    use super::*;

    pub fn accept(hello: &[u8], secret: Key) -> (Vec<u8>, Receiver, Sender) {
        let mut body = [MAGIC.as_slice(), &VERSION.to_le_bytes(), &x25519(secret, X25519_BASEPOINT_BYTES)].concat();
        let shared = x25519(secret, hello[12..].try_into().unwrap());
        let transcript = [hello, &body].concat();
        let master = hmac(b"trukari-tracking/1", &[&shared, &transcript]).unwrap();
        let confirm = hmac(&master, &[b"server hello"]).unwrap();
        body.extend(hmac(&confirm, &[&transcript]).unwrap());
        (
            frame(SERVER_HELLO, &body).unwrap(),
            Receiver { key: hmac(&master, &[b"to daemon"]).unwrap(), next: 0 },
            Sender { key: hmac(&master, &[b"to plugin"]).unwrap(), next: 0 },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames of the specification's test vector, in its order.
    fn vector() -> Vec<Vec<u8>> {
        let spec = include_str!("../../docs/tracking-channel.md");
        ["client hello  ", "server hello  ", "bye to daemon ", "ack to plugin "]
            .iter()
            .map(|name| {
                let hex = spec.lines().find_map(|l| l.strip_prefix(name)).unwrap();
                (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
            })
            .collect()
    }

    fn cut(bytes: &[u8]) -> (u8, Vec<u8>) {
        let mut buf = bytes.to_vec();
        let f = next_frame(&mut buf).unwrap().unwrap();
        assert!(buf.is_empty());
        f
    }

    fn connected() -> (Receiver, Sender) {
        let (client, _) = Handshake::start([1; 32]).unwrap();
        let (kind, body) = cut(&vector()[1]);
        client.finish(kind, &body).unwrap()
    }

    #[test]
    fn matches_the_test_vector_of_the_specification() {
        let v = vector();
        assert_eq!(Handshake::start([1; 32]).unwrap().1, v[0]);
        let (mut rx, mut tx) = connected();
        assert_eq!(tx.seal(br#"{"type":"bye"}"#).unwrap(), v[2]);
        let (kind, body) = cut(&v[3]);
        assert_eq!(rx.open(kind, &body), Ok(br#"{"type":"ack","rec":5}"#.as_slice()));
        // The same message again.
        assert_eq!(rx.open(kind, &body), Err(Bad::Sequence));
    }

    #[test]
    fn changed_bytes_are_rejected() {
        let v = vector();
        let (kind, hello) = cut(&v[1]);
        for i in 0..hello.len() {
            let mut forged = hello.clone();
            forged[i] ^= 4;
            assert!(Handshake::start([1; 32]).unwrap().0.finish(kind, &forged).is_err(), "hello byte {i}");
        }
        let (kind, ack) = cut(&v[3]);
        for i in 0..ack.len() {
            let mut forged = ack.clone();
            forged[i] ^= 4;
            assert_eq!(connected().0.open(kind, &forged), Err(Bad::Signature), "ack byte {i}");
        }
    }

    #[test]
    fn random_and_oversize_input_never_panics() {
        let mut x = 0x9E37_79B9_7F4A_7C15_u64;
        let mut random = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()
        };
        for round in 0..5_000u32 {
            let [len, kind, ..] = random();
            let mut body: Vec<u8> = (0..usize::from(len) / 8).flat_map(|_| random()).collect();
            if round % 2 == 0 {
                body.splice(0..0, *MAGIC);
            }
            assert!(Handshake::start([1; 32]).unwrap().0.finish(kind % 20, &body).is_err());
            assert!(connected().0.open(kind % 20, &body).is_err());
            while let Ok(Some(_)) = next_frame(&mut body) {}
        }
        assert_eq!(next_frame(&mut u32::MAX.to_le_bytes().to_vec()), Err(Bad::Frame));
        assert_eq!(next_frame(&mut vec![0; 8]), Err(Bad::Frame));
        assert_eq!(connected().1.seal(&vec![b'a'; MAX_OUT]), Err(Bad::Frame));
    }
}
