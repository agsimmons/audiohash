//! The compressed audio of AAC in MP4.

use crate::{Audio, bits::Bits, canon::PacketHasher, mp4::Track};
use anyhow::{Result, bail, ensure};

pub fn hash(mut track: Track) -> Result<Audio> {
    let config = Config::parse(&track.config)?;
    let mut hasher = PacketHasher::new("aac");
    // Without these a packet can't be decoded. They are in the MP4, not in the packets.
    for field in [
        config.object_type,
        config.sample_rate,
        config.channel_layout,
        config.packet_len,
    ] {
        hasher.push_header(field);
    }
    while let Some(packet) = track.next_packet()? {
        hasher.push(&packet)?;
    }
    Audio::from_packets(hasher, "AAC", config.sample_rate, config.channels()?)
}

/// The part of the decoder's configuration that every decoder needs.
///
/// Files with SBR ("HE-AAC") can say so here, in several ways, or leave it to the decoder to notice
/// in the packets. That makes no difference to the audio, so it is left out.
struct Config {
    object_type: u32,
    sample_rate: u32,
    /// A code for the number of channels and their layout.
    channel_layout: u32,
    /// Samples per channel in a packet.
    packet_len: u32,
}

impl Config {
    fn parse(data: &[u8]) -> Result<Self> {
        const SBR: u32 = 5;
        const PARAMETRIC_STEREO: u32 = 29;

        let mut r = Bits::new(data);
        let mut object_type = read_object_type(&mut r);
        let sample_rate = read_sample_rate(&mut r)?;
        let channel_layout = r.bits(4) as u32;
        if matches!(object_type, SBR | PARAMETRIC_STEREO) {
            read_sample_rate(&mut r)?;
            object_type = read_object_type(&mut r);
        }
        ensure!(
            (1..=4).contains(&object_type),
            "unsupported AAC type {object_type}"
        );
        let packet_len = if r.bits(1) == 1 { 960 } else { 1024 };
        ensure!(!r.overrun(), "AAC configuration is too short");
        let config = Self {
            object_type,
            sample_rate,
            channel_layout,
            packet_len,
        };
        config.channels()?;
        Ok(config)
    }

    /// The number of coded channels. Parametric stereo makes two out of one when it is decoded.
    fn channels(&self) -> Result<u32> {
        Ok(match self.channel_layout {
            n @ 1..=6 => n,
            7 | 12 | 14 => 8,
            11 => 7,
            n => bail!("unsupported AAC channel layout {n}"),
        })
    }
}

fn read_object_type(r: &mut Bits) -> u32 {
    match r.bits(5) as u32 {
        31 => 32 + r.bits(6) as u32,
        n => n,
    }
}

fn read_sample_rate(r: &mut Bits) -> Result<u32> {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    Ok(match r.bits(4) as usize {
        15 => r.bits(24) as u32,
        n if n < RATES.len() => RATES[n],
        _ => bail!("reserved AAC sample rate"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(data: &[u8]) -> (u32, u32, u32, u32) {
        let c = Config::parse(data).unwrap();
        (c.object_type, c.sample_rate, c.channel_layout, c.packet_len)
    }

    #[test]
    fn ignores_how_sbr_is_signaled() {
        // 24 kHz stereo LC: plain, with SBR declared after the configuration, and before it
        let expected = (2, 24000, 2, 1024);
        assert_eq!(parse(&[0x13, 0x10]), expected);
        assert_eq!(parse(&[0x13, 0x10, 0x56, 0xe5, 0x98]), expected);
        assert_eq!(parse(&[0x2b, 0x11, 0x88, 0x00]), expected);
    }

    #[test]
    fn refuses_what_it_cannot_describe() {
        assert!(Config::parse(&[]).is_err());
        assert!(Config::parse(&[0x12]).is_err());
        // Channels defined by a program config element
        assert!(Config::parse(&[0x12, 0x00]).is_err());
    }
}
