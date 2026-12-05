//! The CAN Bridge's live stream (`/api/can/live` on the upload port) for the cars an admin turned it on for: the
//! messages it asks for, read from a made-up parked car once a second, sent as candump lines in one long chunked
//! POST, opened again when the server ends it (every 5 minutes, or a restart). It is load beside the logs: the live
//! CAN view feeds the Stream Deck's live values, never a car's Now (`engine/src/live_can.rs`), so it is not measured
//! against the Overview.

use crate::http::{Tls, connect, request};
use crate::state::{S, with};
use crate::util::{Stop, nap, now_ms, stopped};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub async fn run(token: String, tls: Tls, port: u16, s: S, mut stop: Stop) {
    let mut state = synth::CarState::new(synth::CarModel::Y, now_ms(), synth::TOWN, 64.0, 23_456.7);
    while !stopped(&stop) {
        let auth = [("Authorization", format!("Bearer {token}"))];
        let ids: Vec<u32> = match request(&tls, port, "GET", "/api/can/live", &auth, &[], Duration::from_secs(30)).await
        {
            Ok(r) if r.ok() => r.json()["ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().and_then(|h| u32::from_str_radix(h, 16).ok()))
                .collect(),
            Ok(r) => {
                ended(&s, &format!("open {} {}", r.status, r.code()));
                nap(&mut stop, Duration::from_secs(5)).await;
                continue;
            }
            Err(_) => {
                nap(&mut stop, Duration::from_secs(1)).await;
                continue;
            }
        };
        let why = stream(&token, &tls, port, &ids, &mut state, &s, &mut stop).await;
        ended(&s, &why);
        nap(&mut stop, Duration::from_millis(500)).await;
    }
}

fn ended(s: &S, why: &str) {
    with(s, |sh| *sh.live_ended.entry(why.chars().take(60).collect()).or_default() += 1);
}

/// One stream, until the server ends it or the run stops: why it ended.
async fn stream(
    token: &str,
    tls: &Tls,
    port: u16,
    ids: &[u32],
    state: &mut synth::CarState,
    s: &S,
    stop: &mut Stop,
) -> String {
    let Ok(conn) = connect(tls, port).await else { return "connect".into() };
    let (mut rd, mut wr) = tokio::io::split(conn);
    let head = format!(
        "POST /api/can/live HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    );
    if wr.write_all(head.as_bytes()).await.is_err() {
        return "write".into();
    }
    // the server answers when the stream ends: read it beside the writes
    let mut answer = tokio::spawn(async move {
        let mut raw = Vec::new();
        let _ = rd.read_to_end(&mut raw).await;
        let text = String::from_utf8_lossy(&raw).into_owned();
        let status = text.split(' ').nth(1).unwrap_or("?").to_string();
        let ended = text
            .split("\"ended\":\"")
            .nth(1)
            .and_then(|r| r.split('"').next())
            .map(str::to_string)
            .unwrap_or_else(|| "none".into());
        format!("{status} {ended}")
    });
    loop {
        if stopped(stop) {
            let _ = wr.write_all(b"0\r\n\r\n").await;
            let _ = wr.flush().await;
            return "stopped".into();
        }
        let t = now_ms();
        state.t_ms = t;
        let mut body = String::new();
        let mut n = 0u64;
        for f in synth::frames_for(state) {
            if f.bus > 1 || !ids.contains(&f.id) {
                continue;
            }
            body.push_str(&format!(
                "({}.{:06}) can{} {:03X}#{}\n",
                t / 1000,
                (t % 1000) * 1000,
                f.bus,
                f.id,
                hex::encode_upper(&f.data)
            ));
            n += 1;
        }
        if body.is_empty() {
            // (an empty line keeps a quiet stream open)
            body.push('\n');
        }
        let chunk = format!("{:x}\r\n{body}\r\n", body.len());
        if wr.write_all(chunk.as_bytes()).await.is_err() || wr.flush().await.is_err() {
            return match tokio::time::timeout(Duration::from_secs(5), &mut answer).await {
                Ok(Ok(w)) => w,
                _ => "broken".into(),
            };
        }
        with(s, |sh| sh.live_frames += n);
        tokio::select! {
            r = &mut answer => return r.unwrap_or_else(|_| "reader".into()),
            _ = tokio::time::sleep(Duration::from_millis(1000)) => {}
            _ = stop.changed() => {}
        }
    }
}
