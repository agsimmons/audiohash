//! ALAC in MP4 (.m4a, .mp4, .mov). Symphonia reads the MP4, and the decoder here does the rest.

use crate::{
    Audio,
    bits::Bits,
    canon::{AudioHasher, interleave},
};
use anyhow::{Context, Result, bail, ensure};
use std::{fmt, fs::File, thread};
use symphonia::core::{
    codecs::{CodecParameters, audio::well_known::CODEC_ID_ALAC},
    formats::{FormatOptions, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
};

/// The error for an MP4 with another audio codec, most often AAC.
#[doc(hidden)]
#[derive(Debug)]
pub struct NotAlac;

impl fmt::Display for NotAlac {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("the audio in this MP4 is not ALAC")
    }
}

impl std::error::Error for NotAlac {}

/// Decodes on `threads` threads.
pub fn hash(file: File, threads: usize) -> Result<Audio> {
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
    ensure!(params.codec == CODEC_ID_ALAC, NotAlac);
    let id = track.id;
    let expected = track.num_frames;

    let config = Config::parse(&params.extra_data.unwrap_or_default())?;
    let channels = u32::from(config.channels);
    let mut hasher = AudioHasher::new(config.sample_rate, channels)?;
    let mut workers: Vec<_> = (0..threads).map(|_| Worker::new(&config)).collect();
    let mut frames = 0;
    let mut duration = 0;
    // Packets don't depend on each other, so each worker decodes a run of them. Hashing is quick,
    // and has to be in order, so it happens here in between.
    let mut at_end = false;
    while !at_end {
        for worker in &mut workers {
            worker.packets.clear();
            worker.samples.clear();
            while !at_end && worker.packets.len() < PACKETS_PER_RUN {
                match reader
                    .next_packet()
                    .context("MP4 is damaged or truncated")?
                {
                    Some(packet) if packet.track_id == id => {
                        duration += packet.dur.get();
                        worker.packets.push(packet.data);
                    }
                    Some(_) => {}
                    None => at_end = true,
                }
            }
        }
        thread::scope(|scope| {
            let (first, others) = workers.split_first_mut().expect("at least one thread");
            for worker in others.iter_mut().filter(|w| !w.packets.is_empty()) {
                scope.spawn(|| worker.run());
            }
            first.run();
        });
        for worker in &mut workers {
            let len = worker.samples.len() / channels as usize;
            hasher.push_ints(&worker.samples, 32);
            frames += len as u64;
            std::mem::replace(&mut worker.result, Ok(()))
                .with_context(|| format!("ALAC is damaged after sample {frames}"))?;
        }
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
        format!("{}-bit int", config.bits),
        config.sample_rate,
        channels,
    )
}

/// Enough to make starting a thread worthwhile. Packets are usually 4096 samples long.
const PACKETS_PER_RUN: usize = 32;

/// Decodes a run of packets.
struct Worker<'a> {
    decoder: Decoder<'a>,
    packets: Vec<Box<[u8]>>,
    /// The interleaved samples of all packets before the first damaged one.
    samples: Vec<i32>,
    result: Result<()>,
}

impl<'a> Worker<'a> {
    fn new(config: &'a Config) -> Self {
        Self {
            decoder: Decoder::new(config),
            packets: Vec::new(),
            samples: Vec::new(),
            result: Ok(()),
        }
    }

    fn run(&mut self) {
        self.result = self.packets.iter().try_for_each(|packet| {
            let len = self.decoder.packet(packet)?;
            let planes: Vec<&[i32]> = self.decoder.planes.iter().map(|p| &p[..len]).collect();
            interleave(&planes, &mut self.samples);
            Ok(())
        });
    }
}

/// ALAC's decoder configuration, or "magic cookie".
struct Config {
    /// Samples per channel in a packet, unless the packet says it has fewer.
    frame_len: usize,
    bits: u32,
    /// Tuning of the adaptive Rice code.
    rice_factor: u32,
    rice_start: u32,
    rice_limit: u32,
    channels: u8,
    sample_rate: u32,
}

impl Config {
    fn parse(data: &[u8]) -> Result<Self> {
        // The configuration may follow atom headers, and may be followed by a channel layout. ALAC
        // has one layout for each number of channels, so that adds nothing.
        let mut data = data;
        while data.len() > 24 && matches!(&data[4..8], b"frma" | b"alac") {
            data = &data[12..];
        }
        ensure!(data.len() >= 24, "ALAC configuration is too short");
        let config = Self {
            frame_len: u32::from_be_bytes(data[..4].try_into()?) as usize,
            bits: data[5].into(),
            rice_factor: data[6].into(),
            rice_start: data[7].into(),
            rice_limit: data[8].into(),
            channels: data[9],
            sample_rate: u32::from_be_bytes(data[20..24].try_into()?),
        };
        ensure!(data[4] == 0, "unsupported ALAC version");
        ensure!(
            matches!(config.bits, 16 | 20 | 24 | 32),
            "ALAC has an invalid bit depth"
        );
        // Encoders use 4096. The limit keeps damaged files from taking up a lot of memory.
        ensure!(
            (1..=1 << 16).contains(&config.frame_len),
            "ALAC has an invalid packet length"
        );
        ensure!(
            (1..=8).contains(&config.channels),
            "ALAC does not support {} channels",
            config.channels
        );
        Ok(config)
    }
}

/// For each channel in the order ALAC stores them, its index in WAV order.
fn wav_order(channels: u8) -> &'static [usize] {
    match channels {
        1 => &[0],
        2 => &[0, 1],
        // C L R
        3 => &[2, 0, 1],
        // C L R Cs
        4 => &[2, 0, 1, 3],
        // C L R Ls Rs
        5 => &[2, 0, 1, 3, 4],
        // C L R Ls Rs LFE
        6 => &[2, 0, 1, 4, 5, 3],
        // C L R Ls Rs Cs LFE
        7 => &[2, 0, 1, 4, 5, 6, 3],
        // C Lc Rc L R Ls Rs LFE
        _ => &[2, 6, 7, 0, 1, 4, 5, 3],
    }
}

struct Decoder<'a> {
    config: &'a Config,
    /// The samples of the last packet, by channel in WAV order. They are scaled up to 32 bits.
    planes: Vec<Vec<i32>>,
}

impl<'a> Decoder<'a> {
    fn new(config: &'a Config) -> Self {
        Self {
            config,
            planes: vec![vec![0; config.frame_len]; config.channels.into()],
        }
    }

    /// Decodes a packet into `planes`, returning its length in samples per channel.
    fn packet(&mut self, data: &[u8]) -> Result<usize> {
        const MONO: u64 = 0;
        const PAIR: u64 = 1;
        const LFE: u64 = 3;
        const DATA: u64 = 4;
        const FILL: u64 = 6;
        const END: u64 = 7;

        let mut r = Bits::new(data);
        let mut order = wav_order(self.config.channels);
        let mut packet_len = None;
        while !order.is_empty() {
            let element = r.bits(3);
            let len = match (element, order) {
                (MONO | LFE, [a, rest @ ..]) => {
                    order = rest;
                    decode_element(&mut r, self.config, [&mut self.planes[*a]])?
                }
                (PAIR, [a, b, rest @ ..]) => {
                    order = rest;
                    let planes = self.planes.get_disjoint_mut([*a, *b])?;
                    decode_element(&mut r, self.config, planes.map(Vec::as_mut_slice))?
                }
                (DATA, _) => {
                    r.bits(4);
                    let align = r.bits(1) == 1;
                    let mut count = r.bits(8);
                    if count == 255 {
                        count += r.bits(8);
                    }
                    if align {
                        r.align();
                    }
                    r.skip(count * 8);
                    ensure!(!r.overrun(), "unexpected end of packet");
                    continue;
                }
                (FILL, _) => {
                    let mut count = r.bits(4);
                    if count == 15 {
                        count = 14 + r.bits(8);
                    }
                    r.skip(count * 8);
                    ensure!(!r.overrun(), "unexpected end of packet");
                    continue;
                }
                (END, _) => bail!("packet is missing channels"),
                _ => bail!("unsupported packet element"),
            };
            ensure!(!r.overrun(), "unexpected end of packet");
            ensure!(
                packet_len.is_none_or(|l| l == len),
                "channels differ in length"
            );
            packet_len = Some(len);
        }
        packet_len.context("empty packet")
    }
}

/// How one channel is predicted. The first coefficient applies to the most recent sample.
struct Predictor {
    mode: u32,
    shift: u32,
    rice_factor: u32,
    order: usize,
    coefficients: [i32; 31],
}

impl Predictor {
    fn read(r: &mut Bits, config: &Config) -> Self {
        let mut predictor = Self {
            mode: r.bits(4) as u32,
            shift: r.bits(4) as u32,
            rice_factor: r.bits(3) as u32 * config.rice_factor / 4,
            order: r.bits(5) as usize,
            coefficients: [0; 31],
        };
        for c in &mut predictor.coefficients[..predictor.order] {
            *c = r.signed(16) as i32;
        }
        predictor
    }
}

/// Decodes the one or two channels of an element, returning their length.
fn decode_element<const N: usize>(
    r: &mut Bits,
    config: &Config,
    mut out: [&mut [i32]; N],
) -> Result<usize> {
    r.bits(4);
    ensure!(r.bits(12) == 0, "reserved header bits are set");
    let has_len = r.bits(1) == 1;
    // Low bits that are stored as they are, next to the compressed high bits.
    let low_bits = r.bits(2) as u32 * 8;
    let uncompressed = r.bits(1) == 1;
    ensure!(
        low_bits < 24 && low_bits < config.bits,
        "invalid number of uncompressed bits"
    );
    let len = if has_len {
        r.bits(32) as usize
    } else {
        config.frame_len
    };
    ensure!(len <= config.frame_len, "packet is too long");

    let scale = 32 - config.bits;
    if uncompressed {
        for i in 0..len {
            for channel in &mut out {
                channel[i] = (r.signed(config.bits) as i32) << scale;
            }
        }
        return Ok(len);
    }

    // The side channel takes an extra bit.
    let bits = config.bits - low_bits + N as u32 - 1;
    ensure!(bits <= 32, "compressed samples are too wide");
    let mix_shift = r.bits(8) as u32;
    let mix_weight = r.signed(8) as i32;
    ensure!(
        mix_weight == 0 || (N == 2 && mix_shift < 32),
        "invalid stereo parameters"
    );
    let mut predictors = [(); N].map(|_| Predictor::read(r, config));
    let mut low = r.clone();
    r.skip(u64::from(low_bits) * (len * N) as u64);

    for (channel, predictor) in out.iter_mut().zip(&mut predictors) {
        ensure!(matches!(predictor.mode, 0 | 15), "reserved prediction mode");
        let channel = &mut channel[..len];
        read_residual(r, config, predictor.rice_factor, bits, channel);
        ensure!(!r.overrun(), "unexpected end of packet");
        predict(predictor, bits, channel);
    }
    if mix_weight != 0
        && let [a, b] = &mut out[..]
    {
        for (a, b) in a[..len].iter_mut().zip(&mut b[..len]) {
            let right = a.wrapping_sub(b.wrapping_mul(mix_weight) >> mix_shift);
            *a = right.wrapping_add(*b);
            *b = right;
        }
    }
    if low_bits > 0 {
        for i in 0..len {
            for channel in &mut out {
                channel[i] = channel[i] << low_bits | low.bits(low_bits) as i32;
            }
        }
    }
    for channel in &mut out {
        channel[..len].iter_mut().for_each(|s| *s <<= scale);
    }
    Ok(len)
}

/// Reads residuals in an adaptive Rice code, whose parameter follows the average of the values
/// before.
fn read_residual(r: &mut Bits, config: &Config, factor: u32, bits: u32, out: &mut [i32]) {
    // A local copy lets the compiler keep the reader in registers.
    let mut local = r.clone();
    let mut average = config.rice_start;
    // Set after a run of zeros, which is known not to be followed by another zero.
    let mut nonzero = 0;
    let mut i = 0;
    while i < out.len() {
        let param = (31 - ((average >> 9) + 3).leading_zeros()).min(config.rice_limit);
        let folded = read_rice(&mut local, param, bits).wrapping_add(nonzero);
        nonzero = 0;
        out[i] = (folded >> 1) as i32 ^ -((folded & 1) as i32);
        i += 1;
        average = if folded > 0xffff {
            0xffff
        } else {
            average
                .wrapping_add(factor.wrapping_mul(folded))
                .wrapping_sub(factor.wrapping_mul(average) >> 9)
        };
        // Quiet audio has a code for runs of zeros.
        if average < 128 && i < out.len() {
            let param = average.leading_zeros() - 24 + ((average + 16) >> 6);
            let zeros = read_rice(&mut local, param.min(config.rice_limit), 16);
            let end = out.len().min(i + zeros as usize);
            out[i..end].fill(0);
            i = end;
            nonzero = u32::from(zeros < 0xffff);
            average = 0;
        }
    }
    *r = local;
}

/// Reads one value. Values too large for the Rice code are stored in `bits` bits.
#[inline(always)]
fn read_rice(r: &mut Bits, param: u32, bits: u32) -> u32 {
    let quotient = r.ones(9);
    if quotient == 9 {
        return r.bits(bits) as u32;
    }
    if param <= 1 {
        return quotient * param;
    }
    // The divisor is 2^param - 1, so there is one remainder fewer than `param` bits can hold. The
    // first two bit patterns, 0 and 1, both mean 0, and take one bit less.
    let base = (quotient << param) - quotient;
    base + r.remainder(param)
}

/// Replaces residuals with samples.
fn predict(predictor: &mut Predictor, bits: u32, out: &mut [i32]) {
    let unused = 32 - bits;
    let (order, shift) = (predictor.order, predictor.shift);
    let coefficients = &mut predictor.coefficients[..order];
    coefficients.reverse();
    if predictor.mode == 15 {
        accumulate(out, unused);
    }
    // The common orders are spelled out to compile a version for each, with its loops unrolled.
    match order {
        0 => {}
        31 => accumulate(out, unused),
        4 => predict_adaptively(&mut coefficients[..4], shift, unused, out),
        5 => predict_adaptively(&mut coefficients[..5], shift, unused, out),
        6 => predict_adaptively(&mut coefficients[..6], shift, unused, out),
        8 => predict_adaptively(&mut coefficients[..8], shift, unused, out),
        _ => predict_adaptively(coefficients, shift, unused, out),
    }
}

/// Wraps a sample around to the width it was coded in.
#[inline(always)]
fn wrap(sample: i32, unused_bits: u32) -> i32 {
    sample << unused_bits >> unused_bits
}

/// Predicts each sample to equal the one before.
fn accumulate(out: &mut [i32], unused: u32) {
    let mut last = 0;
    for s in out {
        last = wrap(s.wrapping_add(last), unused);
        *s = last;
    }
}

/// Predicts samples from the ones before, adjusting the coefficients after each to reduce its
/// residual. The last coefficient applies to the most recent sample. The arithmetic wraps, because
/// damaged files can overflow it.
#[inline(always)]
fn predict_adaptively(coefficients: &mut [i32], shift: u32, unused: u32, out: &mut [i32]) {
    let order = coefficients.len();
    let warm_up = out.len().min(order + 1);
    accumulate(&mut out[..warm_up], unused);

    for i in order + 1..out.len() {
        let (past, rest) = out[i - order - 1..].split_at_mut(order + 1);
        // Samples are predicted relative to the oldest one.
        let (base, past) = (past[0], &past[1..]);
        let residual = rest[0];

        let sum = coefficients.iter().zip(past).fold(0i32, |sum, (c, s)| {
            sum.wrapping_add(c.wrapping_mul(s.wrapping_sub(base)))
        });
        let prediction = sum.wrapping_add(1 << shift >> 1) >> shift;
        rest[0] = wrap(residual.wrapping_add(base).wrapping_add(prediction), unused);

        // Nudge the coefficients, from the oldest sample on, until that would have made up for the
        // residual. Where that happens is unpredictable, so stopping there with a branch would take
        // several times as long as going through all of them.
        let direction = residual.signum();
        // Shifting rounds down, so for a negative residual the size of each change rounds up.
        let rounding = if residual < 0 { (1 << shift) - 1 } else { 0 };
        let mut left = i64::from(residual.unsigned_abs());
        for (j, (c, s)) in coefficients.iter_mut().zip(past).enumerate() {
            let active = i32::from(left > 0);
            let difference = base.wrapping_sub(*s);
            *c = c.wrapping_sub(difference.signum() * direction * active);
            let change = (i64::from(difference.unsigned_abs()) + rounding) >> shift;
            left -= change * (j as i64 + 1);
        }
    }
}
