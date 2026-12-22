use crate::clock::Clock;
use anyhow::{Result, ensure};
use mp4_atom::{
    Audio, Avc1, Avcc, Codec, Dinf, Dops, Dref, Edts, Elst, ElstEntry, Encode, Ftyp, Hdlr, Mdhd,
    Mdia, Minf, Moov, Mvhd, Opus, Smhd, Stbl, Stco, Stsc, StscEntry, Stsd, Stss, Stsz, StszSamples,
    Stts, SttsEntry, Tkhd, Trak, Url, Visual, Vmhd,
};
use std::{
    fs::File,
    io::{BufWriter, Seek, SeekFrom, Write},
};

pub const VIDEO_RATE: u32 = 90_000;
pub const AUDIO_RATE: u32 = 48_000;
// Room at the front for the index, so players can start without fetching the
// end of the file first. A longer index goes at the end instead.
const RESERVED: usize = 128 * 1024;

struct Sample {
    time: i64,
    offset: u32,
    size: u32,
    key: bool,
}

pub struct Movie {
    file: BufWriter<File>,
    index: u64,
    end: u64,
    codec: Avc1,
    video: Vec<Sample>,
    audio: Vec<Sample>,
}

impl Movie {
    pub fn create(file: File, sps: &[u8], pps: &[u8], size: (u16, u16)) -> Result<Self> {
        let mut head = Vec::new();
        Ftyp {
            major_brand: b"isom".into(),
            minor_version: 512,
            compatible_brands: [b"isom", b"iso2", b"avc1", b"mp41"].map(Into::into).into(),
        }
        .encode(&mut head)?;
        let index = head.len() as u64;
        free(&mut head, RESERVED);
        // The size is filled in at the end.
        head.extend_from_slice(b"\0\0\0\0mdat");
        let codec = Avc1 {
            visual: Visual {
                data_reference_index: 1,
                width: size.0,
                height: size.1,
                ..Default::default()
            },
            avcc: Avcc::new(sps, pps)?,
            ..Default::default()
        };
        let mut file = BufWriter::new(file);
        file.write_all(&head)?;
        Ok(Self {
            file,
            index,
            end: head.len() as u64,
            codec,
            video: vec![],
            audio: vec![],
        })
    }

    pub fn video(&mut self, time: i64, key: bool, data: &[u8]) -> Result<()> {
        if let Some(last) = self.video.last() {
            let step = time - last.time;
            ensure!(
                step > 0 && step <= i64::from(VIDEO_RATE) * 10,
                "invalid frame timestamp"
            );
        }
        let sample = self.append(time, key, data)?;
        self.video.push(sample);
        Ok(())
    }

    pub fn audio(&mut self, time: i64, data: &[u8]) -> Result<()> {
        // A packet that arrives late is not worth reordering the file for.
        if self.audio.last().is_none_or(|last| time > last.time) {
            let sample = self.append(time, true, data)?;
            self.audio.push(sample);
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn times(&self) -> Vec<i64> {
        self.video.iter().map(|s| s.time).collect()
    }

    fn append(&mut self, time: i64, key: bool, data: &[u8]) -> Result<Sample> {
        let sample = Sample {
            time,
            offset: self.end.try_into()?,
            size: data.len().try_into()?,
            key,
        };
        self.file.write_all(data)?;
        self.end += data.len() as u64;
        Ok(sample)
    }

    pub fn finish(mut self, video: &Clock, audio: &Clock) -> Result<()> {
        ensure!(!self.video.is_empty(), "no video");
        let start = self.video[0].time;
        let lead = audio.ahead_of(video);
        let seconds = |s: &Sample| {
            s.time as f64 / f64::from(AUDIO_RATE) - start as f64 / f64::from(VIDEO_RATE) + lead
        };
        let video = track(
            1,
            VIDEO_RATE,
            &self.video,
            0,
            Codec::Avc1(self.codec.clone()),
        );
        let length = video.tkhd.duration.unwrap_or_default();
        // Sound is buffered from before the first keyframe. Keep what overlaps the picture.
        self.audio
            .retain(|s| (0. ..length as f64 / f64::from(VIDEO_RATE)).contains(&seconds(s)));
        let mut tracks = vec![video];
        if self.audio.len() > 1 {
            let delay = (seconds(&self.audio[0]) * f64::from(VIDEO_RATE)) as u64;
            let opus = Codec::Opus(Opus {
                audio: Audio {
                    data_reference_index: 1,
                    channel_count: 2,
                    sample_size: 16,
                    sample_rate: (AUDIO_RATE as u16).into(),
                },
                dops: Dops {
                    output_channel_count: 2,
                    pre_skip: 0,
                    input_sample_rate: AUDIO_RATE,
                    output_gain: 0,
                    channel_mapping: None,
                },
                btrt: None,
            });
            tracks.push(track(2, AUDIO_RATE, &self.audio, delay, opus));
        }
        let moov = Moov {
            mvhd: Mvhd {
                timescale: VIDEO_RATE,
                duration: tracks.iter().filter_map(|t| t.tkhd.duration).max(),
                rate: 1.into(),
                volume: 1.into(),
                next_track_id: 3,
                ..Default::default()
            },
            trak: tracks,
            ..Default::default()
        };
        let mut index = Vec::new();
        moov.encode(&mut index)?;
        let mdat = self.index + RESERVED as u64;
        // The rest of the space has to fit the header of the box that fills it.
        if index.len() + 8 <= RESERVED {
            let rest = RESERVED - index.len();
            free(&mut index, rest);
            self.file.seek(SeekFrom::Start(self.index))?;
        }
        self.file.write_all(&index)?;
        self.file.seek(SeekFrom::Start(mdat))?;
        self.file
            .write_all(&u32::try_from(self.end - mdat)?.to_be_bytes())?;
        self.file.flush()?;
        Ok(())
    }
}

fn free(out: &mut Vec<u8>, size: usize) {
    let end = out.len() + size;
    out.extend_from_slice(&(size as u32).to_be_bytes());
    out.extend_from_slice(b"free");
    out.resize(end, 0);
}

/// `delay` is when the track starts, in the movie's time scale.
fn track(id: u32, rate: u32, samples: &[Sample], delay: u64, codec: Codec) -> Trak {
    let mut stts: Vec<SttsEntry> = vec![];
    let mut total = 0;
    let steps = samples.windows(2).map(|s| (s[1].time - s[0].time) as u32);
    // Nothing follows the last sample, so give it the length of the one before.
    let last = steps.clone().next_back().unwrap_or(rate / 15);
    for step in steps.chain([last]) {
        total += u64::from(step);
        match stts.last_mut() {
            Some(run) if run.sample_delta == step => run.sample_count += 1,
            _ => stts.push(SttsEntry {
                sample_count: 1,
                sample_delta: step,
            }),
        }
    }
    let length = total * u64::from(VIDEO_RATE) / u64::from(rate);
    let picture = match &codec {
        Codec::Avc1(avc) => Some((avc.visual.width, avc.visual.height)),
        _ => None,
    };
    let edit = |segment_duration, media_time| ElstEntry {
        segment_duration,
        media_time,
        media_rate: 1.into(),
    };
    Trak {
        tkhd: Tkhd {
            track_id: id,
            duration: Some(delay + length),
            enabled: true,
            in_movie: true,
            volume: u8::from(picture.is_none()).into(),
            width: picture.unwrap_or_default().0.into(),
            height: picture.unwrap_or_default().1.into(),
            ..Default::default()
        },
        edts: (delay > 0).then(|| Edts {
            elst: Some(Elst {
                entries: vec![edit(delay, None), edit(length, Some(0))],
            }),
        }),
        mdia: Mdia {
            mdhd: Mdhd {
                timescale: rate,
                duration: Some(total),
                language: "und".into(),
                ..Default::default()
            },
            hdlr: Hdlr {
                handler: if picture.is_some() { b"vide" } else { b"soun" }.into(),
                name: "Ring".into(),
            },
            minf: Minf {
                vmhd: picture.map(|_| Vmhd::default()),
                smhd: picture.is_none().then(Smhd::default),
                dinf: Dinf {
                    dref: Dref {
                        entries: vec![Url::default().into()],
                    },
                },
                stbl: Stbl {
                    stsd: Stsd {
                        codecs: vec![codec],
                    },
                    stts: Stts { entries: stts },
                    stss: picture.map(|_| Stss {
                        entries: (1..)
                            .zip(samples)
                            .filter_map(|(n, s)| s.key.then_some(n))
                            .collect(),
                    }),
                    stsc: Stsc {
                        entries: vec![StscEntry {
                            first_chunk: 1,
                            samples_per_chunk: 1,
                            sample_description_index: 1,
                        }],
                    },
                    stsz: Stsz {
                        samples: StszSamples::Different {
                            sizes: samples.iter().map(|s| s.size).collect(),
                        },
                    },
                    stco: Some(Stco {
                        entries: samples.iter().map(|s| s.offset).collect(),
                    }),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    }
}
