//! WAV reader: RIFF, plus RF64/BW64 for files over 4 GiB.

use crate::{Audio, canon::AudioHasher};
use anyhow::{Context, Result, bail, ensure};
use std::io::{ErrorKind, Read};

const PCM: u16 = 1;
const FLOAT: u16 = 3;
const EXTENSIBLE: u16 = 0xfffe;
/// The part of an extensible format GUID that follows its format tag.
const GUID_TAIL: [u8; 14] = *b"\x00\x00\x00\x00\x10\x00\x80\x00\x00\xaa\x00\x38\x9b\x71";
/// A 32-bit size that means "see ds64" in RF64, and "unknown" when a WAV was written to a pipe.
const UNKNOWN: u32 = u32::MAX;

struct Format {
    float: bool,
    channels: u16,
    sample_rate: u32,
    /// Bytes per sample as stored.
    width: usize,
    bits: u16,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes(b[i..i + 2].try_into().unwrap())
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}

pub fn hash(mut r: impl Read) -> Result<Audio> {
    let mut riff = [0; 12];
    r.read_exact(&mut riff).context("truncated WAV header")?;
    let rf64 = matches!(&riff[..4], b"RF64" | b"BW64");
    ensure!(&riff[8..] == b"WAVE", "RIFF file is not a WAV");

    let mut format = None;
    let mut ds64_data_len = None;
    loop {
        let mut header = [0; 8];
        r.read_exact(&mut header).context("WAV has no data chunk")?;
        let len = u32_at(&header, 4);
        match &header[..4] {
            b"data" => {
                let format = format.context("WAV data chunk comes before its fmt chunk")?;
                let len = match len {
                    UNKNOWN if rf64 => Some(ds64_data_len.context("RF64 file has no ds64 chunk")?),
                    UNKNOWN => None,
                    len => Some(u64::from(len)),
                };
                return hash_data(r, &format, len);
            }
            id => {
                let mut body = Vec::new();
                let padded = u64::from(len) + u64::from(len % 2);
                if matches!(id, b"fmt " | b"ds64") {
                    r.by_ref().take(padded).read_to_end(&mut body)?;
                    ensure!(body.len() >= len as usize, "truncated WAV header");
                } else {
                    std::io::copy(&mut r.by_ref().take(padded), &mut std::io::sink())?;
                }
                if id == b"fmt " {
                    format = Some(parse_format(&body)?);
                } else if id == b"ds64" {
                    ensure!(body.len() >= 16, "ds64 chunk is too short");
                    ds64_data_len = Some(u64::from_le_bytes(body[8..16].try_into().unwrap()));
                }
            }
        }
    }
}

fn parse_format(b: &[u8]) -> Result<Format> {
    ensure!(b.len() >= 16, "fmt chunk is too short");
    let mut tag = u16_at(b, 0);
    let channels = u16_at(b, 2);
    let sample_rate = u32_at(b, 4);
    let block_align = usize::from(u16_at(b, 12));
    let container_bits = u16_at(b, 14);
    let mut bits = container_bits;
    if tag == EXTENSIBLE {
        ensure!(b.len() >= 40, "extensible fmt chunk is too short");
        ensure!(b[26..40] == GUID_TAIL, "unsupported WAV sub-format");
        tag = u16_at(b, 24);
        let valid = u16_at(b, 18);
        if valid != 0 {
            ensure!(
                valid <= container_bits,
                "WAV valid bits exceed its container size"
            );
            bits = valid;
        }
    }
    let float = match tag {
        PCM => false,
        FLOAT => true,
        _ => bail!("WAV holds format 0x{tag:04x}, not linear PCM or float"),
    };
    ensure!(channels > 0, "file has 0 channels");
    let width = usize::from(container_bits).div_ceil(8);
    ensure!(
        block_align == width * usize::from(channels),
        "WAV block size {block_align} does not fit {channels} channels of {container_bits} bits"
    );
    let supported = if float {
        matches!(container_bits, 32 | 64)
    } else {
        (1..=4).contains(&width)
    };
    ensure!(
        supported,
        "unsupported WAV sample size: {container_bits} bits"
    );
    Ok(Format {
        float,
        channels,
        sample_rate,
        width,
        bits,
    })
}

fn hash_data(r: impl Read, f: &Format, len: Option<u64>) -> Result<Audio> {
    let mut hasher = AudioHasher::new(f.sample_rate, u32::from(f.channels))?;
    let mut r = r.take(len.unwrap_or(u64::MAX));
    let mut buf = vec![0; f.width * (1 << 14)];
    let mut total = 0;
    let (mut ints, mut floats) = (Vec::new(), Vec::new());
    loop {
        let n = read_full(&mut r, &mut buf)?;
        total += n as u64;
        let samples = &buf[..n];
        ensure!(
            n.is_multiple_of(f.width),
            "WAV data ends in the middle of a sample"
        );
        ints.clear();
        floats.clear();
        match (f.float, f.width) {
            (true, 4) => convert(samples, &mut floats, |s| f32::from_le_bytes(s).into()),
            (true, _) => convert(samples, &mut floats, f64::from_le_bytes),
            // Samples of up to 8 bits are unsigned.
            (false, 1) => convert(samples, &mut ints, |[s]| (i32::from(s) - 128) << 24),
            // Wider ones are signed. Depths that don't fill the container are left-justified in
            // it, so the container's full scale is the right one to use for them too.
            (false, 2) => convert(samples, &mut ints, |[a, b]| {
                i32::from_le_bytes([0, 0, a, b])
            }),
            (false, 3) => convert(samples, &mut ints, |[a, b, c]| {
                i32::from_le_bytes([0, a, b, c])
            }),
            (false, _) => convert(samples, &mut ints, i32::from_le_bytes),
        }
        hasher.push_ints(&ints, 32);
        hasher.push_floats(&floats)?;
        if n < buf.len() {
            break;
        }
    }
    if let Some(len) = len {
        ensure!(
            total == len,
            "WAV is truncated: expected {len} bytes of audio, found {total}"
        );
    }
    let kind = if f.float { "float" } else { "int" };
    Audio::new(
        hasher,
        "WAV",
        format!("{}-bit {kind}", f.bits),
        f.sample_rate,
        f.channels.into(),
    )
}

/// Converts samples stored in `N` bytes each.
fn convert<const N: usize, T>(raw: &[u8], out: &mut Vec<T>, f: impl Fn([u8; N]) -> T) {
    out.extend(raw.as_chunks().0.iter().map(|&s| f(s)));
}

/// Fills `buf` as far as the input allows.
pub fn read_full(r: &mut impl Read, buf: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(read) => n += read,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(n)
}
