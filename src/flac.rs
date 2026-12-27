//! FLAC decoder, following RFC 9639.
//!
//! Symphonia's decoder gets 32-bit stereo wrong, because the side channel then needs 33 bits, and
//! it skips damaged frames. This one uses 64-bit samples and treats any damage as an error. It
//! checks every frame's CRCs, the total length, and the MD5 of the audio where the file has one.

use crate::{Audio, canon::AudioHasher};
use anyhow::{Context, Result, bail, ensure};
use md5::{Digest, Md5};
use std::io::Read;

struct StreamInfo {
    sample_rate: u32,
    channels: u32,
    bits: u32,
    /// 0 if unknown.
    total_frames: u64,
    /// All zeros if unknown.
    md5: [u8; 16],
}

/// Reads the stream after its `fLaC` marker.
pub fn hash(mut r: impl Read) -> Result<Audio> {
    let info = read_metadata(&mut r)?;
    let mut hasher = AudioHasher::new(info.sample_rate, info.channels)?;
    let mut md5 = Md5::new();
    let mut md5_buf = Vec::new();
    let width = info.bits.div_ceil(8) as usize;
    let mut bits = BitReader::new(r);
    let mut channels = vec![Vec::new(); info.channels as usize];
    let mut frames = 0;

    // Stopping at the stated length leaves out any tags appended after the audio.
    while info.total_frames == 0 || frames < info.total_frames {
        if bits.at_end()? {
            break;
        }
        let len = decode_frame(&mut bits, &info, &mut channels)
            .with_context(|| format!("FLAC is damaged after sample {frames}"))?;
        md5_buf.clear();
        for i in 0..len {
            for channel in &channels {
                hasher.push_int(channel[i], info.bits);
                md5_buf.extend_from_slice(&channel[i].to_le_bytes()[..width]);
            }
        }
        md5.update(&md5_buf);
        frames += len as u64;
    }

    let total = info.total_frames;
    ensure!(
        total == 0 || frames == total,
        "FLAC has {frames} samples, but its header says {total}"
    );
    if info.md5 != [0; 16] {
        ensure!(
            md5.finalize()[..] == info.md5,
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

/// Decodes one frame into `channels`, returning its length in samples per channel.
fn decode_frame<R: Read>(
    r: &mut BitReader<R>,
    info: &StreamInfo,
    channels: &mut [Vec<i64>],
) -> Result<usize> {
    r.crc8 = 0;
    r.crc16 = 0;
    // The last bit is the blocking strategy, which only matters for seeking.
    ensure!(
        r.bits(16)? & 0xfffe == 0xfff8,
        "expected the start of a frame"
    );
    let size_code = r.bits(4)?;
    let rate_code = r.bits(4)?;
    let channel_code = r.bits(4)?;
    let bits_code = r.bits(3)?;
    ensure!(r.bits(1)? == 0, "reserved header bit is set");
    skip_coded_number(r)?;

    let len = match size_code {
        0 => bail!("reserved block size"),
        1 => 192,
        2..=5 => 576 << (size_code - 2),
        6 => r.bits(8)? + 1,
        7 => r.bits(16)? + 1,
        _ => 256 << (size_code - 8),
    } as usize;
    let rate = match rate_code {
        0 => u64::from(info.sample_rate),
        12 => r.bits(8)? * 1000,
        13 => r.bits(16)?,
        14 => r.bits(16)? * 10,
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
    let expected = r.crc8;
    ensure!(
        r.bits(8)? == u64::from(expected),
        "frame header checksum mismatch"
    );
    ensure!(
        rate == u64::from(info.sample_rate) && bits == info.bits && count == info.channels,
        "audio format changes partway through"
    );

    for (i, channel) in channels.iter_mut().enumerate() {
        // The side channel is a difference of two samples, so it needs an extra bit.
        let side = matches!((channel_code, i), (8, 1) | (9, 0) | (10, 1));
        channel.clear();
        decode_subframe(r, bits + u32::from(side), len, channel)?;
    }
    r.align();
    let expected = r.crc16;
    ensure!(
        r.bits(16)? == u64::from(expected),
        "frame checksum mismatch"
    );

    if let (8..=10, [a, b]) = (channel_code, &mut *channels) {
        for (a, b) in a.iter_mut().zip(b) {
            (*a, *b) = match channel_code {
                8 => (*a, *a - *b),
                9 => (*a + *b, *b),
                _ => {
                    let mid = *a << 1 | (*b & 1);
                    ((mid + *b) >> 1, (mid - *b) >> 1)
                }
            };
        }
    }
    // A valid stream can't contain samples outside its own bit depth.
    let max = (1i64 << (bits - 1)) - 1;
    ensure!(
        channels
            .iter()
            .flatten()
            .all(|&s| (-max - 1..=max).contains(&s)),
        "sample exceeds the bit depth"
    );
    Ok(len)
}

/// Skips the frame or sample number, which is coded like UTF-8.
fn skip_coded_number<R: Read>(r: &mut BitReader<R>) -> Result<()> {
    let first = r.bits(8)? as u8;
    let extra = match first.leading_ones() {
        0 => 0,
        n @ 2..=7 => n - 1,
        _ => bail!("invalid frame number"),
    };
    for _ in 0..extra {
        ensure!(r.bits(8)? >> 6 == 0b10, "invalid frame number");
    }
    Ok(())
}

fn decode_subframe<R: Read>(
    r: &mut BitReader<R>,
    bits: u32,
    len: usize,
    out: &mut Vec<i64>,
) -> Result<()> {
    ensure!(r.bits(1)? == 0, "subframe padding bit is set");
    let kind = r.bits(6)? as usize;
    // Low bits that are zero in every sample are left out of the coded samples.
    let wasted = if r.bits(1)? == 1 { r.unary()? + 1 } else { 0 };
    ensure!(wasted < u64::from(bits), "too many wasted bits");
    let bits = bits - wasted as u32;

    match kind {
        0 => out.resize(len, r.signed(bits)?),
        1 => {
            for _ in 0..len {
                out.push(r.signed(bits)?);
            }
        }
        8..=12 => {
            let coefficients: &[i64] = match kind - 8 {
                0 => &[],
                1 => &[1],
                2 => &[2, -1],
                3 => &[3, -3, 1],
                _ => &[4, -6, 4, -1],
            };
            read_warm_up(r, bits, len, kind - 8, out)?;
            decode_residual(r, len, coefficients, 0, out)?;
        }
        32..=63 => {
            let order = kind - 31;
            read_warm_up(r, bits, len, order, out)?;
            let precision = r.bits(4)? as u32 + 1;
            ensure!(precision < 16, "reserved coefficient precision");
            let shift = r.signed(5)?;
            ensure!(shift >= 0, "negative prediction shift");
            let mut coefficients = [0; 32];
            for c in &mut coefficients[..order] {
                *c = r.signed(precision)?;
            }
            decode_residual(r, len, &coefficients[..order], shift as u32, out)?;
        }
        _ => bail!("reserved subframe type"),
    }
    if wasted > 0 {
        out.iter_mut().for_each(|s| *s <<= wasted);
    }
    Ok(())
}

fn read_warm_up<R: Read>(
    r: &mut BitReader<R>,
    bits: u32,
    len: usize,
    order: usize,
    out: &mut Vec<i64>,
) -> Result<()> {
    ensure!(order <= len, "predictor is longer than its block");
    for _ in 0..order {
        out.push(r.signed(bits)?);
    }
    Ok(())
}

/// Reads the residual and adds it to the prediction from the preceding samples. The first
/// coefficient applies to the most recent sample.
fn decode_residual<R: Read>(
    r: &mut BitReader<R>,
    len: usize,
    coefficients: &[i64],
    shift: u32,
    out: &mut Vec<i64>,
) -> Result<()> {
    let param_bits = match r.bits(2)? {
        0 => 4,
        1 => 5,
        _ => bail!("reserved residual coding method"),
    };
    let partitions = 1usize << r.bits(4)?;
    let partition_len = len / partitions;
    ensure!(
        len.is_multiple_of(partitions) && partition_len >= coefficients.len(),
        "invalid residual partitions"
    );
    for partition in 1..=partitions {
        let param = r.bits(param_bits)? as u32;
        let escaped = param == (1 << param_bits) - 1;
        let raw_bits = if escaped { r.bits(5)? as u32 } else { 0 };
        while out.len() < partition * partition_len {
            let residual = if escaped {
                r.signed(raw_bits)?
            } else {
                let quotient = r.unary()?;
                ensure!(quotient <= u64::from(u32::MAX), "residual is too large");
                let folded = quotient << param | r.bits(param)?;
                (folded >> 1) as i64 ^ -((folded & 1) as i64)
            };
            // Damaged data can overflow, and is then caught by the frame checksum.
            let prediction = coefficients
                .iter()
                .zip(out.iter().rev())
                .fold(0i64, |sum, (c, s)| sum.wrapping_add(c.wrapping_mul(*s)));
            out.push(residual.wrapping_add(prediction >> shift));
        }
    }
    Ok(())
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

const CRC16: [u16; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = crc << 1 ^ if crc & 0x8000 != 0 { 0x8005 } else { 0 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Reads big-endian bit fields. It takes in a byte only once one of its bits is needed, so at a
/// byte boundary the checksums cover exactly the bytes read so far.
struct BitReader<R> {
    inner: R,
    buf: Box<[u8]>,
    pos: usize,
    end: usize,
    /// The low `count` bits are the unread ones.
    acc: u64,
    count: u32,
    crc8: u8,
    crc16: u16,
}

impl<R: Read> BitReader<R> {
    fn new(inner: R) -> Self {
        let buf = vec![0; 1 << 16].into_boxed_slice();
        Self {
            inner,
            buf,
            pos: 0,
            end: 0,
            acc: 0,
            count: 0,
            crc8: 0,
            crc16: 0,
        }
    }

    /// Whether the input is used up. Only meaningful at a byte boundary.
    fn at_end(&mut self) -> Result<bool> {
        while self.pos == self.end {
            self.pos = 0;
            self.end = match self.inner.read(&mut self.buf) {
                Ok(0) => return Ok(true),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => 0,
                Err(e) => return Err(e.into()),
            };
        }
        Ok(false)
    }

    #[inline]
    fn load(&mut self) -> Result<()> {
        if self.pos == self.end && self.at_end()? {
            bail!("unexpected end of file");
        }
        let byte = self.buf[self.pos];
        self.pos += 1;
        self.crc8 = CRC8[usize::from(self.crc8 ^ byte)];
        self.crc16 = self.crc16 << 8 ^ CRC16[usize::from((self.crc16 >> 8) as u8 ^ byte)];
        self.acc = self.acc << 8 | u64::from(byte);
        self.count += 8;
        Ok(())
    }

    /// Reads up to 56 bits.
    #[inline]
    fn bits(&mut self, n: u32) -> Result<u64> {
        while self.count < n {
            self.load()?;
        }
        self.count -= n;
        Ok(self.acc >> self.count & ((1 << n) - 1))
    }

    /// Reads a two's complement number of up to 56 bits.
    #[inline]
    fn signed(&mut self, n: u32) -> Result<i64> {
        if n == 0 {
            return Ok(0);
        }
        let shift = 64 - n;
        Ok((self.bits(n)? << shift) as i64 >> shift)
    }

    /// Counts zero bits up to the next one bit, and reads past it.
    #[inline]
    fn unary(&mut self) -> Result<u64> {
        let mut zeros = 0;
        loop {
            let unread = self.acc & ((1 << self.count) - 1);
            if unread != 0 {
                let top = 63 - unread.leading_zeros();
                zeros += u64::from(self.count - 1 - top);
                self.count = top;
                return Ok(zeros);
            }
            zeros += u64::from(self.count);
            self.count = 0;
            self.load()?;
        }
    }

    fn align(&mut self) {
        self.count -= self.count % 8;
    }
}
