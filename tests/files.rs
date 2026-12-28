//! Checks the hashes of files made by other encoders (ffmpeg, flac, alac-encoder).
//!
//! The expected hashes were computed outside this program, by hashing the canonical bytes that
//! README.md describes with `xxhsum -H128`. If one changes, the hash format has changed.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const EXPECTED: &[(&str, &str)] = &[
    ("stereo16", "ah1:xxh3-128:2b5e3bc59a926f9bab05f32c611870c8"),
    ("stereo24", "ah1:xxh3-128:af80cea6fca4817e378c72ca2cf0e996"),
    ("stereo20", "ah1:xxh3-128:c2d210cad24afb320c8f1d476233b14b"),
    ("stereo32", "ah1:xxh3-128:ca7aa24d04fc2050835031438dfa33e9"),
    (
        "surround51",
        "ah1:xxh3-128:115ba2965377ce3ca2edd705d0cdeabb",
    ),
    (
        "surround61",
        "ah1:xxh3-128:4cbacf279291d34013826f0df9a31ab9",
    ),
    (
        "surround71",
        "ah1:xxh3-128:168d21fa4b274cf19d7dd5e25987fbec",
    ),
];

/// Of `long.flac` and `long.m4a`.
const LONG: &str = "ah1:xxh3-128:a569c2e1db3022140b35cff30eb1eda0";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn run(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_audiohash"))
        .arg(path)
        .output()
        .unwrap()
}

fn hash(path: &Path) -> String {
    let output = run(path);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    stdout.split_once("  ").unwrap().0.to_owned()
}

/// Writes a damaged copy of a fixture and asserts that it is refused.
fn assert_refused(name: &str, damage: impl Fn(&mut Vec<u8>)) {
    let mut data = fs::read(fixture(name)).unwrap();
    damage(&mut data);
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::write(&path, data).unwrap();
    let output = run(&path);
    assert!(!output.status.success(), "{name} was accepted");
    assert!(output.stdout.is_empty());
}

#[test]
fn every_format_gives_the_expected_hash() {
    for (name, expected) in EXPECTED {
        for extension in ["wav", "flac", "m4a"] {
            let name = format!("{name}.{extension}");
            assert_eq!(hash(&fixture(&name)), *expected, "{name}");
        }
    }
}

/// The files are long enough to be decoded in several rounds, and end partway through one.
#[test]
fn the_number_of_threads_does_not_matter() {
    let files = [fixture("long.flac"), fixture("long.m4a")];
    for threads in ["1", "2", "3", "4", "8"] {
        // One file at a time, and then both at once.
        for files in [&files[..1], &files[1..], &files[..]] {
            let output = Command::new(env!("CARGO_BIN_EXE_audiohash"))
                .args(["-j", threads])
                .args(files)
                .output()
                .unwrap();
            let expected: String = files
                .iter()
                .map(|f| format!("{LONG}  {}\n", f.display()))
                .collect();
            assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
        }
    }
}

#[test]
fn float_wav_matches_the_integers_it_came_from() {
    assert_eq!(
        hash(&fixture("stereo24_float.wav")),
        hash(&fixture("stereo24.wav"))
    );
}

#[test]
fn refuses_truncated_files() {
    for extension in ["wav", "flac", "m4a"] {
        assert_refused(&format!("stereo16.{extension}"), |d| {
            d.truncate(d.len() / 2)
        });
    }
}

#[test]
fn refuses_corrupt_flac() {
    assert_refused("stereo24.flac", |d| {
        let i = d.len() - 1000;
        d[i] ^= 1;
    });
}
