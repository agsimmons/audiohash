//! The canonical form of audio that gets hashed. See "Hash format" in README.md.
//!
//! Any change to the bytes produced here changes every hash, so it requires a new `VERSION`.

use anyhow::{Result, bail, ensure};
use xxhash_rust::xxh3::Xxh3;

/// Names both the canonical form (`ah1`) and the hash algorithm.
pub const TAG: &str = "ah1:xxh3-128";
const MAGIC: &[u8] = b"audiohash1\n";

/// Samples are converted this many at a time, which fits the L1 cache.
const CHUNK: usize = 1 << 11;

/// Hashes interleaved samples, fed in WAV channel order.
pub struct AudioHasher {
    hash: Xxh3,
    buf: Vec<[u8; 8]>,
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
            buf: vec![[0; 8]; CHUNK],
            channels,
            samples: 0,
        })
    }

    /// Adds signed integer samples with a full scale of `bits` bits.
    ///
    /// An i32 converts to f64 exactly, and multiplying by a power of two is exact.
    pub fn push_ints(&mut self, samples: &[i32], bits: u32) {
        debug_assert!((1..=32).contains(&bits));
        let scale = 1.0 / (1u64 << (bits - 1)) as f64;
        self.push(samples, |s| f64::from(s) * scale);
    }

    /// Adds floating point samples, where full scale is ±1.0.
    pub fn push_floats(&mut self, samples: &[f64]) -> Result<()> {
        if let Some(i) = samples.iter().position(|s| s.is_nan()) {
            bail!(
                "sample {} is NaN, which has no defined value to hash",
                self.samples + i as u64
            );
        }
        // Adding 0.0 turns -0.0 into 0.0 and leaves every other value alone.
        self.push(samples, |s| s + 0.0);
        Ok(())
    }

    #[inline]
    fn push<T: Copy>(&mut self, samples: &[T], convert: impl Fn(T) -> f64) {
        for chunk in samples.chunks(CHUNK) {
            let buf = &mut self.buf[..chunk.len()];
            for (out, &sample) in buf.iter_mut().zip(chunk) {
                *out = convert(sample).to_le_bytes();
            }
            self.hash.update(buf.as_flattened());
        }
        self.samples += samples.len() as u64;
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
        self.hash.update(&frames.to_le_bytes());
        Ok((format!("{TAG}:{:032x}", self.hash.digest128()), frames))
    }
}

/// Hashes the compressed audio of lossy files, which have no exact decoded form.
pub struct PacketHasher {
    codec: &'static str,
    hash: Xxh3,
    packets: u64,
}

impl PacketHasher {
    /// `codec` goes into the hash and its tag, so that hashes of different kinds can't be confused.
    pub fn new(codec: &'static str) -> Self {
        let mut hash = Xxh3::new();
        hash.update(format!("audiohash1-{codec}\n").as_bytes());
        Self {
            codec,
            hash,
            packets: 0,
        }
    }

    pub fn push_header(&mut self, field: u32) {
        self.hash.update(&field.to_le_bytes());
    }

    pub fn push(&mut self, packet: &[u8]) -> Result<()> {
        self.hash
            .update(&u32::try_from(packet.len())?.to_le_bytes());
        self.hash.update(packet);
        self.packets += 1;
        Ok(())
    }

    /// Returns the tagged hash and the number of packets.
    pub fn finish(mut self) -> Result<(String, u64)> {
        ensure!(self.packets > 0, "file contains no audio");
        self.hash.update(&self.packets.to_le_bytes());
        let (codec, hash) = (self.codec, self.hash.digest128());
        Ok((format!("ah1-{codec}:xxh3-128:{hash:032x}"), self.packets))
    }
}

/// Appends the interleaved samples of channels of equal length to `out`.
pub fn interleave(channels: &[&[i32]], out: &mut Vec<i32>) {
    let len = channels.first().map_or(0, |c| c.len());
    let start = out.len();
    out.resize(start + len * channels.len(), 0);
    let out = &mut out[start..];
    if let [left, right] = channels {
        for ((out, &l), &r) in out.as_chunks_mut().0.iter_mut().zip(*left).zip(*right) {
            *out = [l, r];
        }
        return;
    }
    for (i, channel) in channels.iter().enumerate() {
        for (out, &sample) in out[i..].iter_mut().step_by(channels.len()).zip(*channel) {
            *out = sample;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(rate: u32, channels: u32, samples: &[f64]) -> String {
        let mut h = AudioHasher::new(rate, channels).unwrap();
        h.push_floats(samples).unwrap();
        h.finish().unwrap().0
    }

    #[test]
    fn equal_values_hash_equally_at_any_depth() {
        let expected = hash(48000, 1, &[-1.0, 0.5, 0.0]);
        for bits in [8, 12, 16, 20, 24, 32] {
            let mut h = AudioHasher::new(48000, 1).unwrap();
            h.push_ints(&[i32::MIN >> (32 - bits), 1 << (bits - 2), 0], bits);
            assert_eq!(h.finish().unwrap().0, expected, "{bits} bits");
        }
        assert_eq!(hash(48000, 1, &[-1.0, 0.5, -0.0]), expected);
    }

    #[test]
    fn one_lsb_at_32_bits_changes_the_hash() {
        let one = |v| {
            let mut h = AudioHasher::new(48000, 1).unwrap();
            h.push_ints(&[v], 32);
            h.finish().unwrap().0
        };
        assert_ne!(one(i32::MAX), one(i32::MAX - 1));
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
                .push_floats(&[f64::NAN])
                .is_err()
        );
        assert!(AudioHasher::new(48000, 1).unwrap().finish().is_err());
    }
}
