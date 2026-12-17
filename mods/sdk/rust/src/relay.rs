//! Typed relay envelope for plugins that run on both client and server and talk over `0xEC` mod messages.
//!
//! Wire layout (little endian): `[version: u8][kind: u16][payload_len: u16][payload bytes]`. The
//! whole encoded envelope must fit in [`MAX_MOD_MESSAGE_PAYLOAD`], and decoding rejects an unknown
//! version, truncation and trailing bytes.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::abi::{ModNetTarget, host_send_mod_message, MAX_MOD_MESSAGE_PAYLOAD};
use crate::binary::{BinReader, BinWriter};

/// Envelope version written as byte 0.
pub const RELAY_VERSION: u8 = 1;
/// Bytes of framing before the payload.
pub const RELAY_HEADER_LEN: usize = 5;
/// Largest payload that still fits one `0xEC` message.
pub const MAX_RELAY_PAYLOAD: usize = MAX_MOD_MESSAGE_PAYLOAD - RELAY_HEADER_LEN;

type R<T> = Result<T, String>;

/// A versioned, kind-tagged opaque payload exchanged between a mod's client and server halves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayEnvelope {
    pub version: u8,
    pub kind: u16,
    pub payload: Vec<u8>,
}

impl RelayEnvelope {
    /// Builds an envelope at the current [`RELAY_VERSION`].
    pub fn new(kind: u16, payload: Vec<u8>) -> Self {
        Self { version: RELAY_VERSION, kind, payload }
    }

    pub fn encode(&self) -> R<Vec<u8>> {
        if self.version != RELAY_VERSION {
            return Err(format!("unsupported relay version {} (expected {RELAY_VERSION})", self.version));
        }
        if self.payload.len() > MAX_RELAY_PAYLOAD {
            return Err(format!("relay payload is {} bytes (max {MAX_RELAY_PAYLOAD})", self.payload.len()));
        }
        let mut w = BinWriter::with_capacity(RELAY_HEADER_LEN + self.payload.len());
        w.write_u8(self.version);
        w.write_u16(self.kind);
        w.write_bytes(&self.payload)?;
        Ok(w.into_bytes())
    }

    pub fn decode(data: &[u8]) -> R<Self> {
        if data.len() > MAX_MOD_MESSAGE_PAYLOAD {
            return Err(format!("relay message is {} bytes (max {MAX_MOD_MESSAGE_PAYLOAD})", data.len()));
        }
        let mut r = BinReader::new(data);
        let version = r.read_u8()?;
        if version != RELAY_VERSION {
            return Err(format!("unsupported relay version {version} (expected {RELAY_VERSION})"));
        }
        let kind = r.read_u16()?;
        let payload = r.read_bytes()?.to_vec();
        r.finish()?;
        Ok(Self { version, kind, payload })
    }

    /// Encodes and sends on this mod's assigned channel; returns the host's `send_mod_message` code (`0` = sent).
    pub fn send(&self, target: ModNetTarget) -> R<i32> {
        Ok(host_send_mod_message(target, 0, &self.encode()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn golden_bytes_and_round_trip() {
        let env = RelayEnvelope::new(0x0102, vec![0xAA, 0xBB, 0xCC]);
        let bytes = [0x01, 0x02, 0x01, 0x03, 0x00, 0xAA, 0xBB, 0xCC];
        assert_eq!(env.encode().unwrap(), bytes);
        assert_eq!(RelayEnvelope::decode(&bytes).unwrap(), env);
        let empty = RelayEnvelope::new(0, Vec::new());
        assert_eq!(empty.encode().unwrap(), [0x01, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(RelayEnvelope::decode(&[0x01, 0x00, 0x00, 0x00, 0x00]).unwrap(), empty);
    }

    #[test]
    fn rejects_bad_version_truncation_trailing_bytes_and_oversize() {
        assert!(RelayEnvelope::decode(&[0x02, 0x00, 0x00, 0x00, 0x00]).unwrap_err().contains("version"));
        assert!(RelayEnvelope { version: 2, kind: 0, payload: Vec::new() }.encode().is_err());
        let bytes = RelayEnvelope::new(7, vec![1, 2, 3]).encode().unwrap();
        for cut in 0..bytes.len() {
            assert!(RelayEnvelope::decode(&bytes[..cut]).is_err(), "cut at {cut}");
        }
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(RelayEnvelope::decode(&trailing).is_err());
        assert!(RelayEnvelope::new(1, vec![0; MAX_RELAY_PAYLOAD]).encode().is_ok());
        assert!(RelayEnvelope::new(1, vec![0; MAX_RELAY_PAYLOAD + 1]).encode().is_err());
        assert!(RelayEnvelope::decode(&vec![1u8; MAX_MOD_MESSAGE_PAYLOAD + 1]).is_err());
    }

    #[test]
    fn send_validates_before_calling_the_host() {
        let too_big = RelayEnvelope::new(1, vec![0; MAX_RELAY_PAYLOAD + 1]);
        assert!(too_big.send(ModNetTarget::Server).is_err());
        assert_eq!(RelayEnvelope::new(1, vec![1]).send(ModNetTarget::Broadcast).unwrap(), 0);
    }
}
