use crate::{
    clock::Clock,
    mp4::{AUDIO_RATE, Movie, VIDEO_RATE},
};
use anyhow::{Context, Result, ensure};
use h264_reader::{nal::sps::SeqParameterSet, rbsp};
use std::{
    collections::VecDeque,
    fs::File,
    time::{Duration, Instant},
};
use webrtc::{
    media::io::sample_builder::SampleBuilder,
    rtcp::sender_report::SenderReport,
    rtp::{codecs::h264::H264Packet, packet::Packet},
};

#[derive(Default)]
struct Headers {
    sps: Vec<u8>,
    pps: Vec<u8>,
}

impl Headers {
    // AVC samples contain a big-endian length before each NAL unit.
    fn scan(&mut self, mut data: &[u8]) -> Result<bool> {
        let mut key = false;
        while !data.is_empty() {
            ensure!(data.len() >= 4, "truncated NAL length");
            let size = u32::from_be_bytes(data[..4].try_into()?) as usize;
            data = &data[4..];
            ensure!(size > 0 && size <= data.len(), "invalid NAL size");
            match data[0] & 31 {
                5 => key = true,
                7 => self.sps = data[..size].to_vec(),
                8 => self.pps = data[..size].to_vec(),
                _ => {}
            }
            data = &data[size..];
        }
        Ok(key)
    }

    fn open(&self, file: File) -> Result<Movie> {
        let bits = rbsp::decode_nal(&self.sps)?;
        let (w, h) = SeqParameterSet::from_bits(rbsp::BitReader::new(bits.as_ref()))
            .and_then(|s| s.pixel_dimensions())
            .map_err(|e| anyhow::anyhow!("invalid SPS: {e:?}"))?;
        Movie::create(file, &self.sps, &self.pps, (w.try_into()?, h.try_into()?))
    }
}

/// What a Live View track delivers, with the time it arrived.
pub enum Media {
    Video(Packet, Instant),
    Audio(Packet, Instant),
    VideoReport(SenderReport),
    AudioReport(SenderReport),
    /// The camera closed the video track.
    End,
}

pub struct Clip {
    file: Option<File>,
    started: Instant,
    frames: SampleBuilder<H264Packet>,
    headers: Headers,
    movie: Option<Movie>,
    video: Clock,
    audio: Clock,
    preroll: VecDeque<(i64, Packet)>,
    broken: bool,
    /// Kept for pictures, evenly spread over the clip.
    keyframes: Option<Vec<Vec<u8>>>,
    skip: usize,
    seen: usize,
}

impl Clip {
    pub fn new(file: File, pictures: bool) -> Self {
        let mut codec = H264Packet::default();
        codec.is_avc = true;
        Self {
            file: Some(file),
            started: Instant::now(),
            // Ring keyframes can span hundreds of packets.
            frames: SampleBuilder::new(2048, codec, VIDEO_RATE)
                .with_max_time_delay(Duration::from_secs(1)),
            headers: Headers::default(),
            movie: None,
            video: Clock::new(VIDEO_RATE),
            audio: Clock::new(AUDIO_RATE),
            preroll: VecDeque::new(),
            broken: true,
            keyframes: pictures.then(Vec::new),
            skip: 1,
            seen: 0,
        }
    }

    /// Adds what arrived and returns whether it completed a frame.
    pub fn push(&mut self, media: Media) -> Result<bool> {
        match media {
            Media::Video(packet, at) => return self.push_video(packet, at),
            Media::Audio(packet, at) => self.push_audio(packet, at)?,
            Media::VideoReport(r) => self.video.reported(r.rtp_time, r.ntp_time),
            Media::AudioReport(r) => self.audio.reported(r.rtp_time, r.ntp_time),
            Media::End => {}
        }
        Ok(false)
    }

    fn push_video(&mut self, packet: Packet, at: Instant) -> Result<bool> {
        let seconds = (at - self.started).as_secs_f64();
        self.video.arrived(packet.header.timestamp, seconds);
        self.frames.push(packet);
        let mut wrote = false;
        while let Some(frame) = self.frames.pop() {
            let key = self.headers.scan(&frame.data)?;
            if frame.prev_dropped_packets > frame.prev_padding_packets {
                self.broken = true;
            }
            if key {
                self.broken = false;
            }
            if self.movie.is_none() {
                if !key || self.headers.sps.len() < 4 || self.headers.pps.is_empty() {
                    continue;
                }
                let file = self.file.take().context("the clip failed to open")?;
                let mut movie = self.headers.open(file)?;
                for (time, packet) in self.preroll.drain(..) {
                    movie.audio(time, &packet.payload)?;
                }
                self.movie = Some(movie);
            }
            // SampleBuilder's own durations are zero where sequence numbers wrap.
            let time = self.video.time(frame.packet_timestamp);
            self.movie.as_mut().unwrap().video(time, key, &frame.data)?;
            if key {
                self.keep(&frame.data);
            }
            wrote = true;
        }
        Ok(wrote)
    }

    fn push_audio(&mut self, packet: Packet, at: Instant) -> Result<()> {
        if packet.payload.is_empty() {
            return Ok(());
        }
        let seconds = (at - self.started).as_secs_f64();
        let time = self.audio.arrived(packet.header.timestamp, seconds);
        if let Some(movie) = &mut self.movie {
            return movie.audio(time, &packet.payload);
        }
        // A keyframe takes a while to arrive, and its sound comes with it.
        self.preroll.push_back((time, packet));
        if self.preroll.len() > 250 {
            self.preroll.pop_front();
        }
        Ok(())
    }

    fn keep(&mut self, keyframe: &[u8]) {
        let Some(kept) = &mut self.keyframes else {
            return;
        };
        if self.seen.is_multiple_of(self.skip) {
            kept.push(keyframe.to_vec());
        }
        self.seen += 1;
        // Long clips keep every second one, then every fourth, and so on.
        if kept.len() > 16 {
            let mut n = 0;
            kept.retain(|_| {
                n += 1;
                n % 2 == 1
            });
            self.skip *= 2;
        }
    }

    /// The parameter sets and up to `count` keyframes from start to end.
    pub fn stills(&self, count: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
        let headers = [&self.headers.sps, &self.headers.pps]
            .map(|h| [&(h.len() as u32).to_be_bytes(), h.as_slice()].concat())
            .concat();
        let kept = self.keyframes.as_deref().unwrap_or_default();
        let count = count.min(kept.len());
        let stills = (0..count)
            .map(|i| kept[i * (kept.len() - 1) / (count - 1).max(1)].clone())
            .collect();
        (headers, stills)
    }

    /// The picture stays wrong until the next keyframe.
    pub fn needs_keyframe(&self) -> bool {
        self.broken
    }

    pub fn started(&self) -> bool {
        self.movie.is_some()
    }

    pub fn finish(self) -> Result<()> {
        let movie = self.movie.context("no video")?;
        movie.finish(&self.video, &self.audio)
    }
}

#[test]
fn keyframes_and_invalid_lengths() {
    let mut h = Headers::default();
    assert!(h.scan(&[0, 0, 0, 1, 7, 0, 0, 0, 1, 5]).unwrap());
    assert!(!h.scan(&[0, 0, 0, 1, 1]).unwrap());
    assert!(h.scan(&[0, 0, 0, 2, 1]).is_err());
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use webrtc::rtp::header::Header;

    /// A file that is gone once it is closed.
    fn scratch(name: &str) -> File {
        let path = std::env::temp_dir().join(format!("ring-{name}-{}", std::process::id()));
        let file = File::create(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        file
    }

    /// The footage's NAL units. It starts with both parameter sets.
    pub fn nals() -> Vec<&'static [u8]> {
        let data: &[u8] = include_bytes!("../tests/camera.h264");
        let starts: Vec<_> = (0..data.len() - 3)
            .filter(|&i| data[i..i + 3] == [0, 0, 1])
            .chain([data.len()])
            .collect();
        let nal = |s: &[usize]| {
            let nal = &data[s[0] + 3..s[1]];
            // The start code after it may have a fourth byte.
            nal.strip_suffix(&[0]).unwrap_or(nal)
        };
        starts.windows(2).map(nal).collect()
    }

    fn packet(sequence_number: u16, timestamp: u32, nal: &[u8]) -> Packet {
        let header = Header {
            version: 2,
            marker: matches!(nal[0] & 31, 1 | 5),
            sequence_number,
            timestamp,
            ..Default::default()
        };
        Packet {
            header,
            payload: nal.to_vec().into(),
        }
    }

    #[test]
    fn keeps_sound_when_timestamps_wrap_before_the_keyframe() {
        let mut clip = Clip::new(scratch("epoch"), false);
        let footage = nals();
        let nals: [&[u8]; 6] = [
            &[0x41, 1, 1, 1],
            footage[0],
            footage[1],
            &[0x65, 1, 1, 1],
            &[0x41, 2, 1, 1],
            &[0x41, 3, 1, 1],
        ];
        let times = [0u32.wrapping_sub(3000), 3000, 3000, 3000, 9000, 15000];
        for (i, (nal, time)) in nals.into_iter().zip(times).enumerate() {
            let video = Media::Video(packet(i as u16, time, nal), Instant::now());
            clip.push(video).unwrap();
        }
        let frames = clip.movie.as_ref().unwrap().times();
        assert_eq!(frames, [(1 << 32) + 3000, (1 << 32) + 9000]);
    }

    #[test]
    fn a_lone_keyframe_is_a_clip() {
        let (mut clip, _) = play("lone", 0, 1..60);
        // The next packet completes the keyframe, which took the first four.
        let next = packet(4, 6000, &[0x41, 1, 1, 1]);
        clip.push(Media::Video(next, Instant::now())).unwrap();
        assert_eq!(clip.movie.as_ref().unwrap().times(), [0]);
        clip.finish().unwrap();
    }

    /// Pushes four seconds of video, one packet per NAL unit, less `lost` frames.
    fn play(name: &str, sequence: u16, lost: std::ops::Range<u32>) -> (Clip, Vec<bool>) {
        let mut clip = Clip::new(scratch(name), true);
        let (mut frame, mut broken) = (0, vec![]);
        for (sent, nal) in nals().into_iter().enumerate() {
            let marker = matches!(nal[0] & 31, 1 | 5);
            let packet = packet(sequence.wrapping_add(sent as u16), frame * 6000, nal);
            if !lost.contains(&frame) {
                clip.push(Media::Video(packet, Instant::now())).unwrap();
            }
            if marker {
                broken.push(clip.needs_keyframe());
                frame += 1;
            }
        }
        (clip, broken)
    }

    #[test]
    fn keeps_every_frame_where_sequence_numbers_wrap() {
        let (clip, broken) = play("wrap", u16::MAX - 20, 0..0);
        // The last frame waits for the packet after it.
        assert_eq!(clip.movie.unwrap().times().len(), 59);
        assert!(broken[1..].iter().all(|b| !b));
    }

    #[test]
    fn wants_a_keyframe_after_loss_until_one_arrives() {
        let (clip, broken) = play("loss", 7, 10..12);
        assert_eq!(clip.movie.unwrap().times().len(), 57);
        let first = broken.iter().skip(1).position(|b| *b).unwrap() + 1;
        assert!((12..30).contains(&first), "noticed at {first}");
        assert!(broken[32..].iter().all(|b| !b));
    }

    #[test]
    fn stills_span_a_long_clip() {
        let mut clip = Clip::new(scratch("stills"), true);
        (0..100).for_each(|n| clip.keep(&[n]));
        let (_, stills) = clip.stills(3);
        assert_eq!(stills.len(), 3);
        assert!(stills[0] == [0] && (40..60).contains(&stills[1][0]) && stills[2][0] > 85);
        assert!(clip.keyframes.unwrap().len() <= 16);
    }
}
