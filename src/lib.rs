//! Hashes the decoded audio of lossless files.
//!
//! This library has no public API yet. What it exports is only for the `audiohash` program, is
//! hidden from the documentation, and can change at any time.

mod alac;
mod bits;
mod canon;
mod flac;
mod wav;

#[doc(hidden)]
pub use alac::NotAlac;

use anyhow::{Context, Result, bail};
use canon::AudioHasher;
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

#[doc(hidden)]
pub struct Audio {
    pub hash: String,
    pub description: String,
}

impl Audio {
    fn new(
        hasher: AudioHasher,
        codec: &str,
        depth: String,
        rate: u32,
        channels: u32,
    ) -> Result<Self> {
        let (hash, frames) = hasher.finish()?;
        let description = format!("{codec}, {depth}, {rate} Hz, {channels} ch, {frames} samples");
        Ok(Self { hash, description })
    }
}

/// Hashes a file, using up to `threads` threads.
#[doc(hidden)]
pub fn hash_file(path: &Path, threads: usize) -> Result<Audio> {
    let mut file = File::open(path)?;
    skip_id3(&mut file)?;
    let start = file.stream_position()?;
    let mut magic = [0; 8];
    file.read_exact(&mut magic)
        .context("not a WAV, FLAC or M4A file")?;
    match &magic {
        [b'f', b'L', b'a', b'C', ..] => {
            file.seek(SeekFrom::Start(start + 4))?;
            flac::hash(BufReader::new(file), threads)
        }
        [b'R', b'I', b'F', b'F', ..]
        | [b'R', b'F', b'6', b'4', ..]
        | [b'B', b'W', b'6', b'4', ..] => {
            file.seek(SeekFrom::Start(start))?;
            wav::hash(BufReader::new(file))
        }
        [_, _, _, _, b'f', b't', b'y', b'p'] => {
            file.seek(SeekFrom::Start(start))?;
            alac::hash(file, threads)
        }
        _ => bail!("not a WAV, FLAC or M4A file"),
    }
}

/// Moves past an ID3v2 tag, which some taggers put in front of FLAC.
fn skip_id3(file: &mut File) -> Result<()> {
    let mut header = Vec::new();
    Read::by_ref(file).take(10).read_to_end(&mut header)?;
    let end = match header[..] {
        [b'I', b'D', b'3', _, _, _, a, b, c, d] => {
            10 + [a, b, c, d]
                .iter()
                .fold(0, |n, &x| n << 7 | u64::from(x & 0x7f))
        }
        _ => 0,
    };
    file.seek(SeekFrom::Start(end))?;
    Ok(())
}
