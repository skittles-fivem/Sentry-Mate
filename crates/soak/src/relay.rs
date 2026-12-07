//! A loopback relay for the headless browser: Chromium cannot choose the address it connects from, and the server
//! counts its connections ([`crate::watch::SERVER_MAX_PER_ADDRESS`]) and its request rate per client address, so a
//! browser on 127.0.0.1 would share them with the run's own client. The relay listens on 127.0.0.1 (a free port) and
//! passes each connection the browser makes on to the server's web port from an address of its own, bytes as they are
//! (the TLS is the browser's own with the server), at most `at_once` connections at a time: one more waits in the
//! listener's queue until one ends, never refused. A connection the server does not take (a restart) is closed at
//! once, as the server's own refusal would be seen.

use crate::util::{Res, Stop};
use std::net::Ipv4Addr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

pub struct Relay {
    listener: TcpListener,
    /// The port the browser opens (`https://127.0.0.1:<port>`).
    pub port: u16,
}

impl Relay {
    pub async fn bind() -> Res<Relay> {
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| format!("relay: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("relay: {e}"))?.port();
        Ok(Relay { listener, port })
    }

    /// The browser's origin through the relay.
    pub fn origin(&self) -> String {
        format!("https://127.0.0.1:{}", self.port)
    }

    /// Relays until the run stops; every relayed connection is closed then.
    pub async fn run(self, server_port: u16, src: Ipv4Addr, at_once: usize, mut stop: Stop) {
        let permits = Arc::new(Semaphore::new(at_once));
        let mut conns = tokio::task::JoinSet::new();
        loop {
            if crate::util::stopped(&stop) {
                break;
            }
            let permit = tokio::select! {
                p = permits.clone().acquire_owned() => match p { Ok(p) => p, Err(_) => break },
                _ = stop.changed() => break,
            };
            let client = tokio::select! {
                a = self.listener.accept() => match a {
                    Ok((c, _)) => c,
                    Err(_) => {
                        // (out of descriptors, say: a moment, then again)
                        if crate::util::nap(&mut stop, std::time::Duration::from_millis(100)).await {
                            break;
                        }
                        continue;
                    }
                },
                _ = stop.changed() => break,
            };
            while conns.try_join_next().is_some() {}
            conns.spawn(async move {
                let _permit = permit;
                let Ok(mut server) = crate::http::tcp_from(Some(src), server_port).await else { return };
                let mut client = client;
                let _ = client.set_nodelay(true);
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            });
        }
        conns.abort_all();
    }
}
