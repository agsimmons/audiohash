//! The canonical form of audio that gets hashed. See "Hash format" in README.md.
//!
//! Any change to the bytes produced here changes every hash, so it requires a new `VERSION`.

use anyhow::{Result, bail, ensure};
use xxhash_rust::xxh3::Xxh3;

/// Names both the canonical form (`ah1`) and the hash algorithm.
pub const TAG: &str = "ah1:xxh3-128";
const MAGIC: &[u8] = b"audiohash1\n";

/// Hashes interleaved samples, fed in WAV channel order.
pub struct AudioHasher {
    hash: Xxh3,
    buf: Vec<u8>,
    channels: u32,
    samples: u64,
}

impl AudioHasher {
    pub fn new(sample_rate: u32, channels: u32) -> Result<Self> {
        ensure!(sample_rate > 0, "sample rate is 0");
        ensure!(channels > 0, "file has 0 channels");
        let mut hash = Xxh3::new();
        hash.update(MAGIC);
        hash.update(&channels.to_le_bytes());
        hash.update(&sample_rate.to_le_bytes());
        Ok(Self {
            hash,
            buf: Vec::with_capacity(1 << 16),
            channels,
            samples: 0,
        })
    }

    /// Adds a signed integer sample with a full scale of `bits` bits.
    ///
    /// Integers of up to 53 bits convert to f64 exactly, and dividing by a power of two is exact.
    #[inline]
    pub fn push_int(&mut self, value: i64, bits: u32) {
        debug_assert!((1..=32).contains(&bits));
        self.push(value as f64 / (1u64 << (bits - 1)) as f64);
    }

    /// Adds a floating point sample, where full scale is ±1.0.
    #[inline]
    pub fn push_float(&mut self, value: f64) -> Result<()> {
        if value.is_nan() {
            bail!(
                "sample {} is NaN, which has no defined value to hash",
                self.samples
            );
        }
        // Adding 0.0 turns -0.0 into 0.0 and leaves every other value alone.
        self.push(value + 0.0);
        Ok(())
    }

    #[inline]
    fn push(&mut self, value: f64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self.samples += 1;
        if self.buf.len() >= 1 << 16 {
            self.hash.update(&self.buf);
            self.buf.clear();
        }
    }

    /// Returns the tagged hash and the number of frames (samples per channel).
    pub fn finish(mut self) -> Result<(String, u64)> {
        ensure!(self.samples > 0, "file contains no audio samples");
        let channels = u64::from(self.channels);
        ensure!(
            self.samples.is_multiple_of(channels),
            "audio ends in the middle of a frame"
        );
        let frames = self.samples / channels;
        self.hash.update(&self.buf);
        self.hash.update(&frames.to_le_bytes());
        Ok((format!("{TAG}:{:032x}", self.hash.digest128()), frames))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(rate: u32, channels: u32, samples: &[f64]) -> String {
        let mut h = AudioHasher::new(rate, channels).unwrap();
        samples.iter().for_each(|&s| h.push_float(s).unwrap());
        h.finish().unwrap().0
    }

    #[test]
    fn equal_values_hash_equally_at_any_depth() {
        let expected = hash(48000, 1, &[-1.0, 0.5, 0.0]);
        for bits in [8, 12, 16, 20, 24, 32] {
            let mut h = AudioHasher::new(48000, 1).unwrap();
            h.push_int(-(1i64 << (bits - 1)), bits);
            h.push_int(1i64 << (bits - 2), bits);
            h.push_int(0, bits);
            assert_eq!(h.finish().unwrap().0, expected, "{bits} bits");
        }
        assert_eq!(hash(48000, 1, &[-1.0, 0.5, -0.0]), expected);
    }

    #[test]
    fn one_lsb_at_32_bits_changes_the_hash() {
        let one = |v| {
            let mut h = AudioHasher::new(48000, 1).unwrap();
            h.push_int(v, 32);
            h.finish().unwrap().0
        };
        assert_ne!(one(i64::from(i32::MAX)), one(i64::from(i32::MAX) - 1));
    }

    #[test]
    fn rate_channels_and_length_matter() {
        let base = hash(48000, 1, &[0.0; 4]);
        assert_ne!(base, hash(44100, 1, &[0.0; 4]));
        assert_ne!(base, hash(48000, 2, &[0.0; 4]));
        assert_ne!(base, hash(48000, 1, &[0.0; 5]));
    }

    #[test]
    fn rejects_nan_and_empty() {
        assert!(
            AudioHasher::new(48000, 1)
                .unwrap()
                .push_float(f64::NAN)
                .is_err()
        );
        assert!(AudioHasher::new(48000, 1).unwrap().finish().is_err());
    }
}
