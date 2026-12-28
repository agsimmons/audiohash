//! Hashes the decoded audio of lossless files, and the compressed audio of lossy ones.
//!
//! This library has no public API yet. What it exports is only for the `audiohash` program, is
//! hidden from the documentation, and can change at any time.

mod aac;
mod alac;
mod bits;
mod canon;
mod flac;
mod mp3;
mod mp4;
mod wav;

use anyhow::{Context, Result, bail, ensure};
use canon::{AudioHasher, PacketHasher};
use std::{
    fmt,
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};
use symphonia::core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_ALAC};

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

    fn from_packets(hasher: PacketHasher, codec: &str, rate: u32, channels: u32) -> Result<Self> {
        let (hash, packets) = hasher.finish()?;
        let description = format!("{codec} (lossy), {rate} Hz, {channels} ch, {packets} packets");
        Ok(Self { hash, description })
    }
}

/// The error for audio that is not damaged, but in a codec that isn't to be hashed.
#[doc(hidden)]
#[derive(Debug)]
pub struct WrongCodec(&'static str);

impl fmt::Display for WrongCodec {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for WrongCodec {}

/// Hashes a file, using up to `threads` threads. Lossy audio is an error unless `lossy` is set.
#[doc(hidden)]
pub fn hash_file(path: &Path, threads: usize, lossy: bool) -> Result<Audio> {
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
            let track = mp4::Track::open(file)?;
            match track.codec {
                CODEC_ID_ALAC => alac::hash(track, threads),
                CODEC_ID_AAC if lossy => aac::hash(track),
                CODEC_ID_AAC => bail!(WrongCodec("the audio in this MP4 is AAC, which is lossy")),
                _ => bail!(WrongCodec("unsupported codec in MP4")),
            }
        }
        // MP3 can have padding before the audio.
        [0, 0, 0, 0, ..] if lossy => {
            file.seek(SeekFrom::Start(start))?;
            mp3::hash(file)
        }
        _ if mp3::is_frame(&magic) => {
            ensure!(lossy, WrongCodec("this is an MP3, which is lossy"));
            file.seek(SeekFrom::Start(start))?;
            mp3::hash(file)
        }
        _ => bail!("not a WAV, FLAC or M4A file"),
    }
}

/// Moves past any ID3v2 tags, which are normal in MP3, and which some taggers put in front of FLAC.
fn skip_id3(file: &mut File) -> Result<()> {
    let mut start = 0;
    loop {
        file.seek(SeekFrom::Start(start))?;
        let mut header = Vec::new();
        Read::by_ref(file).take(10).read_to_end(&mut header)?;
        match mp3::id3v2_len(&header) {
            Some(len) => start += len as u64,
            None => break,
        }
    }
    file.seek(SeekFrom::Start(start))?;
    Ok(())
}
