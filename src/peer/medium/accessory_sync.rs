//! The start of a USB accessory session.
//!
//! The accessory is one pipe with no connection state. When a host process or the phone app
//! starts again, the other end can still read or write bytes of the earlier session, and a
//! phone read that waited at close takes the next host transfer. So each new link starts with
//! markers, and both ends drop every byte before them. Each host attempt has a new random
//! attempt id, and each marker carries it:
//!
//! 1. The host sends `SYNC` again and again until it reads `ACK` with its own attempt id.
//! 2. The phone drops bytes until a `SYNC`, and sends one `ACK` with the same attempt id.
//!    Until `GO`, it answers each `SYNC` with a different attempt id again, so a host that
//!    stopped after `ACK` and starts again does not stay without an answer.
//! 3. The host sends `GO` with its attempt id and waits until the phone has read it. The
//!    phone drops bytes until a `GO` with the attempt id that it answered last.
//!
//! After `ACK` on the host and `GO` on the phone, every byte belongs to the new session.
//! `AccessorySync.kt` holds the same markers.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

/// The start of every marker. Its first byte is not in the rest of a marker, and attempt ids
/// are lowercase hexadecimal, so a failed partial match can only start again at the current
/// byte.
pub const MARKER_HEAD: [u8; 14] = *b"CrownLink-AOA-";
/// The second byte of each marker kind. A peer with other markers gets no answer.
pub const PROTOCOL_VERSION: u8 = b'2';
pub const SYNC: MarkerKind = [b'S', PROTOCOL_VERSION];
pub const ACK: MarkerKind = [b'A', PROTOCOL_VERSION];
pub const GO: MarkerKind = [b'G', PROTOCOL_VERSION];
pub const ATTEMPT_LEN: usize = 16;
pub const MARKER_LEN: usize = MARKER_HEAD.len() + SYNC.len() + ATTEMPT_LEN;

pub type MarkerKind = [u8; 2];
pub type Attempt = [u8; ATTEMPT_LEN];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Marker {
    pub(crate) kind: MarkerKind,
    pub(crate) attempt: Attempt,
}

impl Marker {
    pub(crate) const fn to_bytes(self) -> [u8; MARKER_LEN] {
        let mut bytes = [0; MARKER_LEN];
        let (head, tail) = bytes.split_at_mut(MARKER_HEAD.len());
        head.copy_from_slice(&MARKER_HEAD);
        let (kind, attempt) = tail.split_at_mut(self.kind.len());
        kind.copy_from_slice(&self.kind);
        attempt.copy_from_slice(&self.attempt);
        bytes
    }
}

/// A new attempt id. It only has to be different from the ids of earlier attempts.
pub(crate) fn new_attempt() -> Attempt {
    static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
    let seed = RandomState::new().hash_one((
        SystemTime::now(),
        std::process::id(),
        ATTEMPTS.fetch_add(1, Ordering::Relaxed),
    ));
    let mut attempt = [0; ATTEMPT_LEN];
    attempt.copy_from_slice(format!("{seed:016x}").as_bytes());
    attempt
}

/// Finds markers in a byte stream that arrives in pieces.
#[derive(Debug, Default)]
pub(crate) struct MarkerScanner {
    head_matched: usize,
    kind: MarkerKind,
    attempt: Attempt,
    tail_len: usize,
}

impl MarkerScanner {
    /// The next complete marker, and the count of bytes of `bytes` up to its end.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Option<(usize, Marker)> {
        for (index, &byte) in bytes.iter().enumerate() {
            if self.head_matched == MARKER_HEAD.len() {
                if fits_tail(self.tail_len, byte) {
                    if let Some(marker) = self.push_tail(byte) {
                        return Some((index + 1, marker));
                    }
                    continue;
                }
                *self = Self::default();
            }
            self.head_matched = if MARKER_HEAD.get(self.head_matched) == Some(&byte) {
                self.head_matched + 1
            } else {
                usize::from(MARKER_HEAD.first() == Some(&byte))
            };
        }
        None
    }

    fn push_tail(&mut self, byte: u8) -> Option<Marker> {
        let slot = match self.tail_len.checked_sub(self.kind.len()) {
            None => self.kind.get_mut(self.tail_len),
            Some(attempt_index) => self.attempt.get_mut(attempt_index),
        };
        if let Some(slot) = slot {
            *slot = byte;
        }
        self.tail_len += 1;
        if self.tail_len < self.kind.len() + ATTEMPT_LEN {
            return None;
        }
        let marker = Marker {
            kind: self.kind,
            attempt: self.attempt,
        };
        *self = Self::default();
        Some(marker)
    }
}

/// True when `byte` can be at `position` after the marker head.
fn fits_tail(position: usize, byte: u8) -> bool {
    match position {
        0 => [SYNC, ACK, GO]
            .iter()
            .any(|kind| kind.first() == Some(&byte)),
        1 => byte == PROTOCOL_VERSION,
        _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
    }
}
