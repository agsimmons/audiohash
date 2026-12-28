mod search;

use anyhow::Result;
use audiohash::{Audio, WrongCodec, hash_file};
use clap::Parser;
use std::{
    collections::BTreeMap,
    io::Write,
    num::NonZeroUsize,
    ops::ControlFlow,
    path::PathBuf,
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

    /// Hash the .wav, .flac and .m4a files in directories and their subdirectories
    ///
    /// An .m4a file found this way that isn't ALAC is skipped with a note. With --lossy, AAC and
    /// .mp3 files are included.
    #[arg(short, long)]
    recursive: bool,

    /// Also accept MP3 files and AAC in .m4a, hashing their audio as it is compressed
    ///
    /// These hashes tell whether two files hold the same MP3 or AAC audio, whatever their tags. They
    /// never match the hash of a lossless file or of another encode.
    #[arg(long)]
    lossy: bool,

    /// Files to hash, or directories with -r
    #[arg(required = true, value_name = "PATH")]
    paths: Vec<PathBuf>,
}

struct Input {
    path: PathBuf,
    /// Whether it was found in a directory, not named by the user.
    found: bool,
}

/// Works out which files to hash. Returns them and whether everything was found.
fn inputs(args: &Args) -> (Vec<Input>, bool) {
    let mut inputs = Vec::new();
    let mut complete = true;
    for path in &args.paths {
        if !path.is_dir() {
            inputs.push(Input {
                path: path.clone(),
                found: false,
            });
        } else if args.recursive {
            let files = search::audio_files(path, args.lossy, |path, e| {
                eprintln!("audiohash: {}: {e}", path.display());
                complete = false;
            });
            if files.is_empty() {
                eprintln!("audiohash: {}: no audio files found", path.display());
                complete = false;
            }
            inputs.extend(files.into_iter().map(|path| Input { path, found: true }));
        } else {
            eprintln!(
                "audiohash: {}: is a directory (use -r to search it)",
                path.display()
            );
            complete = false;
        }
    }
    (inputs, complete)
}

/// Hashes files on up to `threads` threads in total, and passes on the results in order, each as
/// soon as it and all before it are ready. Stops early if `report` breaks.
fn hash_files(
    files: &[Input],
    threads: usize,
    lossy: bool,
    mut report: impl FnMut(&Input, Result<Audio>) -> ControlFlow<()>,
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
                    let Some(file) = files.get(i) else { break };
                    // Fails if reporting stopped early.
                    if tx.send((i, hash_file(&file.path, threads, lossy))).is_err() {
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
    let (inputs, mut success) = inputs(&args);
    let done = hash_files(&inputs, threads, args.lossy, |input, result| {
        let path = &input.path;
        match result {
            Ok(audio) => {
                if writeln!(std::io::stdout(), "{}  {}", audio.hash, path.display()).is_err() {
                    return ControlFlow::Break(());
                }
                if args.verbose {
                    eprintln!("{}: {}", path.display(), audio.description);
                }
            }
            // Lossy files are to be expected in a music library, so they are not a failure there.
            Err(e) if input.found && e.is::<WrongCodec>() => {
                eprintln!("audiohash: {}: skipped, because {e:#}", path.display());
            }
            Err(e) => {
                let hint = if e.is::<WrongCodec>() && !args.lossy {
                    " (see --lossy)"
                } else {
                    ""
                };
                eprintln!("audiohash: {}: {e:#}{hint}", path.display());
                success = false;
            }
        }
        ControlFlow::Continue(())
    });
    if success && done.is_continue() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
