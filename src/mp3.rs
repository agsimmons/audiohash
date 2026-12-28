//! The compressed audio of MP3 files.

use crate::{Audio, canon::PacketHasher};
use anyhow::{Result, bail, ensure};
use std::io::Read;

pub fn hash(mut r: impl Read) -> Result<Audio> {
    let mut data = Vec::new();
    r.read_to_end(&mut data)?;
    let mut rest = &data[..];
    let mut hasher = PacketHasher::new("mp3");
    let mut first: Option<Header> = None;
    let mut is_first_frame = true;
    while !rest.is_empty() {
        let position = data.len() - rest.len();
        if let Some(len) = tag_len(rest) {
            ensure!(len <= rest.len(), "MP3 ends in the middle of a tag");
            rest = &rest[len..];
            continue;
        }
        // Some programs leave padding before or after the audio, but it has no place in between.
        if rest[0] == 0 {
            let zeros = rest.iter().take_while(|&&b| b == 0).count();
            rest = &rest[zeros..];
            ensure!(
                first.is_none() || rest.is_empty() || tag_len(rest).is_some(),
                "MP3 is damaged at byte {position}"
            );
            continue;
        }
        let Some(header) = Header::parse(rest) else {
            bail!("MP3 is damaged at byte {position}");
        };
        ensure!(header.len <= rest.len(), "MP3 is truncated");
        let (frame, after) = rest.split_at(header.len);
        rest = after;
        if let Some(first) = &first {
            ensure!(
                (header.sample_rate, header.channels) == (first.sample_rate, first.channels),
                "audio format changes partway through"
            );
        }
        if !(is_first_frame && is_info_frame(frame, &header)) {
            hasher.push(frame)?;
        }
        is_first_frame = false;
        first.get_or_insert(header);
    }
    let Some(first) = first else {
        bail!("MP3 has no audio");
    };
    Audio::from_packets(hasher, "MP3", first.sample_rate, first.channels)
}

/// Whether data starts with an MP3 frame.
pub fn is_frame(data: &[u8]) -> bool {
    Header::parse(data).is_some()
}

struct Header {
    /// Of the whole frame, in bytes.
    len: usize,
    sample_rate: u32,
    channels: u32,
    /// Size of what comes between the header and the compressed samples.
    side_info_len: usize,
}

impl Header {
    fn parse(data: &[u8]) -> Option<Self> {
        const KBPS: [u32; 15] = [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ];
        const KBPS_LOW: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

        let &[0xff, b, c, d, ..] = data else {
            return None;
        };
        // MPEG-2 and 2.5 are extensions to lower sample rates.
        let halvings = match b >> 3 & 3 {
            0 => 2,
            2 => 1,
            3 => 0,
            _ => return None,
        };
        let is_layer_3 = b >> 1 & 3 == 1;
        let kbps = if halvings == 0 { KBPS } else { KBPS_LOW };
        // 0 means a bit rate that isn't stated, which is hardly ever used.
        let kbps = *kbps.get(usize::from(c >> 4)).filter(|&&n| n > 0)?;
        let sample_rate = *[44100, 48000, 32000].get(usize::from(c >> 2 & 3))? >> halvings;
        if b >> 5 != 7 || !is_layer_3 {
            return None;
        }
        let channels = if d >> 6 == 3 { 1 } else { 2 };
        let bits_per_kbps = if halvings == 0 { 144_000 } else { 72_000 };
        Some(Self {
            len: (bits_per_kbps * kbps / sample_rate + u32::from(c >> 1 & 1)) as usize,
            sample_rate,
            channels,
            side_info_len: match (halvings, channels) {
                (0, 2) => 32,
                (0, _) | (_, 2) => 17,
                _ => 9,
            },
        })
    }
}

/// Whether the first frame has information about the file in place of audio. Programs rewrite it
/// when they copy or tag a file, and players don't play it.
fn is_info_frame(frame: &[u8], header: &Header) -> bool {
    let at = |i: usize, names: &[&[u8]]| {
        names
            .iter()
            .any(|n| frame.get(i..).is_some_and(|f| f.starts_with(n)))
    };
    let xing: [&[u8]; 2] = [b"Xing", b"Info"];
    // Encoders disagree on whether a checksum, which takes 2 bytes, moves it.
    at(4 + header.side_info_len, &xing)
        || (frame[1] & 1 == 0 && at(6 + header.side_info_len, &xing))
        || at(36, &[b"VBRI"])
}

/// The length of the tag that data starts with, if there is one.
fn tag_len(data: &[u8]) -> Option<usize> {
    if data.starts_with(b"TAG") {
        // An "enhanced" ID3v1 tag comes before the normal one.
        return Some(if data.starts_with(b"TAG+") && data.len() > 128 {
            227
        } else {
            128
        });
    }
    if let Some(len) = id3v2_len(data) {
        return Some(len);
    }
    if data.starts_with(b"APETAGEX") && data.len() >= 32 {
        // The size covers everything but the header. A tag without one starts with its items, which
        // can't be recognized.
        let size = u32::from_le_bytes(data[12..16].try_into().unwrap());
        return Some(32 + size as usize);
    }
    if data.starts_with(b"LYRICSBEGIN") {
        let end = b"LYRICS200";
        let start = data.windows(end.len()).position(|w| w == end)?;
        return Some(start + end.len());
    }
    None
}

/// The length of the ID3v2 tag that data starts with, if there is one.
pub fn id3v2_len(data: &[u8]) -> Option<usize> {
    let [b'I', b'D', b'3', _, _, flags, a, b, c, d, ..] = *data else {
        return None;
    };
    let size = [a, b, c, d]
        .iter()
        .fold(0, |n, &x| n << 7 | usize::from(x & 0x7f));
    let footer = if flags & 0x10 != 0 { 10 } else { 0 };
    Some(10 + size + footer)
}
