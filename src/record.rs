use crate::{
    ha, notify, picture, seconds, terminated,
    video::{Clip, Media},
};
use anyhow::{Context, Result, bail};
use chrono::Local;
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    pin::pin,
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until, timeout},
};
use webrtc::{
    api::{
        APIBuilder, interceptor_registry::register_default_interceptors, media_engine::MediaEngine,
        setting_engine::SettingEngine,
    },
    ice::network_type::NetworkType,
    interceptor::registry::Registry,
    peer_connection::RTCPeerConnection,
    rtcp::{
        payload_feedbacks::picture_loss_indication::PictureLossIndication,
        sender_report::SenderReport,
    },
    rtp_transceiver::{
        RTCRtpTransceiverInit, rtp_codec::RTPCodecType, rtp_receiver::RTCRtpReceiver,
        rtp_transceiver_direction::RTCRtpTransceiverDirection,
    },
    track::track_remote::TrackRemote,
};

/// Printed by a supervised recorder once it has a keyframe.
pub const RECORDING: &str = "recording";
/// Followed by the clip's name, once there is a picture of it.
pub const PICTURE: &str = "picture ";
/// Followed by the clip's name.
pub const SAVED: &str = "saved ";
const FIRST_KEYFRAME: Duration = Duration::from_secs(25);
const STALL: Duration = Duration::from_secs(8);
// Home Assistant ends Live View with the session, so what is left is a tail.
const STALL_WITHOUT_SESSION: Duration = Duration::from_secs(2);

async fn connect() -> Result<RTCPeerConnection> {
    let mut media = MediaEngine::default();
    media.register_default_codecs()?;
    let registry = register_default_interceptors(Registry::new(), &mut media)?;
    let mut settings = SettingEngine::default();
    // IPv6 ICE succeeds on OrbStack but DTLS stalls.
    settings.set_network_types(vec![NetworkType::Udp4]);
    let pc = APIBuilder::new()
        .with_setting_engine(settings)
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .build()
        .new_peer_connection(Default::default())
        .await?;
    for kind in [RTPCodecType::Audio, RTPCodecType::Video] {
        let init = RTCRtpTransceiverInit {
            direction: RTCRtpTransceiverDirection::Recvonly,
            send_encodings: vec![],
        };
        pc.add_transceiver_from_kind(kind, Some(init)).await?;
    }
    Ok(pc)
}

/// Forwards a track until it ends. Sound in a format the clip cannot hold is
/// drained, so that it never costs the video.
fn forward(track: Arc<TrackRemote>, receiver: Arc<RTCRtpReceiver>, tx: mpsc::Sender<Media>) {
    let video = track.kind() == RTPCodecType::Video;
    let codec = track.codec().capability.mime_type.to_lowercase();
    let usable = codec == if video { "video/h264" } else { "audio/opus" };
    eprintln!(
        "receiving {codec}{}",
        if usable {
            ""
        } else {
            ", which is not recorded"
        }
    );
    if usable {
        let tx = tx.clone();
        tokio::spawn(async move {
            while let Ok((packets, _)) = receiver.read_rtcp().await {
                for packet in packets {
                    let Some(report) = packet.as_any().downcast_ref::<SenderReport>() else {
                        continue;
                    };
                    let report = report.clone();
                    let report = if video {
                        Media::VideoReport(report)
                    } else {
                        Media::AudioReport(report)
                    };
                    if tx.send(report).await.is_err() {
                        return;
                    }
                }
            }
        });
    }
    tokio::spawn(async move {
        while let Ok((packet, _)) = track.read_rtp().await {
            let now = std::time::Instant::now();
            let media = match (usable, video) {
                (false, _) => continue,
                (_, true) => Media::Video(packet, now),
                (_, false) => Media::Audio(packet, now),
            };
            if tx.send(media).await.is_err() {
                return;
            }
        }
        if video {
            let _ = tx.send(Media::End).await;
        }
    });
}

async fn request_keyframe(pc: &RTCPeerConnection, media_ssrc: u32) {
    let request = PictureLossIndication {
        sender_ssrc: 0,
        media_ssrc,
    };
    let _ = pc.write_rtcp(&[Box::new(request)]).await;
}

/// Fills the clip until told to stop. Whatever ends it early is an error, but
/// the clip keeps what it has.
async fn fill(
    pc: &RTCPeerConnection,
    camera: &str,
    clip: &mut Clip,
    supervised: bool,
    path: &Path,
) -> Result<()> {
    let (tx, mut rx) = mpsc::channel(1024);
    pc.on_track(Box::new(move |track, receiver, _| {
        forward(track, receiver, tx.clone());
        Box::pin(async {})
    }));
    let mut stop = pin!(stopped(supervised));
    let mut signal = pin!(ha::signal(pc, camera));
    let mut session = true;
    let mut stall = Instant::now() + FIRST_KEYFRAME;
    let mut end = None;
    let mut asked = None;
    loop {
        let media = tokio::select! {
            _ = &mut stop => return Ok(()),
            _ = sleep_until(end.unwrap_or(stall)), if end.is_some() => return Ok(()),
            _ = sleep_until(stall) => bail!("video stalled"),
            lost = &mut signal, if session => {
                if !clip.started() {
                    return lost;
                }
                eprintln!("{camera} lost its session: {:#}", lost.unwrap_err());
                session = false;
                stall = stall.min(Instant::now() + STALL_WITHOUT_SESSION);
                continue;
            }
            media = rx.recv() => media.context("tracks closed")?,
        };
        if matches!(media, Media::End) {
            bail!("camera ended the video");
        }
        let ssrc = match &media {
            Media::Video(packet, _) => Some(packet.header.ssrc),
            _ => None,
        };
        let waiting = !clip.started();
        if clip.push(media)? {
            let limit = if session {
                STALL
            } else {
                STALL_WITHOUT_SESSION
            };
            stall = Instant::now() + limit;
        }
        if waiting && clip.started() {
            if supervised {
                say(RECORDING);
                let (headers, stills) = clip.stills(1);
                let path = path.to_owned();
                // Decoding would hold up the packets that keep arriving.
                std::thread::spawn(move || {
                    if !stills.is_empty() && draw(&path, &headers, &stills) {
                        tell(PICTURE, &path);
                    }
                });
            } else {
                end = Some(Instant::now() + seconds("CLIP_SECONDS", 60)?);
            }
        }
        // Without this, a lost packet smears the picture until the camera
        // happens to send its next keyframe.
        if let Some(ssrc) = ssrc.filter(|_| clip.needs_keyframe())
            && asked.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(1))
        {
            asked = Some(Instant::now());
            request_keyframe(pc, ssrc).await;
        }
    }
}

/// Saves a picture next to the clip.
fn draw(path: &Path, headers: &[u8], stills: &[Vec<u8>]) -> bool {
    let stills: Vec<_> = stills.iter().map(Vec::as_slice).collect();
    let part = path.with_extension("jpg.part");
    let drawn = picture::jpeg(headers, &stills)
        .and_then(|jpeg| Ok(fs::write(&part, jpeg)?))
        .and_then(|_| Ok(fs::rename(&part, path.with_extension("jpg"))?));
    if let Err(e) = &drawn {
        eprintln!("no picture: {e:#}");
    }
    drawn.is_ok()
}

/// Tells the supervisor, which may be gone when everything is shutting down.
fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

fn tell(what: &str, path: &Path) {
    if let Some(name) = notify::name(path) {
        say(&format!("{what}{name}"));
    }
}

/// The supervisor closes our stdin to end the clip.
async fn stopped(supervised: bool) {
    if !supervised {
        return terminated().await;
    }
    let (tx, rx) = oneshot::channel();
    // Tokio's stdin would keep the process alive until the supervisor closed it.
    std::thread::spawn(move || {
        let _ = std::io::stdin().read(&mut [0]);
        let _ = tx.send(());
    });
    tokio::select! {
        _ = rx => {}
        _ = terminated() => {}
    }
}

/// Reserves a name for a new clip by creating its `.part` file, and moves on a
/// second when that name is taken. Whoever holds the file owns the name.
fn reserve(dir: &Path) -> Result<(PathBuf, File)> {
    fs::create_dir_all(dir)?;
    let mut now = Local::now();
    loop {
        let path = dir.join(format!("{}.mp4", now.format(crate::STAMP)));
        let part = path.with_extension("part");
        match File::create_new(&part) {
            // The last owner of the name may have just saved its clip.
            Ok(_) if path.exists() => fs::remove_file(part)?,
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        now += chrono::Duration::seconds(1);
    }
}

pub async fn record(camera: &str, supervised: bool) -> Result<()> {
    let (path, file) = reserve(&crate::root().join(camera))?;
    let part = path.with_extension("part");
    let mut clip = Clip::new(file, supervised && notify::enabled());
    let result = async {
        let pc = connect().await?;
        eprintln!("{camera} opening Live View");
        let result = fill(&pc, camera, &mut clip, supervised, &path).await;
        Ok::<_, anyhow::Error>((pc, result))
    }
    .await;
    // Save before closing the connection, which can hang when the network is gone.
    let (headers, stills) = clip.stills(3);
    let saved = clip
        .finish()
        .and_then(|_| Ok(fs::rename(&part, &path)?))
        .map(|_| eprintln!("saved {}", path.display()));
    if saved.is_err() {
        let _ = fs::remove_file(&part);
    }
    let (pc, result) = result?;
    let _ = timeout(Duration::from_secs(2), pc.close()).await;
    if saved.is_ok() && supervised {
        // One picture that shows the whole clip, for the description.
        if notify::describes() && stills.len() > 1 {
            draw(&path, &headers, &stills);
        }
        tell(SAVED, &path);
    }
    result.and(saved)
}

#[test]
fn clips_never_share_a_name() {
    let dir = std::env::temp_dir().join(format!("ring-names-{}", std::process::id()));
    let (first, _file) = reserve(&dir).unwrap();
    let (second, _file) = reserve(&dir).unwrap();
    assert_ne!(first, second);
    fs::rename(first.with_extension("part"), &first).unwrap();
    let (third, _file) = reserve(&dir).unwrap();
    assert!(third != first && third != second);
    fs::remove_dir_all(dir).unwrap();
}
