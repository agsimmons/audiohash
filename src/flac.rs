//! FLAC decoder, following RFC 9639.
//!
//! Symphonia's decoder gets 32-bit stereo wrong, because the side channel then needs 33 bits, and
//! it skips damaged frames. This one treats any damage as an error. It checks every frame's CRCs,
//! the total length, and the MD5 of the audio where the file has one.

use crate::{
    Audio,
    bits::Bits,
    canon::{AudioHasher, interleave},
    wav::read_full,
};
use anyhow::{Context, Result, bail, ensure};
use md5::{Digest, Md5};
use std::{io::Read, sync::mpsc, thread};

struct StreamInfo {
    sample_rate: u32,
    channels: u32,
    bits: u32,
    /// 0 if unknown.
    total_frames: u64,
    /// All zeros if unknown.
    md5: [u8; 16],
}

/// Enough samples to make passing them to another thread worthwhile.
const BATCH: usize = 1 << 16;

/// Reads the stream after its `fLaC` marker. With more than one thread, the MD5 is calculated on a
/// second one. FLAC's frames can't be found without decoding them, so there is no use for more.
pub fn hash(mut r: impl Read, threads: usize) -> Result<Audio> {
    let info = read_metadata(&mut r)?;
    let mut hasher = AudioHasher::new(info.sample_rate, info.channels)?;
    let mut md5 = (info.md5 != [0; 16]).then(|| AudioMd5::new(info.bits));

    let frames = if let Some(md5) = &mut md5
        && threads > 1
    {
        thread::scope(|scope| {
            // Batches go to the other thread and come back to be filled again.
            let (full_tx, full_rx) = mpsc::sync_channel::<Vec<i32>>(4);
            let (empty_tx, empty_rx) = mpsc::channel();
            scope.spawn(move || {
                for samples in full_rx {
                    md5.update(&samples);
                    // Fails once the decoder is done and needs no more batches.
                    let _ = empty_tx.send(samples);
                }
            });
            decode(r, &info, |samples| {
                hasher.push_ints(samples, info.bits);
                let next = empty_rx.try_recv().unwrap_or_default();
                full_tx
                    .send(std::mem::replace(samples, next))
                    .expect("the MD5 thread runs until the channel closes");
            })
        })?
    } else {
        decode(r, &info, |samples| {
            hasher.push_ints(samples, info.bits);
            if let Some(md5) = &mut md5 {
                md5.update(samples);
            }
        })?
    };

    let total = info.total_frames;
    ensure!(
        total == 0 || frames == total,
        "FLAC has {frames} samples, but its header says {total}"
    );
    if let Some(md5) = md5 {
        ensure!(
            md5.hash.finalize()[..] == info.md5,
            "FLAC audio does not match its stored MD5"
        );
    }
    Audio::new(
        hasher,
        "FLAC",
        format!("{}-bit int", info.bits),
        info.sample_rate,
        info.channels,
    )
}

/// Decodes all frames, passing on the interleaved samples in batches. Returns the number of samples
/// per channel.
fn decode(r: impl Read, info: &StreamInfo, mut batch: impl FnMut(&mut Vec<i32>)) -> Result<u64> {
    let mut input = Input::new(r);
    let mut decoder = Decoder::new(info);
    let mut samples = Vec::new();
    let mut frames = 0;
    // Stopping at the stated length leaves out any tags appended after the audio.
    while info.total_frames == 0 || frames < info.total_frames {
        let decoded = input
            .decode(|bits| decoder.frame(bits))
            .with_context(|| format!("FLAC is damaged after sample {frames}"))?;
        if decoded.is_none() {
            break;
        }
        let channels: Vec<&[i32]> = decoder.channels.iter().map(Vec::as_slice).collect();
        frames += channels[0].len() as u64;
        interleave(&channels, &mut samples);
        if samples.len() >= BATCH {
            batch(&mut samples);
            samples.clear();
        }
    }
    batch(&mut samples);
    Ok(frames)
}

/// The MD5 that FLAC files store of their audio. It covers the samples as little-endian integers
/// of as few whole bytes as fit them.
struct AudioMd5 {
    hash: Md5,
    bits: u32,
    buf: Vec<u8>,
}

impl AudioMd5 {
    fn new(bits: u32) -> Self {
        Self {
            hash: Md5::new(),
            bits,
            buf: Vec::new(),
        }
    }

    fn update(&mut self, samples: &[i32]) {
        fn pack<const N: usize>(samples: &[i32], buf: &mut Vec<u8>) {
            buf.resize(samples.len() * N, 0);
            for (out, sample) in buf.as_chunks_mut::<N>().0.iter_mut().zip(samples) {
                *out = *sample.to_le_bytes().first_chunk().unwrap();
            }
        }
        // Few enough at a time to stay in the cache.
        for samples in samples.chunks(1 << 12) {
            match self.bits.div_ceil(8) {
                1 => pack::<1>(samples, &mut self.buf),
                2 => pack::<2>(samples, &mut self.buf),
                3 => pack::<3>(samples, &mut self.buf),
                _ => pack::<4>(samples, &mut self.buf),
            }
            self.hash.update(&self.buf);
        }
    }
}

fn read_metadata(r: &mut impl Read) -> Result<StreamInfo> {
    let mut info = None;
    loop {
        let mut header = [0; 4];
        r.read_exact(&mut header)
            .context("truncated FLAC metadata")?;
        let len = u32::from_be_bytes([0, header[1], header[2], header[3]]);
        if header[0] & 0x7f == 0 {
            ensure!(len == 34, "FLAC stream info has the wrong size");
            let mut b = [0; 34];
            r.read_exact(&mut b).context("truncated FLAC metadata")?;
            // 20 bits of sample rate, 3 of channels - 1, 5 of bits - 1, 36 of total samples.
            let packed = u64::from_be_bytes(b[10..18].try_into()?);
            info = Some(StreamInfo {
                sample_rate: (packed >> 44) as u32,
                channels: (packed >> 41 & 7) as u32 + 1,
                bits: (packed >> 36 & 31) as u32 + 1,
                total_frames: packed & 0xf_ffff_ffff,
                md5: b[18..34].try_into()?,
            });
        } else {
            let copied = std::io::copy(&mut r.by_ref().take(len.into()), &mut std::io::sink())?;
            ensure!(copied == u64::from(len), "truncated FLAC metadata");
        }
        if header[0] & 0x80 != 0 {
            return info.context("FLAC has no stream info");
        }
    }
}

/// Buffers the file so that each frame can be decoded from one slice.
struct Input<R> {
    inner: R,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    at_eof: bool,
    largest_frame: usize,
}

impl<R: Read> Input<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            buf: vec![0; 1 << 18],
            start: 0,
            end: 0,
            at_eof: false,
            largest_frame: 0,
        }
    }

    /// Decodes the next frame, or returns `None` at the end of the file.
    fn decode(&mut self, mut frame: impl FnMut(&mut Bits) -> Result<()>) -> Result<Option<()>> {
        loop {
            // A frame's size isn't known until it is decoded. If it turns out not to be fully
            // buffered, it is decoded again, which guessing from earlier frames mostly avoids.
            if !self.at_eof && self.end - self.start <= self.largest_frame {
                self.fill()?;
            }
            if self.start == self.end {
                return Ok(None);
            }
            let mut bits = Bits::new(&self.buf[self.start..self.end]);
            let result = frame(&mut bits);
            if !bits.overrun() {
                result?;
                let len = (bits.position() / 8) as usize;
                self.start += len;
                self.largest_frame = self.largest_frame.max(len);
                return Ok(Some(()));
            }
            ensure!(!self.at_eof, "unexpected end of file");
            self.fill()?;
        }
    }

    fn fill(&mut self) -> Result<()> {
        self.buf.copy_within(self.start..self.end, 0);
        self.end -= self.start;
        self.start = 0;
        if self.end > self.buf.len() / 2 {
            self.buf.resize(self.buf.len() * 2, 0);
        }
        self.end += read_full(&mut self.inner, &mut self.buf[self.end..])?;
        self.at_eof = self.end < self.buf.len();
        Ok(())
    }
}

struct Decoder<'a> {
    info: &'a StreamInfo,
    /// The samples of the last frame.
    channels: Vec<Vec<i32>>,
    side: Vec<i64>,
    residual: Vec<i32>,
}

impl<'a> Decoder<'a> {
    fn new(info: &'a StreamInfo) -> Self {
        Self {
            info,
            channels: vec![Vec::new(); info.channels as usize],
            side: Vec::new(),
            residual: Vec::new(),
        }
    }

    /// Decodes one frame into `channels`. `r` must start at the frame.
    fn frame(&mut self, r: &mut Bits) -> Result<()> {
        let info = self.info;
        // The last bit is the blocking strategy, which only matters for seeking.
        ensure!(
            r.bits(16) & 0xfffe == 0xfff8,
            "expected the start of a frame"
        );
        let size_code = r.bits(4);
        let rate_code = r.bits(4);
        let channel_code = r.bits(4);
        let bits_code = r.bits(3);
        ensure!(r.bits(1) == 0, "reserved header bit is set");
        skip_coded_number(r)?;

        let len = match size_code {
            0 => bail!("reserved block size"),
            1 => 192,
            2..=5 => 576 << (size_code - 2),
            6 => r.bits(8) + 1,
            7 => r.bits(16) + 1,
            _ => 256 << (size_code - 8),
        } as usize;
        let rate = match rate_code {
            0 => u64::from(info.sample_rate),
            12 => r.bits(8) * 1000,
            13 => r.bits(16),
            14 => r.bits(16) * 10,
            15 => bail!("invalid sample rate"),
            n => [
                88200, 176400, 192000, 8000, 16000, 22050, 24000, 32000, 44100, 48000, 96000,
            ][n as usize - 1],
        };
        let bits = match bits_code {
            0 => info.bits,
            3 => bail!("reserved bit depth"),
            n => [8, 12, 0, 16, 20, 24, 32][n as usize - 1],
        };
        let count = match channel_code {
            0..=7 => channel_code as u32 + 1,
            8..=10 => 2,
            _ => bail!("reserved channel assignment"),
        };
        let expected = crc8(r.consumed());
        ensure!(
            r.bits(8) == u64::from(expected),
            "frame header checksum mismatch"
        );
        ensure!(
            rate == u64::from(info.sample_rate) && bits == info.bits && count == info.channels,
            "audio format changes partway through"
        );

        // The side channel is a difference of two samples, so it needs an extra bit.
        let side = match channel_code {
            8 | 10 => Some(1),
            9 => Some(0),
            _ => None,
        };
        for (i, channel) in self.channels.iter_mut().enumerate() {
            if side == Some(i) {
                decode_subframe(r, bits + 1, len, &mut self.side, &mut self.residual)?;
                channel.resize(len, 0);
            } else {
                decode_subframe(r, bits, len, channel, &mut self.residual)?;
            }
        }
        r.align();
        let expected = crc16(r.consumed());
        ensure!(r.bits(16) == u64::from(expected), "frame checksum mismatch");

        if let [a, b] = &mut *self.channels {
            let side = &self.side;
            let in_range = match channel_code {
                8 => undo_stereo(b, a, side, bits, |left, side| (left - side, left)),
                9 => undo_stereo(a, b, side, bits, |right, side| (right + side, right)),
                10 => undo_stereo(b, a, side, bits, |mid, side| {
                    let mid = mid << 1 | (side & 1);
                    ((mid - side) >> 1, (mid + side) >> 1)
                }),
                _ => true,
            };
            ensure!(in_range, "sample exceeds the bit depth");
        }
        Ok(())
    }
}

/// Works out two channels from `other`, which holds the one that was coded alongside `side`.
/// Returns whether all samples fit in `bits`.
#[inline]
fn undo_stereo(
    first: &mut [i32],
    other: &mut [i32],
    side: &[i64],
    bits: u32,
    f: impl Fn(i64, i64) -> (i64, i64),
) -> bool {
    let mut excess = 0;
    for ((first, other), &side) in first.iter_mut().zip(other).zip(side) {
        let (a, b) = f((*other).into(), side);
        excess |= excess_bits(a, bits) | excess_bits(b, bits);
        (*first, *other) = (a as i32, b as i32);
    }
    excess == 0
}

/// Returns 0 if `sample` fits in a signed integer of `bits` bits, and something else if not.
#[inline(always)]
fn excess_bits(sample: i64, bits: u32) -> u64 {
    sample.wrapping_add(1 << (bits - 1)) as u64 >> bits
}

/// Skips the frame or sample number, which is coded like UTF-8.
fn skip_coded_number(r: &mut Bits) -> Result<()> {
    let first = r.bits(8) as u8;
    let extra = match first.leading_ones() {
        0 => 0,
        n @ 2..=7 => n - 1,
        _ => bail!("invalid frame number"),
    };
    for _ in 0..extra {
        ensure!(r.bits(8) >> 6 == 0b10, "invalid frame number");
    }
    Ok(())
}

/// A type to decode samples into. Every sample is checked to fit its bit depth.
trait Sample: Copy + Default + Into<i64> {
    fn truncate(value: i64) -> Self;
}

impl Sample for i32 {
    fn truncate(value: i64) -> Self {
        value as i32
    }
}

/// For the side channel, which takes 33 bits in 32-bit audio.
impl Sample for i64 {
    fn truncate(value: i64) -> Self {
        value
    }
}

fn decode_subframe<T: Sample>(
    r: &mut Bits,
    bits: u32,
    len: usize,
    out: &mut Vec<T>,
    residual: &mut Vec<i32>,
) -> Result<()> {
    ensure!(r.bits(1) == 0, "subframe padding bit is set");
    let kind = r.bits(6) as usize;
    // Low bits that are zero in every sample are left out of the coded samples.
    let wasted = match r.bits(1) {
        1 => r.unary_then_bits(0).0 + 1,
        _ => 0,
    };
    ensure!(wasted < u64::from(bits), "too many wasted bits");
    let bits = bits - wasted as u32;

    out.resize(len, T::default());
    let order = match kind {
        0 | 1 => 0,
        8..=12 => kind - 8,
        32..=63 => kind - 31,
        _ => bail!("reserved subframe type"),
    };
    ensure!(order <= len, "predictor is longer than its block");
    if kind == 0 {
        out.fill(T::truncate(r.signed(bits)));
    } else {
        let stored = if kind == 1 { len } else { order };
        for sample in &mut out[..stored] {
            *sample = T::truncate(r.signed(bits));
        }
    }
    if kind >= 8 {
        let mut coefficients = [0; 32];
        let mut shift = 0;
        if kind < 32 {
            let fixed: &[i64] = [&[][..], &[1], &[2, -1], &[3, -3, 1], &[4, -6, 4, -1]][order];
            coefficients[..order].copy_from_slice(fixed);
        } else {
            let precision = r.bits(4) as u32 + 1;
            ensure!(precision < 16, "reserved coefficient precision");
            shift = r.signed(5);
            ensure!(shift >= 0, "negative prediction shift");
            for c in &mut coefficients[..order] {
                *c = r.signed(precision);
            }
        }
        residual.resize(len, 0);
        read_residual(r, order, residual)?;
        ensure!(
            predict(out, residual, &coefficients[..order], shift as u32, bits),
            "sample exceeds the bit depth"
        );
    }
    if wasted > 0 {
        for sample in out {
            *sample = T::truncate((*sample).into() << wasted);
        }
    }
    Ok(())
}

/// Fills `out` from index `order` on.
fn read_residual(r: &mut Bits, order: usize, out: &mut [i32]) -> Result<()> {
    let param_bits = match r.bits(2) {
        0 => 4,
        1 => 5,
        _ => bail!("reserved residual coding method"),
    };
    let partitions = 1usize << r.bits(4);
    let partition_len = out.len() / partitions;
    ensure!(
        out.len().is_multiple_of(partitions) && partition_len >= order,
        "invalid residual partitions"
    );
    for partition in 0..partitions {
        let start = partition * partition_len;
        let first = if partition == 0 { order } else { start };
        let out = &mut out[first..start + partition_len];
        let param = r.bits(param_bits) as u32;
        if param == (1 << param_bits) - 1 {
            let raw_bits = r.bits(5) as u32;
            for residual in out {
                *residual = r.signed(raw_bits) as i32;
            }
        } else {
            read_rice(r, param, out)?;
        }
    }
    Ok(())
}

fn read_rice(r: &mut Bits, param: u32, out: &mut [i32]) -> Result<()> {
    // A local copy lets the compiler keep the reader in registers.
    let mut local = r.clone();
    let mut largest = 0;
    // As many as usually fit in the 56 bits that a refill provides. A residual takes about 2 bits
    // more than the parameter.
    let per_refill = (56 / (param as usize + 3)).clamp(1, 8);
    for group in out.chunks_mut(per_refill) {
        local.refill();
        for residual in group {
            let (quotient, remainder) = local.unary_then_bits_buffered(param);
            largest = quotient.max(largest);
            let folded = (quotient << param | remainder) as u32;
            *residual = (folded >> 1) as i32 ^ -((folded & 1) as i32);
        }
    }
    *r = local;
    ensure!(
        largest <= u64::from(u32::MAX >> param),
        "residual is too large"
    );
    Ok(())
}

/// Fills `out` after its first samples, as many as there are coefficients, by adding the residual
/// to a prediction from the preceding samples. The first coefficient applies to the most recent
/// sample. Returns whether all samples fit in `bits`.
fn predict<T: Sample>(
    out: &mut [T],
    residual: &[i32],
    coefficients: &[i64],
    shift: u32,
    bits: u32,
) -> bool {
    // Compiles a version for each number of coefficients, so that its inner loop is unrolled.
    macro_rules! dispatch {
        ($($n:literal)*) => {
            match coefficients.len() {
                0 => predict_n::<T, 0>(out, residual, coefficients, shift, bits),
                $($n => predict_n::<T, $n>(out, residual, coefficients, shift, bits),)*
                _ => unreachable!("the order has 5 bits"),
            }
        };
    }
    dispatch!(1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32)
}

fn predict_n<T: Sample, const N: usize>(
    out: &mut [T],
    residual: &[i32],
    coefficients: &[i64],
    shift: u32,
    bits: u32,
) -> bool {
    let coefficients: &[i64; N] = coefficients.try_into().unwrap();
    let mut excess = 0;
    for i in N..out.len().min(residual.len()) {
        // Up to the first sample that doesn't fit, 32 products of 33 and 15 bits can't overflow.
        // After it the result doesn't matter.
        let mut sum = 0i64;
        // Oldest first, so that only the last step has to wait for the sample before this one.
        for (j, &c) in coefficients.iter().enumerate().rev() {
            sum = sum.wrapping_add(c.wrapping_mul(out[i - 1 - j].into()));
        }
        let sample = (sum >> shift).wrapping_add(residual[i].into());
        excess |= excess_bits(sample, bits);
        out[i] = T::truncate(sample);
    }
    excess == 0
}

const CRC8: [u8; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = crc << 1 ^ if crc & 0x80 != 0 { 0x07 } else { 0 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// `CRC16[n]` advances the checksum of a byte past `n` further bytes, so that 16 bytes can be
/// looked up at once.
const CRC16: [[u16; 256]; 16] = {
    let mut tables = [[0; 256]; 16];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut n = 0;
        while n < 16 {
            let mut bit = 0;
            while bit < 8 {
                crc = crc << 1 ^ if crc & 0x8000 != 0 { 0x8005 } else { 0 };
                bit += 1;
            }
            tables[n][i] = crc;
            n += 1;
        }
        i += 1;
    }
    tables
};

fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, |crc, &b| CRC8[usize::from(crc ^ b)])
}

fn crc16(data: &[u8]) -> u16 {
    let (chunks, rest) = data.as_chunks::<16>();
    let crc = chunks.iter().fold(0u16, |crc, chunk| {
        let mut chunk = *chunk;
        chunk[0] ^= (crc >> 8) as u8;
        chunk[1] ^= crc as u8;
        (0..16).fold(0, |sum, i| sum ^ CRC16[15 - i][usize::from(chunk[i])])
    });
    rest.iter().fold(crc, |crc, &b| {
        crc << 8 ^ CRC16[0][usize::from((crc >> 8) as u8 ^ b)]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_match_the_catalog() {
        // Check values of CRC-8/SMBUS and CRC-16/UMTS, which are FLAC's two checksums.
        assert_eq!(crc8(b"123456789"), 0xf4);
        assert_eq!(crc16(b"123456789"), 0xfee8);
    }
}
