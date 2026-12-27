//! ALAC in MP4 (.m4a, .mp4, .mov), decoded with Symphonia.

use crate::{Audio, canon::AudioHasher};
use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use symphonia::core::{
    audio::{Audio as _, GenericAudioBufferRef},
    codecs::{
        CodecParameters,
        audio::{AudioDecoderOptions, well_known::CODEC_ID_ALAC},
    },
    formats::{FormatOptions, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
};

/// For each channel in WAV order, the index at which Symphonia puts it.
///
/// ALAC has one fixed channel layout per channel count, stored in an order of its own. Up to 6
/// channels Symphonia sorts them the way WAV does. For 7 and 8 it takes the surrounds to be side
/// speakers, where ffmpeg and the matching WAV layouts (masks 0x13f and 0xff) take them to be back
/// speakers, which sort earlier.
fn wav_order(channels: usize) -> Result<&'static [usize]> {
    Ok(match channels {
        1..=6 => &[0, 1, 2, 3, 4, 5][..channels],
        // L R C LFE Ls Rs Cs
        7 => &[0, 1, 2, 3, 5, 6, 4],
        // L R C LFE Ls Rs Lc Rc
        8 => &[0, 1, 2, 3, 6, 7, 4, 5],
        n => bail!("ALAC does not support {n} channels"),
    })
}

pub fn hash(file: File) -> Result<Audio> {
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut reader = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .context("cannot read MP4")?;

    let mut audio_tracks = reader
        .tracks()
        .iter()
        .filter_map(|t| match &t.codec_params {
            Some(CodecParameters::Audio(params)) => Some((t, params.clone())),
            _ => None,
        });
    let (track, params) = audio_tracks.next().context("MP4 has no audio track")?;
    ensure!(
        audio_tracks.next().is_none(),
        "MP4 has several audio tracks, so which to hash is unclear"
    );
    ensure!(
        params.codec == CODEC_ID_ALAC,
        "the audio in this MP4 is not ALAC"
    );
    let id = track.id;
    let expected = track.num_frames;

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .context("cannot decode ALAC")?;
    let rate = decoder
        .codec_params()
        .sample_rate
        .context("ALAC has no sample rate")?;
    let channels = decoder
        .codec_params()
        .channels
        .as_ref()
        .map_or(0, |c| c.count());
    let order = wav_order(channels)?;
    let bits = bit_depth(&params.extra_data.unwrap_or_default());

    let mut hasher = AudioHasher::new(rate, channels as u32)?;
    let mut frames = 0;
    let mut duration = 0;
    while let Some(packet) = reader
        .next_packet()
        .context("MP4 is damaged or truncated")?
    {
        if packet.track_id != id {
            continue;
        }
        let decoded = decoder
            .decode(&packet)
            .with_context(|| format!("ALAC is damaged after sample {frames}"))?;
        let GenericAudioBufferRef::S32(buf) = decoded else {
            bail!("unexpected sample format from the ALAC decoder");
        };
        // The decoder scales every bit depth up to 32 bits.
        let planes: Vec<&[i32]> = order.iter().map(|&i| buf.plane(i).unwrap()).collect();
        for i in 0..buf.frames() {
            for plane in &planes {
                hasher.push_int(plane[i].into(), 32);
            }
        }
        frames += buf.frames() as u64;
        duration += packet.dur.get();
    }
    // Compare against the packets' stated lengths, not the decoded ones: a valid file can state a
    // full-length last packet that decodes to fewer samples.
    if let Some(expected) = expected {
        ensure!(
            duration >= expected,
            "MP4 is truncated: only {frames} samples of audio found"
        );
    }
    Audio::new(
        hasher,
        "ALAC",
        format!("{bits}-bit int"),
        rate,
        channels as u32,
    )
}

/// The bit depth from ALAC's decoder configuration, whose 24 bytes may follow atom headers.
fn bit_depth(config: &[u8]) -> u8 {
    let mut config = config;
    while config.len() > 24 && matches!(&config[4..8], b"frma" | b"alac") {
        config = &config[12..];
    }
    config.get(5).copied().unwrap_or(0)
}
