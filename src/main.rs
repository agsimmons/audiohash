mod alac;
mod bits;
mod canon;
mod flac;
mod wav;

use anyhow::{Context, Result, bail};
use canon::AudioHasher;
use clap::Parser;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom, Write},
    num::NonZeroUsize,
    ops::ControlFlow,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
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

    /// Number of threads to use [default: one per CPU core]
    ///
    /// Several files are read at once if there is more than one. On a hard disk, `-j 1` can be
    /// faster.
    #[arg(short = 'j', long, value_name = "N")]
    threads: Option<NonZeroUsize>,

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

/// Hashes a file, using up to `threads` threads.
fn hash_file(path: &Path, threads: usize) -> Result<Audio> {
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

/// Hashes files on up to `threads` threads in total, and passes on the results in order, each as
/// soon as it and all before it are ready. Stops early if `report` breaks.
fn hash_files(
    files: &[PathBuf],
    threads: usize,
    mut report: impl FnMut(&Path, Result<Audio>) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let workers = threads.min(files.len());
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        for worker in 0..workers {
            let (next, tx) = (&next, tx.clone());
            // Threads that aren't needed for a file each help with decoding one.
            let threads = threads / workers + usize::from(worker < threads % workers);
            scope.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = files.get(i) else { break };
                    // Fails if reporting stopped early.
                    if tx.send((i, hash_file(path, threads))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut waiting = BTreeMap::new();
        let mut reported = 0;
        for (i, result) in rx {
            waiting.insert(i, result);
            while let Some(result) = waiting.remove(&reported) {
                report(&files[reported], result)?;
                reported += 1;
            }
        }
        ControlFlow::Continue(())
    })
}

fn main() -> ExitCode {
    let args = Args::parse();
    let threads = args
        .threads
        .or_else(|| thread::available_parallelism().ok())
        .map_or(1, NonZeroUsize::get);
    let mut status = ExitCode::SUCCESS;
    let done = hash_files(&args.files, threads, |path, result| {
        match result {
            Ok(audio) => {
                if writeln!(std::io::stdout(), "{}  {}", audio.hash, path.display()).is_err() {
                    return ControlFlow::Break(());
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
        ControlFlow::Continue(())
    });
    if done.is_break() {
        return ExitCode::FAILURE;
    }
    status
}
