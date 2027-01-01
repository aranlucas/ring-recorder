//! Runs the real recorder against a fake Home Assistant whose camera is a real
//! WebRTC peer, so a dependency bump that compiles but cannot record fails here.
use futures_util::{SinkExt, StreamExt};
use mp4_atom::{Any, Codec, Moov, ReadFrom};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
    process::{Child, Command},
    sync::{broadcast, mpsc},
    time::{Instant, sleep, timeout},
};
use tokio_tungstenite::{accept_async, tungstenite::Message};
use webrtc::{
    api::{
        APIBuilder, interceptor_registry::register_default_interceptors, media_engine::MediaEngine,
    },
    interceptor::registry::Registry,
    media::Sample,
    peer_connection::{RTCPeerConnection, sdp::session_description::RTCSessionDescription},
    rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication,
    rtp_transceiver::rtp_codec::RTCRtpCodecCapability,
    track::track_local::track_local_static_sample::TrackLocalStaticSample,
};

const MOTION: &str = "event.front_door_motion";
const DING: &str = "event.front_door_ding";
const GARAGE: &str = "event.garage_motion";
const FPS: u32 = 15;

/// How the fake camera behaves. The default is a healthy one with sound.
#[derive(Clone, Copy, Default)]
struct Camera {
    silent: bool,
    /// Refuse this many offers before accepting one.
    refuse: usize,
    /// Keep sending for this long after its Home Assistant session is gone.
    linger: Duration,
    /// Send no keyframe until the recorder asks for one.
    keyframe_on_request: bool,
    /// How long the AI Task takes to describe a clip.
    think: Duration,
    /// Fail this many notifications before delivering one.
    undelivered: usize,
}

struct Home {
    url: String,
    dir: PathBuf,
    states: Mutex<HashMap<String, String>>,
    changes: broadcast::Sender<String>,
    hangup: broadcast::Sender<()>,
    offline: AtomicBool,
    /// Refuse every offer.
    busy: AtomicBool,
    offers: AtomicUsize,
    /// Actions the recorder called, with the size of the picture they point at.
    calls: Mutex<Vec<Value>>,
    camera: Camera,
}

impl Home {
    async fn start(name: &str, camera: Camera) -> Arc<Self> {
        let dir = std::env::temp_dir().join(format!("ring-e2e-{name}-{}", std::process::id()));
        fs::create_dir_all(dir.join("clips")).unwrap();
        Self::open(dir, camera).await
    }

    async fn open(dir: PathBuf, camera: Camera) -> Arc<Self> {
        fs::write(dir.join("token"), "secret\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let home = Arc::new(Self {
            url: format!("ws://{}/api/websocket", listener.local_addr().unwrap()),
            dir,
            states: Mutex::new(
                [MOTION, DING, GARAGE]
                    .map(|e| (e.into(), "unknown".into()))
                    .into(),
            ),
            changes: broadcast::channel(16).0,
            hangup: broadcast::channel(16).0,
            offline: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            offers: AtomicUsize::new(0),
            calls: Mutex::default(),
            camera,
        });
        let server = home.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                if !server.offline.load(SeqCst) {
                    tokio::spawn(server.clone().serve(stream));
                }
            }
        });
        home
    }

    async fn serve(self: Arc<Self>, stream: tokio::net::TcpStream) {
        let Ok(mut ws) = accept_async(stream).await else {
            return;
        };
        let (out, mut outbox) = mpsc::unbounded_channel::<Value>();
        let (mut changes, mut hangup) = (self.changes.subscribe(), self.hangup.subscribe());
        let mut subscription = None;
        // Dropped with the connection, which is how Home Assistant ends Live View.
        let mut session = None;
        out.send(json!({"type":"auth_required"})).unwrap();
        loop {
            let message = tokio::select! {
                Some(v) = outbox.recv() => {
                    if ws.send(Message::Text(v.to_string().into())).await.is_err() { return }
                    continue;
                }
                Ok(entity) = changes.recv() => {
                    if let Some(id) = &subscription {
                        let state = self.states.lock().unwrap()[&entity].clone();
                        out.send(json!({"id":id,"type":"event","event":{"c":{entity:{"+":{"s":state}}}}})).unwrap();
                    }
                    continue;
                }
                _ = hangup.recv() => return,
                message = ws.next() => message,
            };
            let Some(Ok(Message::Text(text))) = message else {
                if matches!(message, Some(Ok(_))) {
                    continue;
                }
                return;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            let ok = json!({"id":id,"type":"result","success":true,"result":null});
            match request["type"].as_str().unwrap() {
                "auth" => {
                    let good = request["access_token"] == "secret";
                    out.send(json!({"type": if good { "auth_ok" } else { "auth_invalid" }}))
                        .unwrap();
                }
                "subscribe_entities" => {
                    out.send(ok).unwrap();
                    let states: serde_json::Map<_, _> = (self.states.lock().unwrap().iter())
                        .map(|(entity, state)| (entity.clone(), json!({"s":state})))
                        .collect();
                    out.send(json!({"id":id,"type":"event","event":{"a":states}}))
                        .unwrap();
                    subscription = Some(id);
                }
                "camera/webrtc/offer" => {
                    out.send(ok).unwrap();
                    let offers = self.offers.fetch_add(1, SeqCst);
                    if offers < self.camera.refuse || self.busy.load(SeqCst) {
                        out.send(json!({"id":id,"type":"event","event":{"type":"error","code":"busy","message":"camera busy"}})).unwrap();
                        continue;
                    }
                    let sdp = request["offer"].as_str().unwrap().to_owned();
                    session = Some(live_view(self.camera, sdp, id, out.clone()).await);
                }
                "call_service" => {
                    let mut call = request.clone();
                    let mut ok = ok;
                    if request["domain"] == "ai_task" {
                        let id = &request["service_data"]["attachments"][0]["media_content_id"];
                        let path = id.as_str().unwrap();
                        let path = path.strip_prefix("media-source://media_source/local/Ring/");
                        let path = self.dir.join("clips").join(path.unwrap());
                        call["picture"] = json!(jpeg_size(&fs::read(path).unwrap()));
                        ok["result"] = json!({"response":{"data":"A courier leaves a box.\n"}});
                        sleep(self.camera.think).await;
                    } else if let Some(image) = request["service_data"]["data"]["image"].as_str() {
                        let path = image.strip_prefix("/media/local/Ring/").unwrap();
                        let picture = fs::read(self.dir.join("clips").join(path)).unwrap();
                        call["picture"] = json!(jpeg_size(&picture));
                    }
                    let mut calls = self.calls.lock().unwrap();
                    ok["success"] = (calls.len() >= self.camera.undelivered).into();
                    calls.push(call);
                    out.send(ok).unwrap();
                }
                other => panic!("unexpected request {other}"),
            }
            let _ = &session;
        }
    }

    /// A camera event, as Ring's event entities report it: the state is its time.
    fn ring(&self, entity: &str) {
        let now = chrono::Utc::now().to_rfc3339();
        self.states.lock().unwrap().insert(entity.into(), now);
        let _ = self.changes.send(entity.into());
    }

    fn recorder(&self) -> Child {
        self.command().spawn().unwrap()
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ring-recorder"));
        command
            .env("HA_URL", &self.url)
            .env("HA_TOKEN_FILE", self.dir.join("token"))
            .env("CLIPS_DIR", self.dir.join("clips"))
            .env("CLIP_SECONDS", "4")
            .env("MAX_CLIP_SECONDS", "12")
            .kill_on_drop(true);
        command
    }

    async fn subscribed(&self) {
        // The recorder's listener is the only idle connection before an event.
        until("the listener", || self.changes.receiver_count() > 0).await;
        sleep(Duration::from_millis(300)).await;
    }

    async fn recording(&self) {
        // The file is reserved first, and written once there is a keyframe.
        let written = |p: &PathBuf| p.metadata().is_ok_and(|m| m.len() > 0);
        until("a recording", || self.files("part").iter().any(written)).await;
    }

    async fn clips(&self, count: usize) -> Vec<Clip> {
        until("the clips", || self.files("mp4").len() >= count).await;
        self.files("mp4").iter().map(|p| Clip::read(p)).collect()
    }

    fn files(&self, extension: &str) -> Vec<PathBuf> {
        let mut files: Vec<_> = fs::read_dir(self.dir.join("clips/front_door"))
            .into_iter()
            .flatten()
            .map(|f| f.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == extension))
            .collect();
        files.sort();
        files
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Width and height, from the frame header.
fn jpeg_size(jpeg: &[u8]) -> (u16, u16) {
    let at = jpeg.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
    let read = |i: usize| u16::from_be_bytes([jpeg[at + i], jpeg[at + i + 1]]);
    (read(7), read(5))
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(25);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        sleep(Duration::from_millis(20)).await;
    }
}

struct Session {
    pc: Arc<RTCPeerConnection>,
    linger: Duration,
}

impl Drop for Session {
    fn drop(&mut self) {
        let (pc, linger) = (self.pc.clone(), self.linger);
        tokio::spawn(async move {
            sleep(linger).await;
            let _ = pc.close().await;
        });
    }
}

async fn live_view(
    camera: Camera,
    offer: String,
    id: Value,
    out: mpsc::UnboundedSender<Value>,
) -> Session {
    let mut media = MediaEngine::default();
    media.register_default_codecs().unwrap();
    let registry = register_default_interceptors(Registry::new(), &mut media).unwrap();
    let api = APIBuilder::new()
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .build();
    let pc = Arc::new(api.new_peer_connection(Default::default()).await.unwrap());
    let track = |mime: &str, clock_rate, channels| {
        let codec = RTCRtpCodecCapability {
            mime_type: mime.into(),
            clock_rate,
            channels,
            ..Default::default()
        };
        Arc::new(TrackLocalStaticSample::new(
            codec,
            mime.into(),
            "ring".into(),
        ))
    };
    let video = track("video/H264", 90_000, 0);
    let audio = track("audio/opus", 48_000, 2);
    let sender = pc.add_track(video.clone()).await.unwrap();
    if !camera.silent {
        pc.add_track(audio.clone()).await.unwrap();
    }
    let asked = Arc::new(AtomicBool::new(!camera.keyframe_on_request));
    let requested = asked.clone();
    tokio::spawn(async move {
        while let Ok((packets, _)) = sender.read_rtcp().await {
            if packets
                .iter()
                .any(|p| p.as_any().is::<PictureLossIndication>())
            {
                requested.store(true, SeqCst);
            }
        }
    });
    pc.set_remote_description(RTCSessionDescription::offer(offer).unwrap())
        .await
        .unwrap();
    let answer = pc.create_answer(None).await.unwrap();
    let mut gathered = pc.gathering_complete_promise().await;
    pc.set_local_description(answer).await.unwrap();
    let _ = gathered.recv().await;
    let sdp = pc.local_description().await.unwrap().sdp;
    out.send(json!({"id":id,"type":"event","event":{"type":"answer","answer":sdp}}))
        .unwrap();

    let (connected, mut ready) = mpsc::channel(1);
    pc.on_peer_connection_state_change(Box::new(move |state| {
        if state.to_string() == "connected" {
            let _ = connected.try_send(());
        }
        Box::pin(async {})
    }));
    tokio::spawn(async move {
        ready.recv().await;
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            loop {
                tick.tick().await;
                let silence = Sample {
                    data: vec![0xf8, 0xff, 0xfe].into(),
                    duration: Duration::from_millis(20),
                    ..Default::default()
                };
                if audio.write_sample(&silence).await.is_err() {
                    return;
                }
            }
        });
        let frames = footage();
        let mut live = false;
        let mut tick = tokio::time::interval(Duration::from_secs(1) / FPS);
        let mut next = 0;
        loop {
            tick.tick().await;
            // The first 30 frames open with a keyframe and hold no other.
            if !asked.load(SeqCst) {
                next = next % 29 + 1;
            } else if !live {
                (live, next) = (true, 0);
            }
            let frame = Sample {
                data: frames[next % frames.len()].clone().into(),
                duration: Duration::from_secs(1) / FPS,
                ..Default::default()
            };
            next += 1;
            if video.write_sample(&frame).await.is_err() {
                return;
            }
        }
    });
    Session {
        pc,
        linger: camera.linger,
    }
}

/// Four seconds of H.264, one access unit per frame, with a keyframe every 30.
fn footage() -> Vec<Vec<u8>> {
    let data = include_bytes!("camera.h264");
    let mut starts: Vec<_> = (0..data.len() - 3)
        .filter(|&i| data[i..i + 3] == [0, 0, 1])
        .collect();
    starts.push(data.len());
    let mut frames = vec![vec![]];
    for nal in starts.windows(2) {
        let nal = &data[nal[0]..nal[1]];
        frames.last_mut().unwrap().extend_from_slice(nal);
        if matches!(nal[3] & 31, 1 | 5) {
            frames.push(vec![]);
        }
    }
    frames.pop();
    frames
}

#[derive(Debug)]
struct Clip {
    video: f64,
    audio: Option<f64>,
    frames: usize,
}

impl Clip {
    fn read(path: &Path) -> Self {
        let mut file = fs::File::open(path).unwrap();
        let moov: Moov = std::iter::from_fn(|| Option::<Any>::read_from(&mut file).unwrap())
            .find_map(|atom| match atom {
                Any::Moov(moov) => Some(moov),
                _ => None,
            })
            .expect("no moov");
        let mut clip = Self {
            video: 0.,
            audio: None,
            frames: 0,
        };
        for trak in &moov.trak {
            let stbl = &trak.mdia.minf.stbl;
            let ticks: u64 = stbl
                .stts
                .entries
                .iter()
                .map(|e| u64::from(e.sample_count) * u64::from(e.sample_delta))
                .sum();
            let seconds = ticks as f64 / f64::from(trak.mdia.mdhd.timescale);
            match &stbl.stsd.codecs[0] {
                Codec::Avc1(_) => {
                    clip.video = seconds;
                    clip.frames = stbl
                        .stts
                        .entries
                        .iter()
                        .map(|e| e.sample_count as usize)
                        .sum();
                }
                Codec::Opus(_) => clip.audio = Some(seconds),
                other => panic!("unexpected codec {other:?}"),
            }
        }
        clip
    }
}

#[tokio::test]
async fn records_an_event_with_sound() {
    let home = Home::start("sound", Camera::default()).await;
    let _recorder = home.recorder();
    home.subscribed().await;
    home.ring(MOTION);
    let clip = &home.clips(1).await[0];
    assert!((3.5..5.).contains(&clip.video), "{clip:?}");
    let audio = clip.audio.expect("the clip is silent");
    assert!((audio - clip.video).abs() < 0.5, "{clip:?}");
}

#[tokio::test]
async fn a_second_event_extends_the_clip() {
    let home = Home::start("extend", Camera::default()).await;
    let _recorder = home.recorder();
    home.subscribed().await;
    home.ring(MOTION);
    home.recording().await;
    sleep(Duration::from_secs(2)).await;
    home.ring(DING);
    let clip = &home.clips(1).await[0];
    assert!((5.5..9.).contains(&clip.video), "{clip:?}");
}

#[tokio::test]
async fn a_disconnect_does_not_cut_the_event_short() {
    let camera = Camera {
        linger: Duration::from_secs(1),
        ..Default::default()
    };
    let home = Home::start("disconnect", camera).await;
    let mut long = home.command();
    let _recorder = long.env("CLIP_SECONDS", "12").spawn().unwrap();
    home.subscribed().await;
    home.ring(MOTION);
    home.recording().await;
    sleep(Duration::from_millis(1000)).await;
    home.hangup.send(()).unwrap();
    // Video keeps flowing for a second, then Live View has to be reopened.
    let clips = home.clips(2).await;
    assert!(
        (1.5..5.).contains(&clips[0].video),
        "lost the tail: {clips:?}"
    );
    assert!(
        (2.5..10.).contains(&clips[1].video),
        "lost the rest: {clips:?}"
    );
}

#[tokio::test]
async fn a_failed_live_view_is_retried() {
    let camera = Camera {
        refuse: 1,
        silent: true,
        ..Default::default()
    };
    let home = Home::start("retry", camera).await;
    let _recorder = home.recorder();
    home.subscribed().await;
    home.ring(MOTION);
    let clip = &home.clips(1).await[0];
    assert!(clip.video > 3.5 && clip.audio.is_none(), "{clip:?}");
}

#[tokio::test]
async fn an_event_during_a_reconnect_is_recorded() {
    let home = Home::start("reconnect", Camera::default()).await;
    let _recorder = home.recorder();
    home.subscribed().await;
    home.offline.store(true, SeqCst);
    home.hangup.send(()).unwrap();
    sleep(Duration::from_millis(500)).await;
    home.ring(DING);
    sleep(Duration::from_millis(500)).await;
    home.offline.store(false, SeqCst);
    home.clips(1).await;
    // The snapshot is replayed on every reconnect and must not record it again.
    home.hangup.send(()).unwrap();
    sleep(Duration::from_secs(7)).await;
    assert_eq!(home.offers.load(SeqCst), 1);
}

#[tokio::test]
async fn stopping_saves_the_clip() {
    let home = Home::start("stop", Camera::default()).await;
    let mut recorder = home.recorder();
    home.subscribed().await;
    home.ring(MOTION);
    home.recording().await;
    sleep(Duration::from_millis(1500)).await;
    let pid = recorder.id().unwrap().to_string();
    Command::new("kill").arg(pid).status().await.unwrap();
    let status = timeout(Duration::from_secs(5), recorder.wait()).await;
    assert!(status.expect("still running").unwrap().success());
    let clip = &home.clips(1).await[0];
    assert!((0.5..4.).contains(&clip.video), "{clip:?}");
    assert!(home.files("part").is_empty());
}

#[tokio::test]
async fn asks_for_a_keyframe() {
    let camera = Camera {
        keyframe_on_request: true,
        ..Default::default()
    };
    let home = Home::start("keyframe", camera).await;
    let _recorder = home.recorder();
    home.subscribed().await;
    home.ring(MOTION);
    home.clips(1).await;
}

#[tokio::test]
async fn records_on_demand() {
    let home = Home::start("demand", Camera::default()).await;
    let status = home.command().arg("front_door").status().await.unwrap();
    assert!(status.success());
    let clip = &home.clips(1).await[0];
    assert!((3.5..5.).contains(&clip.video), "{clip:?}");
}

#[tokio::test]
async fn recording_on_demand_also_deletes_expired_clips() {
    let home = Home::start("demand-cleanup", Camera::default()).await;
    let garage = home.dir.join("clips/garage");
    fs::create_dir(&garage).unwrap();
    let expired = garage.join("2026-01-01_00-00-00.mp4");
    let month = Duration::from_secs(31 * 86400);
    fs::File::create(&expired)
        .and_then(|f| f.set_modified(std::time::SystemTime::now() - month))
        .unwrap();
    let status = home.command().arg("front_door").status().await.unwrap();
    assert!(status.success());
    assert!(!expired.exists());
}

#[tokio::test]
async fn a_doorbell_at_the_limit_gets_its_own_clip() {
    let home = Home::start("limit", Camera::default()).await;
    let mut short = home.command();
    let _recorder = short.env("MAX_CLIP_SECONDS", "5").spawn().unwrap();
    home.subscribed().await;
    home.ring(MOTION);
    home.recording().await;
    sleep(Duration::from_secs(2)).await;
    home.ring(DING);
    let clips = home.clips(2).await;
    assert!(clips[1].video > 3., "{clips:?}");
}

#[tokio::test]
async fn the_doorbell_follow_up_survives_reopening_live_view() {
    let home = Home::start("doorbell-reopen", Camera::default()).await;
    let _recorder = home.command().env("CLIP_SECONDS", "8").spawn().unwrap();
    home.subscribed().await;
    home.ring(MOTION);
    home.recording().await;
    // Extending by eight seconds would take this recording past its twelve-second cap.
    sleep(Duration::from_millis(4800)).await;
    home.ring(DING);
    sleep(Duration::from_millis(300)).await;
    home.hangup.send(()).unwrap();
    // The reopened segment still belongs to the capped recording.
    let clips = home.clips(3).await;
    assert!(clips[2].video > 7., "{clips:?}");
}

#[tokio::test]
async fn an_event_while_the_last_try_fails_is_recorded() {
    let camera = Camera {
        refuse: 3,
        ..Default::default()
    };
    let home = Home::start("teardown", camera).await;
    let _recorder = home.recorder();
    home.subscribed().await;
    home.ring(MOTION);
    until("the last try", || home.offers.load(SeqCst) == 3).await;
    home.ring(DING);
    home.clips(1).await;
}

#[tokio::test]
async fn a_cleanup_failure_does_not_stop_a_recording() {
    let home = Home::start("cleanup", Camera::default()).await;
    // Listing this camera's folder fails, so every cleanup does.
    fs::write(home.dir.join("clips/garage"), "not a folder").unwrap();
    let _recorder = home.recorder();
    home.subscribed().await;
    home.ring(MOTION);
    home.clips(1).await;
}

#[tokio::test]
async fn a_missing_clips_folder_does_not_stop_a_recording() {
    let home = Home::start("folder", Camera::default()).await;
    fs::remove_dir(home.dir.join("clips")).unwrap();
    let _recorder = home.recorder();
    home.subscribed().await;
    home.ring(MOTION);
    home.clips(1).await;
}

#[tokio::test]
async fn an_invalid_clip_length_stops_the_start() {
    let home = Home::start("length", Camera::default()).await;
    for name in ["CLIP_SECONDS", "MAX_CLIP_SECONDS"] {
        let mut command = home.command();
        let run = command.env(name, "1m").output();
        let output = tokio::time::timeout(Duration::from_secs(10), run).await;
        let output = output.expect("the recorder started").unwrap();
        assert_eq!(output.status.code(), Some(1));
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(message.starts_with(&format!("Error: {name}")), "{message}");
    }
}

#[tokio::test]
async fn an_invalid_clip_length_on_demand_does_not_open_the_camera() {
    let home = Home::start("length-on-demand", Camera::default()).await;
    let mut command = home.command();
    let run = command.arg("front_door").env("CLIP_SECONDS", "1m").output();
    let output = tokio::time::timeout(Duration::from_secs(10), run).await;
    let output = output.expect("the recorder went on").unwrap();
    assert_eq!(output.status.code(), Some(1));
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.starts_with("Error: CLIP_SECONDS"), "{message}");
    assert!(!home.dir.join("clips/front_door").exists());
}

#[tokio::test]
async fn health_passes_when_home_assistant_accepts_the_token() {
    let home = Home::start("health-ok", Camera::default()).await;
    let status = home.command().arg("--health").status().await.unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn health_fails_with_a_rejected_token() {
    let home = Home::start("health-token", Camera::default()).await;
    fs::write(home.dir.join("token"), "wrong\n").unwrap();
    let status = home.command().arg("--health").status().await.unwrap();
    assert_eq!(status.code(), Some(1));
}

#[tokio::test]
async fn health_fails_when_home_assistant_is_down() {
    let home = Home::start("health-down", Camera::default()).await;
    // A port that was just free and has no listener.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/api/websocket", closed.local_addr().unwrap());
    drop(closed);
    let status = home
        .command()
        .env("HA_URL", url)
        .arg("--health")
        .status()
        .await
        .unwrap();
    assert_eq!(status.code(), Some(1));
}

#[tokio::test]
async fn one_notification_follows_the_clip() {
    let home = Home::start("notify", Camera::default()).await;
    let mut command = home.command();
    command
        // The last comma must not add a phone without a name.
        .env("NOTIFY", "notify.mobile_app_phone,")
        .env("DESCRIBE_WITH", "ai_task.vision");
    let _recorder = command.spawn().unwrap();
    home.subscribed().await;
    home.ring(MOTION);
    let calls = || home.calls.lock().unwrap().clone();
    until("the picture", || calls().len() == 1).await;
    assert!(home.files("mp4").is_empty(), "the picture came too late");
    home.ring(DING);
    until("the doorbell", || calls().len() == 2).await;
    until("the description", || calls().len() == 5).await;
    let clip = home.files("mp4")[0].clone();
    let stem = clip.file_stem().unwrap().to_str().unwrap().to_owned();
    let (asked, sent): (Vec<_>, Vec<_>) =
        calls().into_iter().partition(|c| c["domain"] == "ai_task");
    let sent = sent.iter().map(|c| &c["service_data"]).collect::<Vec<_>>();
    assert!(sent.iter().all(|s| s["title"] == "Front door"));
    let tag = &sent[0]["data"]["tag"];
    assert!(sent.iter().all(|s| s["data"]["tag"] == *tag));
    assert_eq!(calls()[0]["service"], "mobile_app_phone");
    assert_eq!(calls()[0]["picture"], json!([320, 180]));
    assert_eq!(asked[0]["service_data"]["entity_id"], "ai_task.vision");
    assert_eq!(asked[0]["picture"], json!([960, 180]));
    let messages: Vec<_> = sent
        .iter()
        .map(|s| s["message"].as_str().unwrap())
        .collect();
    let described = "Doorbell: A courier leaves a box.";
    assert_eq!(messages, ["Motion", "Doorbell", "Doorbell", described]);
    // A doorbell press alerts again. The finished clip does not.
    let quiet = sent
        .iter()
        .map(|s| s["data"]["push"]["interruption-level"] == "passive");
    assert_eq!(quiet.collect::<Vec<_>>(), [false, false, true, true]);
    let video = format!("/media/local/Ring/front_door/{stem}.mp4");
    assert!(sent[2..].iter().all(|s| s["data"]["video"] == video));
    // Only the picture stays with the clip.
    let dir = clip.parent().unwrap();
    assert_eq!(fs::read_dir(dir).unwrap().count(), 2, "left files behind");
    assert!(clip.with_extension("jpg").exists());
}

#[tokio::test]
async fn a_slow_description_does_not_hold_up_a_doorbell() {
    let camera = Camera {
        think: Duration::from_secs(8),
        ..Default::default()
    };
    let home = Home::start("slow", camera).await;
    let mut command = home.command();
    command
        .env("CLIP_SECONDS", "12")
        .env("NOTIFY", "mobile_app_phone")
        .env("DESCRIBE_WITH", "ai_task.vision");
    let _recorder = command.spawn().unwrap();
    home.subscribed().await;
    home.ring(MOTION);
    home.recording().await;
    sleep(Duration::from_millis(1000)).await;
    // The first part is saved and being described while the rest is recorded.
    home.hangup.send(()).unwrap();
    home.clips(1).await;
    until("the listener", || home.offers.load(SeqCst) == 2).await;
    home.subscribed().await;
    home.ring(DING);
    let started = Instant::now();
    let sent = |message: &str| {
        let calls = home.calls.lock().unwrap();
        let mut data = calls.iter().map(|c| &c["service_data"]);
        data.any(|d| d["message"] == message)
    };
    until("the doorbell", || sent("Doorbell")).await;
    assert!(started.elapsed() < Duration::from_secs(2), "held up");
    assert!(!sent("Motion: A courier leaves a box."), "tested too late");
}

#[tokio::test]
async fn an_alert_that_failed_is_not_followed_by_a_quiet_one() {
    let camera = Camera {
        undelivered: 1,
        ..Default::default()
    };
    let home = Home::start("undelivered", camera).await;
    let mut command = home.command();
    let _recorder = command.env("NOTIFY", "mobile_app_phone").spawn().unwrap();
    home.subscribed().await;
    home.ring(MOTION);
    until("the clip", || home.calls.lock().unwrap().len() == 2).await;
    let sent = home.calls.lock().unwrap()[1]["service_data"].clone();
    assert!(sent["data"]["video"].is_string() && sent["data"]["push"].is_null());
}

#[tokio::test]
async fn says_when_live_view_did_not_open() {
    let camera = Camera {
        refuse: 3,
        ..Default::default()
    };
    let home = Home::start("unopened", camera).await;
    let mut command = home.command();
    let _recorder = command.env("NOTIFY", "mobile_app_phone").spawn().unwrap();
    home.subscribed().await;
    home.ring(DING);
    until("the notification", || {
        !home.calls.lock().unwrap().is_empty()
    })
    .await;
    let message = home.calls.lock().unwrap()[0]["service_data"]["message"].clone();
    assert_eq!(message, "Doorbell, but Live View did not open");
    assert_eq!(home.offers.load(SeqCst), 3);
}

#[tokio::test]
async fn an_extended_clip_that_ends_early_is_not_recorded_again() {
    let home = Home::start("covered", Camera::default()).await;
    let _recorder = home.recorder();
    home.subscribed().await;
    home.ring(MOTION);
    home.recording().await;
    sleep(Duration::from_secs(1)).await;
    home.ring(MOTION);
    // Live View ends too close to the chosen end to be worth reopening.
    sleep(Duration::from_millis(1000)).await;
    home.hangup.send(()).unwrap();
    home.clips(1).await;
    sleep(Duration::from_secs(4)).await;
    assert_eq!(home.offers.load(SeqCst), 1);
}

/// Not a test: Home Assistant and its cameras, to run the recorder against by
/// hand. The verify skill starts it with `STAND_IN` set to a folder that holds
/// `clips`. It writes its address to `url` there, obeys each line added to
/// `commands`, and prints what it did and every action the recorder called.
#[tokio::test]
#[ignore = "runs until it is stopped"]
async fn stand_in() {
    let dir = PathBuf::from(std::env::var_os("STAND_IN").expect("STAND_IN is not set"));
    fs::write(dir.join("commands"), "").unwrap();
    let home = Home::open(dir.clone(), Camera::default()).await;
    fs::write(dir.join("url"), &home.url).unwrap();
    let (mut obeyed, mut printed) = (0, 0);
    loop {
        let commands = fs::read_to_string(dir.join("commands")).unwrap();
        for line in commands.lines().skip(obeyed) {
            match line {
                "hangup" => drop(home.hangup.send(())),
                "offline" | "online" => home.offline.store(line == "offline", SeqCst),
                "busy" | "ready" => home.busy.store(line == "busy", SeqCst),
                MOTION | DING | GARAGE => home.ring(line),
                other => panic!("unknown command {other}"),
            }
            println!("{}", json!({"did": line}));
            obeyed += 1;
        }
        let calls = home.calls.lock().unwrap().clone();
        for call in &calls[printed..] {
            println!("{call}");
        }
        printed = calls.len();
        sleep(Duration::from_millis(50)).await;
    }
}
