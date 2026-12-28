//! Reads the audio track of MP4 files (.m4a, .mp4, .mov) with Symphonia.

use anyhow::{Context, Result, ensure};
use std::fs::File;
use symphonia::core::{
    codecs::{CodecParameters, audio::AudioCodecId},
    formats::{FormatOptions, FormatReader, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
};

pub struct Track {
    reader: Box<dyn FormatReader>,
    id: u32,
    pub codec: AudioCodecId,
    /// The decoder's configuration.
    pub config: Box<[u8]>,
    /// Lengths according to the track and to its packets so far, in the track's unit of time.
    expected: Option<u64>,
    duration: u64,
}

impl Track {
    pub fn open(file: File) -> Result<Self> {
        let stream = MediaSourceStream::new(Box::new(file), Default::default());
        let reader = symphonia::default::get_probe()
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
        let (id, expected) = (track.id, track.num_frames);
        drop(audio_tracks);
        Ok(Self {
            reader,
            id,
            codec: params.codec,
            config: params.extra_data.unwrap_or_default(),
            expected,
            duration: 0,
        })
    }

    /// Returns the next packet, or `None` at the end.
    pub fn next_packet(&mut self) -> Result<Option<Box<[u8]>>> {
        while let Some(packet) = self
            .reader
            .next_packet()
            .context("MP4 is damaged or truncated")?
        {
            if packet.track_id == self.id {
                self.duration += packet.dur.get();
                return Ok(Some(packet.data));
            }
        }
        // This compares the packets' stated lengths, not the decoded ones: a valid file can state a
        // full-length last packet that decodes to fewer samples.
        ensure!(
            self.expected.is_none_or(|e| self.duration >= e),
            "MP4 is truncated"
        );
        Ok(None)
    }
}
