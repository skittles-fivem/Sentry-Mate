//! The real `sentry-mate serve` as a child process on localhost ports: started, stopped as `docker stop` stops it
//! (SIGTERM) or killed outright (SIGKILL), started again on the same data, its log kept in one file.

use crate::util::{Res, now_ms, utc};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};

pub struct Server {
    pub bin: PathBuf,
    pub data: PathBuf,
    pub keys: PathBuf,
    pub upload_port: u16,
    pub web_port: u16,
    pub log: PathBuf,
    pub rust_log: String,
    child: Option<Child>,
}

impl Server {
    pub fn new(bin: PathBuf, dir: &std::path::Path, upload_port: u16, web_port: u16, rust_log: &str) -> Server {
        Server {
            bin,
            data: dir.join("data"),
            keys: dir.join("keys"),
            upload_port,
            web_port,
            log: dir.join("server.log"),
            rust_log: rust_log.into(),
            child: None,
        }
    }

    /// A line in the server's log, so a reader sees where the run stopped or started it.
    pub fn note(&self, what: &str) {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log) {
            let _ = writeln!(f, "==== soak {}: {what}", utc(now_ms()));
        }
    }

    pub fn start(&mut self) -> Res<()> {
        std::fs::create_dir_all(&self.data).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&self.keys).map_err(|e| e.to_string())?;
        let f = std::fs::OpenOptions::new().create(true).append(true).open(&self.log).map_err(|e| e.to_string())?;
        let f2 = f.try_clone().map_err(|e| e.to_string())?;
        let mut c = Command::new(&self.bin);
        c.arg("--data")
            .arg(&self.data)
            .arg("--keys")
            .arg(&self.keys)
            .arg("--upload-port")
            .arg(self.upload_port.to_string())
            .arg("--web-port")
            .arg(self.web_port.to_string())
            .arg("serve")
            .arg("--bind")
            .arg("127.0.0.1")
            // (the image's mount check is for Docker volumes; these are plain folders)
            .env_remove("SENTRY_MATE_REQUIRE_MOUNTS")
            .env_remove("SENTRY_MATE_DATA")
            .env_remove("SENTRY_MATE_KEYS")
            .env_remove("SENTRY_MATE_DEV")
            .env("RUST_LOG", &self.rust_log)
            .env("TZ", "UTC")
            .stdin(Stdio::null())
            .stdout(Stdio::from(f))
            .stderr(Stdio::from(f2))
            .kill_on_drop(true);
        self.note("starting the server");
        self.child = Some(c.spawn().map_err(|e| format!("starting {}: {e}", self.bin.display()))?);
        Ok(())
    }

    /// Why the server is not running (`None`: it runs).
    pub fn exited(&mut self) -> Option<String> {
        match self.child.as_mut().map(Child::try_wait) {
            None => Some("not started".into()),
            Some(Ok(None)) => None,
            Some(Ok(Some(st))) => Some(format!("exited: {st}")),
            Some(Err(e)) => Some(format!("unknown: {e}")),
        }
    }

    /// Waits until both ports take connections.
    pub async fn wait_ready(&mut self, limit: Duration) -> Res<Duration> {
        let t0 = Instant::now();
        loop {
            if let Some(why) = self.exited() {
                return Err(format!("the server stopped while starting ({why}); its log ends:\n{}", self.log_tail(40)));
            }
            let up = tokio::net::TcpStream::connect(("127.0.0.1", self.upload_port)).await.is_ok();
            let web = tokio::net::TcpStream::connect(("127.0.0.1", self.web_port)).await.is_ok();
            if up && web {
                return Ok(t0.elapsed());
            }
            if t0.elapsed() > limit {
                return Err(format!(
                    "the server did not listen in {} s; its log ends:\n{}",
                    limit.as_secs(),
                    self.log_tail(40)
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Stops it: SIGTERM and up to two minutes for it to end (then SIGKILL), or SIGKILL at once. How long it took,
    /// and whether a graceful stop needed the kill.
    pub async fn stop(&mut self, kill: bool) -> (Duration, bool) {
        let t0 = Instant::now();
        let Some(mut ch) = self.child.take() else { return (t0.elapsed(), false) };
        self.note(if kill { "killing the server (SIGKILL)" } else { "stopping the server (SIGTERM)" });
        let mut needed_kill = false;
        if kill {
            let _ = ch.start_kill();
        } else if let Some(pid) = ch.id() {
            let _ = Command::new("kill").arg("-TERM").arg(pid.to_string()).status().await;
            if tokio::time::timeout(Duration::from_secs(120), ch.wait()).await.is_err() {
                self.note("the server did not stop in 120 s after SIGTERM: killed");
                needed_kill = true;
                let _ = ch.start_kill();
            }
        }
        let _ = ch.wait().await;
        (t0.elapsed(), needed_kill)
    }

    /// The last `lines` lines of the server's log.
    pub fn log_tail(&self, lines: usize) -> String {
        let Ok(mut f) = std::fs::File::open(&self.log) else { return String::new() };
        let len = f.metadata().map_or(0, |m| m.len());
        let from = len.saturating_sub(512 * 1024);
        if f.seek(SeekFrom::Start(from)).is_err() {
            return String::new();
        }
        let mut buf = Vec::new();
        let _ = f.read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf);
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }
}
