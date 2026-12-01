//! A fake Wall Connector on this machine: plain HTTP/1.1 on a free port, made-up JSON for each of the four reads,
//! in either of two firmware shapes, or as a Gen 2-like device (404), a slow one (no answer), a redirect or an
//! answer too large. Every request it gets is written down (method and path), so a test can check that only the
//! four `GET`s were sent.

#![allow(dead_code, clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// How the fake answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The field names of one firmware (`currentA_a`, `grid_hz`, flags as `true`).
    FirmwareA,
    /// Another's (`current_a_a`, `grid_freq_hz`, flags as `1`, numbers as strings, a field unknown here).
    FirmwareB,
    /// Vitals with every field missing (`{}`).
    Empty,
    /// The real vitals of a North American Gen 3 Wall Connector charging at 48 A on one phase (`fixtures/`), and its
    /// part number `1457768-02-H`, whatever else the scene says.
    NorthAmerica,
    /// Vitals that look three phase while a car charges (three supply voltages near 240 V, three currents above 1 A, the
    /// car at 32 A; idle while the scene is not charging) with the North American part number `1457768-02-H`: the
    /// part number alone makes them one phase.
    NorthAmericaLooksThreePhase,
    /// The same vitals with another part number (`TEST-PART-01`): three phases.
    LooksThreePhase,
    /// 404 for every path (no API: a Gen 2-like device).
    NotFound,
    /// Takes the connection and never answers.
    Silent,
    /// `302` to somewhere else.
    Redirect,
    /// A body larger than the cap.
    Huge,
}

#[derive(Debug, Clone)]
pub struct Scene {
    pub mode: Mode,
    /// A car plugged in, and the contactor closed.
    pub plugged: bool,
    pub charging: bool,
    pub amps: f64,
    pub session_wh: f64,
    /// The connector's `session_s`: how long its session has gone on.
    pub session_s: u64,
    pub handle_c: f64,
    pub foldbacks: u64,
    pub alerts: Vec<String>,
}

impl Default for Scene {
    fn default() -> Self {
        Scene {
            mode: Mode::FirmwareA,
            plugged: false,
            charging: false,
            amps: 32.0,
            session_wh: 0.0,
            session_s: 0,
            handle_c: 24.5,
            foldbacks: 0,
            alerts: Vec::new(),
        }
    }
}

pub struct Fake {
    pub port: u16,
    pub scene: Arc<Mutex<Scene>>,
    /// `METHOD path` of every request, in order.
    pub requests: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    pub fn set(&self, f: impl FnOnce(&mut Scene)) {
        f(&mut self.scene.lock().unwrap());
    }

    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

fn body(s: &Scene, path: &str) -> (u16, String) {
    if s.mode == Mode::NotFound {
        return (404, "<html><body>Not Found</body></html>".into());
    }
    if s.mode == Mode::Huge {
        return (200, format!("{{\"pad\": \"{}\"}}", "x".repeat(200_000)));
    }
    let on = |b: bool| if s.mode == Mode::FirmwareB { if b { "1" } else { "0" }.to_string() } else { b.to_string() };
    let amps = if s.charging { s.amps } else { 0.0 };
    match path {
        "/api/1/vitals" if s.mode == Mode::NorthAmerica => {
            (200, include_str!("../fixtures/gen3_north_america_48a_vitals.json").into())
        }
        "/api/1/version" if s.mode == Mode::NorthAmerica => (
            200,
            r#"{"firmware_version": "99.1.0-test", "part_number": "1457768-02-H", "serial_number": "WC-TEST-0001"}"#
                .into(),
        ),
        "/api/1/vitals" if matches!(s.mode, Mode::NorthAmericaLooksThreePhase | Mode::LooksThreePhase) => (
            200,
            if s.charging {
                r#"{"contactor_closed": true, "vehicle_connected": true, "session_s": 60, "grid_v": 240.0,
                    "grid_hz": 60.0, "vehicle_current_a": 32.0, "currentA_a": 32.0, "currentB_a": 31.0,
                    "currentC_a": 30.0, "currentN_a": 0.5, "voltageA_v": 240.0, "voltageB_v": 241.0,
                    "voltageC_v": 239.0, "session_energy_wh": 100, "uptime_s": 86400}"#
            } else {
                r#"{"contactor_closed": false, "vehicle_connected": false, "session_s": 0, "grid_v": 240.0,
                    "grid_hz": 60.0, "vehicle_current_a": 0.0, "currentA_a": 0.0, "currentB_a": 0.0,
                    "currentC_a": 0.0, "currentN_a": 0.0, "voltageA_v": 240.0, "voltageB_v": 241.0,
                    "voltageC_v": 239.0, "session_energy_wh": 0, "uptime_s": 86400}"#
            }
            .into(),
        ),
        "/api/1/version" if s.mode == Mode::NorthAmericaLooksThreePhase => (
            200,
            r#"{"firmware_version": "99.1.0-test", "part_number": "1457768-02-H", "serial_number": "WC-TEST-0001"}"#
                .into(),
        ),
        "/api/1/vitals" if s.mode == Mode::Empty => (200, "{}".into()),
        "/api/1/vitals" if s.mode == Mode::FirmwareB => (
            200,
            format!(
                r#"{{"contactor_closed": {}, "vehicle_connected": {}, "session_s": "{}", "grid_v": "240.4",
                    "grid_freq_hz": 60.01, "vehicle_current_a": "{amps}", "current_a_a": {amps}, "current_b_a": {amps},
                    "current_c_a": 0.0, "current_n_a": 0.0, "voltage_a_v": 120.1, "voltage_b_v": 120.3,
                    "voltage_c_v": 0.0, "pcba_temp_c": 41.2, "handle_temp_c": {}, "mcu_temp_c": 38.0,
                    "uptime_s": 86400, "session_energy_wh": "{}", "evse_state": 11, "current_alerts": {},
                    "a_field_from_newer_firmware": 7}}"#,
                on(s.charging),
                on(s.plugged || s.charging),
                s.session_s,
                s.handle_c,
                s.session_wh,
                serde_json::to_string(&s.alerts).unwrap()
            ),
        ),
        "/api/1/vitals" => (
            200,
            format!(
                r#"{{"contactor_closed": {}, "vehicle_connected": {}, "session_s": {}, "grid_v": 240.4,
                    "grid_hz": 60.01, "vehicle_current_a": {amps}, "currentA_a": {amps}, "currentB_a": {amps},
                    "currentC_a": 0.0, "currentN_a": 0.0, "voltageA_v": 120.1, "voltageB_v": 120.3,
                    "voltageC_v": 0.0, "relay_coil_v": 11.9, "pcba_temp_c": 41.2, "handle_temp_c": {},
                    "mcu_temp_c": 38.0, "uptime_s": 86400, "input_thermopile_uv": -170, "prox_v": 1.9,
                    "pilot_high_v": 8.9, "pilot_low_v": -11.9, "session_energy_wh": {}, "config_status": 5,
                    "evse_state": 11, "current_alerts": {}}}"#,
                on(s.charging),
                on(s.plugged || s.charging),
                s.session_s,
                s.handle_c,
                s.session_wh,
                serde_json::to_string(&s.alerts).unwrap()
            ),
        ),
        "/api/1/lifetime" => (
            200,
            format!(
                r#"{{"contactor_cycles": 915, "contactor_cycles_loaded": 40, "alert_count": 3,
                    "thermal_foldbacks": {}, "avg_startup_temp": 21.5, "charge_starts": 912, "energy_wh": 8123400,
                    "connector_cycles": 388, "uptime_s": 31536000, "charging_time_s": 3600000}}"#,
                s.foldbacks
            ),
        ),
        "/api/1/version" => (
            200,
            r#"{"firmware_version": "99.1.0-test", "part_number": "TEST-PART-01", "serial_number": "WC-TEST-0001"}"#
                .into(),
        ),
        "/api/1/wifi_status" => (
            200,
            r#"{"wifi_ssid": "dGVzdC1uZXQ=", "wifi_signal_strength": 72, "wifi_rssi": -58, "wifi_snr": 31,
                "wifi_connected": true, "internet": true}"#
                .into(),
        ),
        _ => (404, "not found".into()),
    }
}

/// Starts a fake on 127.0.0.1.
pub async fn start(scene: Scene) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let scene = Arc::new(Mutex::new(scene));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (sc, rq) = (scene.clone(), requests.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let (sc, rq) = (sc.clone(), rq.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let line = head.lines().next().unwrap_or("").to_string();
                let mut parts = line.split(' ');
                let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
                rq.lock().unwrap().push(format!("{method} {path}"));
                let s = sc.lock().unwrap().clone();
                if s.mode == Mode::Silent {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    return;
                }
                let resp = if s.mode == Mode::Redirect {
                    "HTTP/1.1 302 Found\r\nLocation: http://192.0.2.99/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                } else {
                    let (status, b) = body(&s, &path);
                    let reason = if status == 200 { "OK" } else { "Not Found" };
                    format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                        b.len()
                    )
                };
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Fake { port, scene, requests }
}

/// A vault in a temporary folder.
pub fn vault() -> (tempfile::TempDir, std::path::PathBuf, Arc<vault::Vault>) {
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &t.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    (t, data, Arc::new(v))
}

/// Fast pacing for tests.
pub fn fast() -> wallconnector::Pace {
    wallconnector::Pace {
        active: Duration::from_millis(40),
        idle: Duration::from_millis(80),
        slow: Duration::from_secs(3600),
        wifi: Duration::from_secs(3600),
        backoff_min: Duration::from_millis(30),
        backoff_max: Duration::from_millis(120),
        no_api: Duration::from_millis(200),
    }
}

/// Options for a fake at `port`, with short timeouts.
pub fn options(port: u16) -> wallconnector::Options {
    wallconnector::Options {
        http: wallconnector::Http::new(
            port,
            wallconnector::Timeouts { connect: Duration::from_millis(500), request: Duration::from_millis(600) },
        ),
        pace: fast(),
    }
}

/// Waits up to 5 s for `f` to hold.
pub async fn until(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..250 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}
