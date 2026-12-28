//! Finds audio files in directories.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// MP4 and MOV files can hold ALAC too, but they are nearly always video.
const EXTENSIONS: [&str; 3] = ["wav", "flac", "m4a"];

/// Finds the audio files in `root` and its subdirectories, sorted by path. Anything that can't be
/// read is passed to `on_error`, and the search goes on.
///
/// Links to directories are not followed, so there can't be loops, but links to files are.
pub fn audio_files(root: &Path, mut on_error: impl FnMut(&Path, io::Error)) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut directories = vec![root.to_owned()];
    while let Some(directory) = directories.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(e) => {
                on_error(&directory, e);
                continue;
            }
        };
        for entry in entries {
            let (path, kind) = match entry.and_then(|e| Ok((e.path(), e.file_type()?))) {
                Ok(entry) => entry,
                Err(e) => {
                    on_error(&directory, e);
                    continue;
                }
            };
            if kind.is_dir() {
                directories.push(path);
            } else if has_audio_extension(&path) {
                match fs::metadata(&path) {
                    Ok(target) if target.is_file() => found.push(path),
                    Ok(_) => {}
                    Err(e) => on_error(&path, e),
                }
            }
        }
    }
    found.sort();
    found
}

fn has_audio_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| EXTENSIONS.iter().any(|known| e.eq_ignore_ascii_case(known)))
}
