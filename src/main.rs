mod alac;
mod canon;
mod flac;
mod wav;

use anyhow::{Context, Result, bail};
use canon::AudioHasher;
use clap::Parser;
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

/// Hash the decoded audio of lossless files (WAV, FLAC, and ALAC in M4A/MP4).
///
/// Files with the same samples, sample rate and channels get the same hash, whatever their
/// format, compression, bit depth or tags.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Describe each file's audio on standard error
    #[arg(short, long)]
    verbose: bool,

    #[arg(required = true)]
    files: Vec<PathBuf>,
}

struct Audio {
    hash: String,
    description: String,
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

fn hash_file(path: &Path) -> Result<Audio> {
    let mut file = File::open(path)?;
    skip_id3(&mut file)?;
    let start = file.stream_position()?;
    let mut magic = [0; 8];
    file.read_exact(&mut magic)
        .context("not a WAV, FLAC or M4A file")?;
    match &magic {
        [b'f', b'L', b'a', b'C', ..] => {
            file.seek(SeekFrom::Start(start + 4))?;
            flac::hash(BufReader::new(file))
        }
        [b'R', b'I', b'F', b'F', ..]
        | [b'R', b'F', b'6', b'4', ..]
        | [b'B', b'W', b'6', b'4', ..] => {
            file.seek(SeekFrom::Start(start))?;
            wav::hash(BufReader::new(file))
        }
        [_, _, _, _, b'f', b't', b'y', b'p'] => {
            file.seek(SeekFrom::Start(start))?;
            alac::hash(file)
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

fn main() -> ExitCode {
    let args = Args::parse();
    let mut status = ExitCode::SUCCESS;
    for path in &args.files {
        match hash_file(path) {
            Ok(audio) => {
                if writeln!(std::io::stdout(), "{}  {}", audio.hash, path.display()).is_err() {
                    return ExitCode::FAILURE;
                }
                if args.verbose {
                    eprintln!("{}: {}", path.display(), audio.description);
                }
            }
            Err(e) => {
                eprintln!("audiohash: {}: {e:#}", path.display());
                status = ExitCode::FAILURE;
            }
        }
    }
    status
}
