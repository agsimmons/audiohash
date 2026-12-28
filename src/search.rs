//! Finds audio files in directories.

use std::{
    fs::{self, File},
    io::{self, Read},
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
                    Ok(target) if target.is_file() && !is_apple_double(&path) => found.push(path),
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

/// Whether this is a file that macOS made to hold another file's metadata, on a drive that can't
/// store it. It has the other file's name after a `._`, including the extension.
fn is_apple_double(path: &Path) -> bool {
    let named_like_one = path
        .file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"._"));
    // Real audio could have such a name too, so check the contents. A file that can't be read is
    // left to be reported as an error.
    let mut magic = [0; 4];
    named_like_one
        && File::open(path).is_ok_and(|mut file| file.read_exact(&mut magic).is_ok())
        && magic == [0x00, 0x05, 0x16, 0x07]
}
