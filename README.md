# audiohash

Hashes the decoded audio of lossless files, so you can tell whether two files hold the same audio
whatever their format, compression level, encoder or tags.

```console
$ audiohash song.wav song.flac song.m4a
ah1:xxh3-128:c5c3ef76d871d4968d9f0294f6bb1c51  song.wav
ah1:xxh3-128:c5c3ef76d871d4968d9f0294f6bb1c51  song.flac
ah1:xxh3-128:c5c3ef76d871d4968d9f0294f6bb1c51  song.m4a
```

`-v` also describes each file's audio on standard error. The exit status is nonzero if any file
could not be hashed.

It uses all CPU cores, by hashing several files at once and, for FLAC and ALAC, by splitting up the
work on a single file. `-j N` limits it to N threads. `-j 1` can be faster on a hard disk, which is
slow at reading several files at once. Hashes are printed in the order the files were given.

### Directories

`-r` hashes the `.wav`, `.flac` and `.m4a` files in a directory and all its subdirectories. This also
avoids the shell's limit on the length of a command, which `audiohash **/*.flac` can run into.

```console
$ audiohash -r ~/Music > hashes.txt
```

The files are sorted by path, so the output of two runs can be compared with `diff`. Links to
directories are not followed. An `.m4a` file that holds something other than ALAC, usually AAC, is
skipped with a note on standard error and doesn't affect the exit status. A directory that can't be
read, or without any audio files, does. The `._` files that macOS leaves on some drives are ignored.

To hash other files, such as ALAC in an `.mp4`, name them directly.

### Lossy files

`--lossy` also accepts MP3 files, and AAC in `.m4a`, `.mp4` and `.mov`. This is experimental, so the
hashes may still change.

```console
$ audiohash --lossy song.mp3 song.m4a
ah1-mp3:xxh3-128:fb13ff113b16d641e47f2ebfc987b471  song.mp3
ah1-aac:xxh3-128:1113c84ba1558a68b31a2fd11bfea7c1  song.m4a
```

Decoders are allowed to round lossy audio differently, so there is no exact decoded form to hash.
What is hashed is the compressed audio. The hash tells whether two files hold the same MP3 or AAC
audio, whatever their tags, cover art or MP4 variant. It never matches the hash of a lossless file or
of another encode, and its tag names the codec to make that clear.

- Lossless files hash the same with or without the flag. With `-r`, it includes `.mp3` files, and AAC
  files are hashed instead of skipped.
- Truncated files are errors, except for an MP3 cut off exactly between two frames, which can't be
  told from a shorter one. Other damage usually shows up as a different hash.
- The delay and padding that players trim for gapless playback are not compared.
- AAC with a custom channel layout is not supported.

### Building

Build with `cargo build --release`, or install with `cargo install --path .`. It does not use
ffmpeg or any other system library.

## Supported files

| Format | Bit depths | Channels |
| --- | --- | --- |
| WAV, RF64, BW64 | 1–32-bit integer, 32- and 64-bit float | any |
| FLAC | 4–32-bit | 1–8 (the format's limit) |
| ALAC in M4A, MP4 or MOV | 16, 20, 24 and 32-bit | 1–8 (the format's limit) |

## Platforms

A file has the same hash on every platform. Byte order is always explicit, and the floating-point
steps are exact, so nothing depends on how a system rounds.

The test suite has passed on Linux on 64-bit x86, 32-bit x86 (with x87 floating point), 32-bit ARM
and big-endian 64-bit PowerPC. Hashes were also checked for big-endian 32-bit PowerPC and s390x.
Windows and macOS should work, but are untested. Files over 4 GB work on 32-bit systems too.

## What counts as the same audio

Two files have the same hash when they have the same sample rate, channel count, length, and
sample values in the same channel order.

- **Bit depth is not compared.** Samples are compared as fractions of full scale, so 16-bit audio
  stored as 24-bit, 32-bit or float hashes the same as the original. Use `-v` to see the depth.
- **Tags, cover art and speaker layout labels are ignored.**
- **Nothing is trimmed.** One extra sample of silence is a different hash. MP4 edit lists, which
  tell a player to skip part of the audio, are not applied.

Damaged or truncated files are errors, never a hash of the readable part. FLAC carries checksums,
so any damage to its audio is caught. WAV and ALAC don't, so a flipped bit there usually shows up
as a different hash. A fragmented MP4 cut off exactly between fragments can't be detected.

### Channel order

WAV and FLAC channels are hashed in the order they are stored. ALAC stores channels in an order of
its own, so they are first put in WAV order:

| Channels | Order |
| --- | --- |
| 1–2 | as stored |
| 3 | L R C |
| 4 | L R C Cs |
| 5 | L R C Ls Rs |
| 6 | L R C LFE Ls Rs |
| 7 | L R C LFE Ls Rs Cs |
| 8 | L R C LFE Ls Rs Lc Rc |

This is what ffmpeg does too. ALAC has only these layouts, so ffmpeg changes audio that has a
different one: it reorders 6.1 with side surrounds, and mixes 7.1 with side surrounds down to 7
channels. Those hashes differ because the audio does.

## Hash format

### Lossless audio

A hash reads `ah1:xxh3-128:<32 hex digits>`. `ah1` is the version of the canonical form below, and
`xxh3-128` is the algorithm. Hashes are comparable only if both match. XXH3 is not a cryptographic
hash: it detects accidental differences, not deliberate forgery.

The hash is XXH3-128 with seed 0, in its canonical big-endian hex form, over these bytes. All
numbers are little-endian.

1. The 11 ASCII bytes `audiohash1\n`
2. Channel count, as a u32
3. Sample rate in Hz, as a u32
4. Every sample, interleaved, as an IEEE 754 binary64
5. Number of samples per channel, as a u64

An integer sample of *n* bits is divided by 2^(*n*−1), giving −1.0 up to just below 1.0. Unsigned
8-bit WAV samples have 128 subtracted first. This is exact for every supported depth. Float samples
are used as they are, except that −0.0 becomes 0.0 and NaN is an error.

### Lossy audio

A hash of compressed audio reads `ah1-mp3:xxh3-128:<32 hex digits>` or `ah1-aac:…`. It is XXH3-128 as
above, over these bytes:

1. The ASCII bytes `audiohash1-mp3\n` or `audiohash1-aac\n`
2. For AAC, four u32 from the decoder configuration: the audio object type, the sample rate in Hz, the
   channel configuration, and the samples per packet (1024 or 960). With SBR, these are the values of
   the core codec.
3. Every packet, as its length in bytes in a u32 and then its bytes. For MP3 a packet is a whole
   frame including its header, leaving out an initial Xing, Info or VBRI frame.
4. Number of packets, as a u64

## License

Licensed under either the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option.

Programs built from this include [Symphonia](https://github.com/pdeljanov/Symphonia), which is under
the Mozilla Public License 2.0.
