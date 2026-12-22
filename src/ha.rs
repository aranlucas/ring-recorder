use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    net::TcpStream,
    time::{Duration, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use webrtc::{
    ice_transport::ice_candidate::RTCIceCandidateInit,
    peer_connection::{RTCPeerConnection, sdp::session_description::RTCSessionDescription},
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const WAIT: Duration = Duration::from_secs(10);

async fn send(ws: &mut Socket, v: Value) -> Result<()> {
    ws.send(Message::Text(v.to_string().into())).await?;
    Ok(())
}

pub async fn next(ws: &mut Socket) -> Result<Value> {
    loop {
        let message = match timeout(Duration::from_secs(25), ws.next()).await {
            Err(_) => {
                ws.send(Message::Ping(Default::default())).await?;
                timeout(WAIT, ws.next()).await?
            }
            Ok(message) => message,
        };
        match message {
            Some(Ok(Message::Text(s))) => {
                let v: Value = serde_json::from_str(&s)?;
                ensure!(
                    v["success"] != false,
                    "HA request failed: {}",
                    v["error"]["code"]
                );
                return Ok(v);
            }
            Some(Ok(Message::Ping(_))) => ws.flush().await?,
            Some(Ok(Message::Pong(_))) => {}
            _ => bail!("HA websocket disconnected"),
        }
    }
}

pub async fn socket() -> Result<Socket> {
    let (mut ws, _) = timeout(
        WAIT,
        connect_async(crate::env("HA_URL", "ws://127.0.0.1:8123/api/websocket")),
    )
    .await??;
    timeout(WAIT, next(&mut ws)).await??;
    let token = std::fs::read_to_string(crate::env("HA_TOKEN_FILE", "/run/ha-token"))?;
    send(&mut ws, json!({"type":"auth","access_token":token.trim()})).await?;
    ensure!(
        timeout(WAIT, next(&mut ws)).await??["type"] == "auth_ok",
        "HA authentication failed"
    );
    Ok(ws)
}

pub async fn subscribe(ws: &mut Socket) -> Result<()> {
    // The reply starts with the current states, then every change after them.
    send(
        ws,
        json!({"id":1,"type":"subscribe_entities","entity_ids":super::EVENTS}),
    )
    .await?;
    ensure!(
        timeout(WAIT, next(ws)).await??["success"] == true,
        "subscription failed"
    );
    Ok(())
}

/// Calls a Home Assistant action and returns its result. One that responds may
/// take a while to think.
pub async fn call(domain: &str, service: &str, data: Value, respond: bool) -> Result<Value> {
    let request = json!({"id":1,"type":"call_service","domain":domain,"service":service,
        "service_data":data,"return_response":respond});
    let call = async {
        let mut ws = socket().await?;
        send(&mut ws, request).await?;
        Ok(next(&mut ws).await?["result"].take())
    };
    let limit = Duration::from_secs(if respond { 45 } else { 10 });
    timeout(limit, call).await?
}

pub async fn signal(pc: &RTCPeerConnection, camera: &str) -> Result<()> {
    let mut ws = socket().await?;
    let offer = pc.create_offer(None).await?;
    let mut gathering = pc.gathering_complete_promise().await;
    pc.set_local_description(offer).await?;
    gathering.recv().await;
    let sdp = pc.local_description().await.context("no local SDP")?.sdp;
    send(&mut ws,json!({"id":1,"type":"camera/webrtc/offer","entity_id":format!("camera.{camera}_live_view"),"offer":sdp})).await?;
    let mut answered = false;
    let mut early = vec![];
    loop {
        let msg = next(&mut ws).await?;
        let event = &msg["event"];
        match event["type"].as_str() {
            Some("answer") => {
                let answer = event["answer"].as_str().context("missing SDP")?;
                pc.set_remote_description(RTCSessionDescription::answer(answer.to_owned())?)
                    .await?;
                answered = true;
            }
            Some("candidate") => {
                let c = &event["candidate"];
                if let Some(candidate) = c["candidate"].as_str().filter(|s| !s.is_empty()) {
                    early.push(RTCIceCandidateInit {
                        candidate: candidate.into(),
                        sdp_mline_index: Some(c["sdpMLineIndex"].as_u64().unwrap_or(0) as u16),
                        ..Default::default()
                    });
                }
            }
            Some("error") => bail!("camera error: {}", event["code"]),
            _ => {}
        }
        // Candidates are refused until the answer is set.
        if answered {
            for candidate in early.drain(..) {
                if let Err(e) = pc.add_ice_candidate(candidate).await {
                    eprintln!("skipped a candidate: {e}");
                }
            }
        }
    }
}
