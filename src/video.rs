use crate::{
    clock::Clock,
    mp4::{AUDIO_RATE, Movie, VIDEO_RATE},
};
use anyhow::{Result, ensure};
use h264_reader::{nal::sps::SeqParameterSet, rbsp};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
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

    fn open(&self, path: &Path) -> Result<Movie> {
        let bits = rbsp::decode_nal(&self.sps)?;
        let (w, h) = SeqParameterSet::from_bits(rbsp::BitReader::new(bits.as_ref()))
            .and_then(|s| s.pixel_dimensions())
            .map_err(|e| anyhow::anyhow!("invalid SPS: {e:?}"))?;
        Movie::create(path, &self.sps, &self.pps, (w.try_into()?, h.try_into()?))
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
    path: PathBuf,
    started: Instant,
    frames: SampleBuilder<H264Packet>,
    headers: Headers,
    movie: Option<Movie>,
    video: Clock,
    audio: Clock,
    // Frame times lag behind the packets that set the clock.
    frame_times: Clock,
    preroll: VecDeque<(i64, Packet)>,
    broken: bool,
}

impl Clip {
    pub fn new(path: PathBuf) -> Self {
        let mut codec = H264Packet::default();
        codec.is_avc = true;
        Self {
            path,
            started: Instant::now(),
            // Ring keyframes can span hundreds of packets.
            frames: SampleBuilder::new(2048, codec, VIDEO_RATE)
                .with_max_time_delay(Duration::from_secs(1)),
            headers: Headers::default(),
            movie: None,
            video: Clock::new(VIDEO_RATE),
            audio: Clock::new(AUDIO_RATE),
            frame_times: Clock::new(VIDEO_RATE),
            preroll: VecDeque::new(),
            broken: true,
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
                let mut movie = self.headers.open(&self.path)?;
                for (time, packet) in self.preroll.drain(..) {
                    movie.audio(time, &packet.payload)?;
                }
                self.movie = Some(movie);
            }
            // SampleBuilder's own durations are zero where sequence numbers wrap.
            let time = self.frame_times.extend(frame.packet_timestamp);
            self.movie.as_mut().unwrap().video(time, key, &frame.data)?;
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

    /// The picture stays wrong until the next keyframe.
    pub fn needs_keyframe(&self) -> bool {
        self.broken
    }

    pub fn started(&self) -> bool {
        self.movie.is_some()
    }

    pub fn finish(self) -> Result<()> {
        let movie = self
            .movie
            .ok_or_else(|| anyhow::anyhow!("no video samples"))?;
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
mod tests {
    use super::*;
    use webrtc::rtp::header::Header;

    /// Pushes four seconds of video, one packet per NAL unit, less `lost` frames.
    fn play(name: &str, sequence: u16, lost: std::ops::Range<u32>) -> (Clip, Vec<bool>) {
        let path = std::env::temp_dir().join(format!("ring-{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut clip = Clip::new(path);
        let data: &[u8] = include_bytes!("../tests/camera.h264");
        let starts: Vec<_> = (0..data.len() - 3)
            .filter(|&i| data[i..i + 3] == [0, 0, 1])
            .chain([data.len() + 1])
            .collect();
        let (mut frame, mut broken) = (0, vec![]);
        for (sent, nal) in starts.windows(2).enumerate() {
            let nal = data[nal[0] + 3..nal[1].min(data.len())].trim_ascii_end();
            let nal = nal.strip_suffix(&[0]).unwrap_or(nal);
            let marker = matches!(nal[0] & 31, 1 | 5);
            let packet = Packet {
                header: Header {
                    version: 2,
                    marker,
                    sequence_number: sequence.wrapping_add(sent as u16),
                    timestamp: frame * 6000,
                    ..Default::default()
                },
                payload: nal.to_vec().into(),
            };
            if !lost.contains(&frame) {
                clip.push(Media::Video(packet, Instant::now())).unwrap();
            }
            if marker {
                broken.push(clip.needs_keyframe());
                frame += 1;
            }
        }
        std::fs::remove_file(&clip.path).unwrap();
        (clip, broken)
    }

    #[test]
    fn keeps_every_frame_where_sequence_numbers_wrap() {
        let (clip, broken) = play("wrap", u16::MAX - 20, 0..0);
        // The last frame waits for the packet after it.
        assert_eq!(clip.movie.unwrap().frames(), 59);
        assert!(broken[1..].iter().all(|b| !b));
    }

    #[test]
    fn wants_a_keyframe_after_loss_until_one_arrives() {
        let (clip, broken) = play("loss", 7, 10..12);
        assert_eq!(clip.movie.unwrap().frames(), 57);
        let first = broken.iter().skip(1).position(|b| *b).unwrap() + 1;
        assert!((12..30).contains(&first), "noticed at {first}");
        assert!(broken[32..].iter().all(|b| !b));
    }
}
