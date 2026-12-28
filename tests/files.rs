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

/// Of the compressed audio, from packets extracted with ffmpeg.
const MP3: &str = "ah1-mp3:xxh3-128:fb13ff113b16d641e47f2ebfc987b471";
const AAC: &str = "ah1-aac:xxh3-128:1113c84ba1558a68b31a2fd11bfea7c1";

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

/// Makes an empty directory for a test.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_in(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_audiohash"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    let text = |b| String::from_utf8(b).unwrap().replace('\\', "/");
    (
        output.status.success(),
        text(output.stdout),
        text(output.stderr),
    )
}

#[test]
fn searches_directories_only_with_a_flag() {
    let dir = scratch("search");
    fs::create_dir_all(dir.join("music/b/deep")).unwrap();
    fs::create_dir(dir.join("music/folder.wav")).unwrap();
    for (from, to) in [
        ("stereo16.wav", "z.WAV"),
        ("stereo16.flac", "b/deep/2.flac"),
        ("stereo16.m4a", "b/1.m4a"),
        ("stereo16.flac", "a.flac"),
        ("aac.m4a", "b/lossy.m4a"),
        ("aac.m4a", "cover.jpg"),
    ] {
        fs::copy(fixture(from), dir.join("music").join(to)).unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("..", dir.join("music/b/loop")).unwrap();

    let hash = EXPECTED[0].1;
    let expected: String = ["a.flac", "b/1.m4a", "b/deep/2.flac", "z.WAV"]
        .iter()
        .map(|f| format!("{hash}  music/{f}\n"))
        .collect();
    let (success, stdout, stderr) = run_in(&dir, &["-r", "music"]);
    assert_eq!(stdout, expected);
    assert!(stderr.contains("music/b/lossy.m4a: skipped"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(success);

    // Without the flag, the directory is an error, but files named next to it are still hashed.
    let (success, stdout, stderr) = run_in(&dir, &["music", "music/a.flac"]);
    assert_eq!(stdout, format!("{hash}  music/a.flac\n"));
    assert!(stderr.contains("use -r"), "{stderr}");
    assert!(!success);

    // A lossy file that was named directly is an error.
    let (success, stdout, _) = run_in(&dir, &["-r", "music/b/lossy.m4a"]);
    assert!(stdout.is_empty() && !success);
}

#[test]
fn reports_problems_found_while_searching() {
    let dir = scratch("problems");
    fs::create_dir(dir.join("empty")).unwrap();
    let (success, stdout, stderr) = run_in(&dir, &["-r", "empty"]);
    assert!(stderr.contains("no audio files found"), "{stderr}");
    assert!(stdout.is_empty() && !success);

    fs::write(dir.join("bad.flac"), "not audio").unwrap();
    fs::copy(fixture("stereo16.wav"), dir.join("good.wav")).unwrap();
    let (success, stdout, stderr) = run_in(&dir, &["-r", "."]);
    assert_eq!(stdout.lines().count(), 1);
    assert!(stderr.contains("bad.flac"), "{stderr}");
    assert!(!success);
}

#[test]
fn ignores_only_real_apple_double_files() {
    let dir = scratch("apple_double");
    let apple_double = b"\x00\x05\x16\x07\x00\x02\x00\x00Mac OS X        ";
    fs::copy(fixture("stereo16.flac"), dir.join("song.flac")).unwrap();
    fs::write(dir.join("._song.flac"), apple_double).unwrap();
    // Audio that happens to have such a name
    fs::copy(fixture("stereo16.flac"), dir.join("._real.flac")).unwrap();
    let hash = EXPECTED[0].1;
    let expected = format!("{hash}  ./._real.flac\n{hash}  ./song.flac\n");
    assert_eq!(run_in(&dir, &["-r", "."]), (true, expected, String::new()));

    // Other files with such a name, and AppleDouble files without one, are errors.
    fs::write(dir.join("._damaged.flac"), "?").unwrap();
    fs::write(dir.join("other.flac"), apple_double).unwrap();
    let (success, stdout, stderr) = run_in(&dir, &["-r", "."]);
    assert_eq!(stdout.lines().count(), 2);
    assert_eq!(stderr.lines().count(), 2, "{stderr}");
    assert!(!success);

    // So is one that was named directly.
    assert!(!run_in(&dir, &["-r", "._song.flac"]).0);
}

#[test]
fn hashes_lossy_audio_only_with_a_flag() {
    let dir = scratch("lossy");
    for name in ["joint.mp3", "aac.m4a", "aac_retagged.mp4", "stereo16.flac"] {
        fs::copy(fixture(name), dir.join(name)).unwrap();
    }
    for name in ["joint.mp3", "aac.m4a"] {
        let (success, stdout, stderr) = run_in(&dir, &[name]);
        assert!(stderr.contains("lossy"), "{stderr}");
        assert!(stdout.is_empty() && !success);
    }

    // An MP4 is only hashed when it is named, and lossless files hash the same as ever.
    let flac = EXPECTED[0].1;
    let expected = format!(
        "{AAC}  ./aac.m4a\n{MP3}  ./joint.mp3\n{flac}  ./stereo16.flac\n{AAC}  aac_retagged.mp4\n"
    );
    assert_eq!(
        run_in(&dir, &["--lossy", "-r", ".", "aac_retagged.mp4"]),
        (true, expected, String::new())
    );
}

#[test]
fn mp3_tags_and_padding_do_not_matter() {
    let dir = scratch("mp3_tags");
    let mp3 = fs::read(fixture("joint.mp3")).unwrap();
    let id3v2: &[u8] = b"ID3\x04\0\0\0\0\0\x05hello";
    let id3v2_with_footer: &[u8] = b"ID3\x04\0\x10\0\0\0\x05hello3DI\x04\0\x10\0\0\0\x05";
    let id3v1 = [&b"TAG"[..], &[b'x'; 125]].concat();
    let ape: &[u8] = b"APETAGEX\xd0\x07\0\0\x24\0\0\0\x01\0\0\0\0\0\0\xa0\0\0\0\0\0\0\0\0\
        itemAPETAGEX\xd0\x07\0\0\x24\0\0\0\x01\0\0\0\0\0\0\x80\0\0\0\0\0\0\0\0";
    for (before, after) in [
        (id3v2, &id3v1[..]),
        (id3v2_with_footer, ape),
        (&[id3v2, id3v2, &[0; 99]].concat(), &[ape, &id3v1].concat()),
        (&[0; 99], &[0; 99]),
    ] {
        fs::write(dir.join("a.mp3"), [before, &mp3, after].concat()).unwrap();
        assert_eq!(
            run_in(&dir, &["--lossy", "a.mp3"]),
            (true, format!("{MP3}  a.mp3\n"), String::new())
        );
    }

    // A gap in the audio, junk, and a cut are damage.
    let middle = mp3.len() / 2;
    for damaged in [
        [&mp3[..middle], &[0; 2000], &mp3[middle + 2000..]].concat(),
        [&mp3, &b"junk"[..]].concat(),
        mp3[..mp3.len() - 1].to_vec(),
    ] {
        fs::write(dir.join("a.mp3"), damaged).unwrap();
        let (success, stdout, _) = run_in(&dir, &["--lossy", "a.mp3"]);
        assert!(stdout.is_empty() && !success);
    }
}
