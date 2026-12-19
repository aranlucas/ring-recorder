use anyhow::{Result, bail, ensure};
use h264_reader::{nal::sps::SeqParameterSet, rbsp};
use mp4::{AvcConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig};
use std::{fs::File, path::Path, time::Duration};
use tokio::time::{Instant, timeout_at};
use webrtc::{
    media::io::sample_builder::SampleBuilder, rtp::codecs::h264::H264Packet,
    track::track_remote::TrackRemote,
};

const RATE: u32 = 90_000;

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

    fn open(&self, path: &Path) -> Result<Mp4Writer<File>> {
        let bits = rbsp::decode_nal(&self.sps)?;
        let (w, h) = SeqParameterSet::from_bits(rbsp::BitReader::new(bits.as_ref()))
            .and_then(|s| s.pixel_dimensions())
            .map_err(|e| anyhow::anyhow!("invalid SPS: {e:?}"))?;
        let mut track = TrackConfig::from(AvcConfig {
            width: w.try_into()?,
            height: h.try_into()?,
            seq_param_set: self.sps.clone(),
            pic_param_set: self.pps.clone(),
        });
        track.timescale = RATE;
        let mut writer = Mp4Writer::write_start(
            File::create_new(path)?,
            &Mp4Config {
                major_brand: "isom".parse()?,
                minor_version: 512,
                compatible_brands: vec!["isom".parse()?, "avc1".parse()?],
                timescale: RATE,
            },
        )?;
        writer.add_track(&track)?;
        Ok(writer)
    }
}

// Keep the muxer outside the receive future so a dropped Live View or timeout
// can still finalize a playable partial clip, as long as we have a keyframe.
#[derive(Default)]
pub struct Clip {
    writer: Option<Mp4Writer<File>>,
    elapsed: u32,
}

impl Clip {
    pub fn finish(self) -> Result<()> {
        ensure!(self.elapsed > 0, "no video samples");
        self.writer.unwrap().write_end()?;
        Ok(())
    }

    pub async fn save(&mut self, track: &TrackRemote, path: &Path) -> Result<()> {
        ensure!(
            track
                .codec()
                .capability
                .mime_type
                .eq_ignore_ascii_case("video/h264"),
            "expected H264"
        );
        let mut codec = H264Packet::default();
        codec.is_avc = true;
        // Ring keyframes can span hundreds of packets.
        let mut frames =
            SampleBuilder::new(2048, codec, RATE).with_max_time_delay(Duration::from_secs(1));
        let mut headers = Headers::default();

        let mut deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (packet, _) = timeout_at(deadline, track.read_rtp()).await??;
            frames.push(packet);
            while let Some(frame) = frames.pop() {
                let key = headers.scan(&frame.data)?;
                if self.writer.is_none() {
                    if !key || headers.sps.len() < 4 || headers.pps.is_empty() {
                        continue;
                    }
                    self.writer = Some(headers.open(path)?);
                }
                let duration = (frame.duration.as_secs_f64() * RATE as f64).round() as u32;
                if duration == 0 {
                    continue;
                }
                if duration > RATE * 10 {
                    bail!("invalid frame timestamp");
                }
                let duration = duration.min(60 * RATE - self.elapsed);
                self.writer.as_mut().unwrap().write_sample(
                    1,
                    &Mp4Sample {
                        start_time: self.elapsed.into(),
                        duration,
                        rendering_offset: 0,
                        is_sync: key,
                        bytes: frame.data,
                    },
                )?;
                self.elapsed += duration;
                // A single packet can release a backlog of buffered frames.
                if self.elapsed == 60 * RATE {
                    return Ok(());
                }
                deadline = Instant::now() + Duration::from_secs(10);
            }
        }
    }
}

#[test]
fn keyframes_and_invalid_lengths() {
    let mut h = Headers::default();
    assert!(h.scan(&[0, 0, 0, 1, 7, 0, 0, 0, 1, 5]).unwrap());
    assert!(!h.scan(&[0, 0, 0, 1, 1]).unwrap());
    assert!(h.scan(&[0, 0, 0, 2, 1]).is_err());
}
