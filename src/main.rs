use anyhow::Result;
use audiohash::{Audio, hash_file};
use clap::Parser;
use std::{
    collections::BTreeMap,
    io::Write,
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
