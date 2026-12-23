//! The client and the service against a fake Tesla over real TLS 1.3 and HTTP/2 on this machine (no other
//! network). Tokens, VINs and positions are made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Fake, MemSink, VIN_A, vault};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tesla::invoices::Way;
use tesla::{AccountState, ApiError, AuthError, Client, Http, HttpError, Options, Redirect, Secret, Service, Tesla};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const NOW: u64 = 1_800_000_000_000;

fn http(f: &Fake) -> Arc<Http> {
    Arc::new(Http::new(f.endpoints(), None).unwrap())
}

#[tokio::test]
async fn refresh_rotates_and_a_used_token_is_refused() {
    let f = Fake::start(true).await;
    f.add_refresh("made-up-refresh-0");
    let h = http(&f);
    let t = tesla::auth::refresh(&h, &Secret::new("made-up-refresh-0")).await.unwrap();
    assert_eq!(t.access.expose(), "fake-access-1");
    assert_eq!(t.refresh.as_ref().unwrap().expose(), "fake-refresh-1");
    assert_eq!(t.expires_in_s, 28_800);
    // Single use.
    let again = tesla::auth::refresh(&h, &Secret::new("made-up-refresh-0")).await;
    assert_eq!(again.unwrap_err(), AuthError::Refused);
    let seen = f.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].version, "HTTP/2.0");
    assert!(seen[0].user_agent.starts_with("SentryMate/"));
    assert!(seen[0].body.contains("grant_type=refresh_token"));
    assert!(seen[0].body.contains("scope=openid%20email%20offline_access"));
    assert!(seen[0].bearer.is_none());
}

#[tokio::test]
async fn reads_over_http2_only_on_the_allowed_paths() {
    let f = Fake::start(true).await;
    f.add_refresh("r0");
    let h = http(&f);
    let t = tesla::auth::refresh(&h, &Secret::new("r0")).await.unwrap();
    let c = Client::new(h.clone());
    let cars = c.products(&t.access).await.unwrap();
    assert_eq!(cars.len(), 2);
    assert_eq!(cars[0].id, "1001");
    assert_eq!(cars[0].vehicle_id.as_deref(), Some("501"));
    assert_eq!(cars[0].vin.as_ref().unwrap().expose(), VIN_A);
    let data = c.vehicle_data(&t.access, "1001", true).await.unwrap();
    assert_eq!(data["vehicle_state"]["car_version"], "2026.32.5 0123456789ab");
    // An asleep car answers 408 and is not woken.
    assert_eq!(c.vehicle_data(&t.access, "1002", false).await.unwrap_err(), ApiError::Unavailable);
    // Ids are digits only: nothing else can be put into a path.
    assert_eq!(c.vehicle_data(&t.access, "1001/wake_up", false).await.unwrap_err(), ApiError::NotFound);
    assert_eq!(c.products(&Secret::new("wrong")).await.unwrap_err(), ApiError::Unauthorized);
    let seen = f.seen();
    for s in &seen {
        let allowed = s.path == "/oauth2/v3/token"
            || s.path == "/api/1/products"
            || (s.path.starts_with("/api/1/vehicles/") && s.path.ends_with("/vehicle_data"));
        assert!(allowed, "unexpected path {}", s.path);
        assert!(!s.path.contains("wake") && !s.path.contains("command"));
    }
    let q: Vec<&str> = seen.iter().filter(|s| s.path.ends_with("/vehicle_data")).map(|s| s.query.as_str()).collect();
    assert!(q[0].ends_with("vehicle_state%3Blocation_data"), "{}", q[0]);
    assert!(!q[1].contains("location_data"));
    // One HTTP/2 connection carried them all.
    assert!(h.requests() >= 5);
}

/// A relay to `port` on this machine whose first connections can be silenced: they stay open and what is written to
/// them goes nowhere, as over a link that was lost without a word. Its port, and how many of its connections are
/// silent.
async fn relay(port: u16) -> (u16, Arc<AtomicUsize>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let own = l.local_addr().unwrap().port();
    let silent = Arc::new(AtomicUsize::new(0));
    let dead = silent.clone();
    tokio::spawn(async move {
        let mut n = 0;
        while let Ok((client, _)) = l.accept().await {
            let server = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let (cr, cw) = client.into_split();
            let (sr, sw) = server.into_split();
            for (mut from, mut to) in [(cr, sw), (sr, cw)] {
                let dead = dead.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(got @ 1..) = from.read(&mut buf).await {
                        if n >= dead.load(Ordering::SeqCst) && to.write_all(&buf[..got]).await.is_err() {
                            return;
                        }
                    }
                });
            }
            n += 1;
        }
    });
    (own, silent)
}

/// A link lost without a word: the read that finds it out gets its answer over a new connection, and what may be sent
/// only once is not sent again by itself but works at the next try.
#[tokio::test]
async fn a_dead_connection_is_let_go_and_a_read_asked_again() {
    let f = Fake::start(true).await;
    f.add_refresh("r0");
    let (port, silent) = relay(f.port).await;
    let e = tesla::Endpoints::fake("localhost", port, None, &f.pem);
    let h = Arc::new(Http::new(e, None).unwrap().with_request_timeout(Duration::from_secs(2)));
    let t = tesla::auth::refresh(&h, &Secret::new("r0")).await.unwrap();
    let c = Client::new(h.clone());
    assert_eq!(c.products(&t.access).await.unwrap().len(), 2);

    silent.store(1, Ordering::SeqCst);
    assert_eq!(c.products(&t.access).await.unwrap().len(), 2, "asked again on a new connection");
    assert_eq!(f.seen().iter().filter(|s| s.path == "/api/1/products").count(), 2);

    // a refresh token counts once: not sent again by itself
    silent.store(2, Ordering::SeqCst);
    let asked = h.requests();
    let r = t.refresh.unwrap();
    let e = tesla::auth::refresh(&h, &r).await.unwrap_err();
    assert_eq!(e, AuthError::Unreachable(HttpError::Timeout));
    assert_eq!(h.requests(), asked + 1);
    tesla::auth::refresh(&h, &r).await.expect("the next one goes over a new connection");
}

#[tokio::test]
async fn redirects_are_not_followed_and_big_answers_are_refused() {
    let f = Fake::start(true).await;
    f.add_refresh("r0");
    let h = http(&f);
    let t = tesla::auth::refresh(&h, &Secret::new("r0")).await.unwrap();
    let c = Client::new(h);
    f.can("/api/1/products", 302, vec![("location", "https://evil.example/".into())], String::new());
    assert_eq!(c.products(&t.access).await.unwrap_err(), ApiError::Redirect { status: 302 });
    assert!(!f.seen().iter().any(|s| s.path == "/"), "the redirect was followed");
    let big = format!("{{\"response\": [\"{}\"]}}", "x".repeat(300 * 1024));
    f.can("/api/1/products", 200, vec![], big);
    assert_eq!(c.products(&t.access).await.unwrap_err(), ApiError::Http(HttpError::TooLarge));
    f.can("/api/1/products", 429, vec![("retry-after", "120".into())], String::new());
    assert_eq!(c.products(&t.access).await.unwrap_err(), ApiError::RateLimited { retry_after_s: Some(120) });
    f.can("/api/1/products", 412, vec![], "{\"error\":\"Endpoint is only available on fleetapi\"}".into());
    assert_eq!(c.products(&t.access).await.unwrap_err(), ApiError::EndpointGone);
    f.can("/api/1/products", 503, vec![], "oops".into());
    let e = c.products(&t.access).await.unwrap_err();
    assert_eq!(e, ApiError::Tesla { status: 503 });
    // The connection still works after all that.
    assert_eq!(c.products(&t.access).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_server_without_http2_is_refused() {
    let f = Fake::start(false).await;
    let h = http(&f);
    let e = tesla::auth::refresh(&h, &Secret::new("r0")).await.unwrap_err();
    assert_eq!(e, AuthError::Unreachable(HttpError::NoHttp2));
}

#[tokio::test]
async fn an_untrusted_certificate_is_refused() {
    let f = Fake::start(true).await;
    let other = Fake::start(true).await;
    // Trusts the other fake's certificate only.
    let e = tesla::Endpoints::fake("localhost", f.port, None, &other.pem);
    let h = Http::new(e, None).unwrap();
    let err = tesla::auth::refresh(&h, &Secret::new("r0")).await.unwrap_err();
    assert_eq!(err, AuthError::Unreachable(HttpError::Tls));
    assert!(f.seen().is_empty());
}

fn service(f: &Fake, data: &std::path::Path, v: Arc<vault::Vault>) -> (Service<MemSink>, Arc<MemSink>) {
    let sink = Arc::new(MemSink::default());
    let s = Service::new(data, v, sink.clone(), Options::default().with_endpoints(f.endpoints()));
    (s, sink)
}

#[tokio::test]
async fn no_account_no_connection() {
    let f = Fake::start(true).await;
    let (_t, data, v) = vault();
    let (s, _) = service(&f, &data, v);
    s.start();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(s.clients_built(), 0);
    assert!(s.accounts().is_empty());
    assert!(s.hosts().is_empty());
    assert!(s.status().is_empty());
    assert!(f.seen().is_empty());
}

/// Signing in at Tesla again gives an account whose sign-in stopped working its new tokens; it keeps its name, its
/// cars and their matches.
#[tokio::test]
async fn signing_in_again_repairs_an_account_tesla_refused() {
    let f = Fake::start(true).await;
    let (_t, data, v) = vault();
    let (s, _) = service(&f, &data, v);
    f.add_refresh("r0");
    let a = s.add_with_refresh_token("Mine", tesla::Region::Global, Secret::new("r0"), NOW).await.unwrap();
    // (its poller stopped: it would read with the tokens that still work here)
    s.stop();
    let refused = |a: &mut tesla::Account| {
        a.state = AccountState::SignInNeeded;
        a.cars[0].matched = Some(tesla::Match::LeaveOut);
    };
    s.store().update(&a.id, None, |a, _| refused(a)).unwrap();
    f.add_refresh("r1");
    let b = s.add_with_refresh_token("Again", tesla::Region::Global, Secret::new("r1"), NOW).await.unwrap();
    assert_eq!((b.id.as_str(), b.label.as_str(), b.state), (a.id.as_str(), "Mine", AccountState::Ok));
    assert_eq!(b.cars[0].matched, Some(tesla::Match::LeaveOut));
    assert_eq!(s.store().ids(), vec![a.id.clone()], "no second account");
    assert!(s.running(&a.id));
    assert_eq!(s.store().credentials(&a.id).unwrap().refresh.expose(), "fake-refresh-2");
    s.stop();
}

/// A token of another Tesla account is not put in place of an account's own.
#[tokio::test]
async fn a_token_of_another_account_is_not_taken() {
    let f = Fake::start(true).await;
    let (_t, data, v) = vault();
    let (s, _) = service(&f, &data, v);
    f.add_refresh("r0");
    let a = s.add_with_refresh_token("Mine", tesla::Region::Global, Secret::new("r0"), NOW).await.unwrap();
    s.stop();
    let own = f.state.lock().unwrap().products.clone();
    f.state.lock().unwrap().products =
        json!([{"id": 2001, "id_s": "2001", "vehicle_id": 601, "vin": "5YJ3E1EB0PF000003", "state": "asleep"}]);
    f.add_refresh("r1");
    let version = s.account(&a.id).unwrap().version;
    let e = s.replace_token(&a.id, version, Secret::new("r1"), NOW).await.unwrap_err();
    assert_eq!(e.code(), "other_account");
    assert_eq!(s.store().credentials(&a.id).unwrap().refresh.expose(), "fake-refresh-1");
    assert_eq!(s.account(&a.id).unwrap().version, version);
    // its own cars, one fewer: taken
    f.state.lock().unwrap().products = json!([own[2]]);
    f.add_refresh("r2");
    s.replace_token(&a.id, version, Secret::new("r2"), NOW).await.unwrap();
    assert_eq!(s.store().credentials(&a.id).unwrap().refresh.expose(), "fake-refresh-3");
    s.stop();
}

#[tokio::test]
async fn sign_in_by_pasting_the_callback_address() {
    let f = Fake::start(true).await;
    let (_t, data, v) = vault();
    let (s, _) = service(&f, &data, v);
    let started = s.sign_in_start(tesla::Region::Global, Redirect::App, NOW).unwrap();
    assert!(started.url.starts_with(&format!("https://localhost:{}/oauth2/v3/authorize?client_id=ownerapi&", f.port)));
    assert_eq!(started.expires_ms, NOW + tesla::auth::SIGN_IN_TTL_MS);
    // Starting a sign-in contacts nobody.
    assert!(f.seen().is_empty());
    assert_eq!(s.clients_built(), 0);
    let q = |k: &str| {
        let v = started.url.split(&format!("{k}=")).nth(1).unwrap().split('&').next().unwrap();
        percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned()
    };
    let (state, challenge) = (q("state"), q("code_challenge"));
    f.state.lock().unwrap().code = Some(("made-up-code".into(), challenge));
    let issuer = format!("https%3A%2F%2Flocalhost%3A{}%2Foauth2%2Fv3", f.port);
    let st = percent_encoding::utf8_percent_encode(&state, percent_encoding::NON_ALPHANUMERIC);
    let pasted = format!("tesla://auth/callback?code=made-up-code&state={st}&issuer={issuer}");

    // A wrong paste keeps the sign-in open.
    let e = s.sign_in_finish(&started.id, "tesla://auth/callback?code=x&state=other", "Mine", NOW).await.unwrap_err();
    assert_eq!(e.code(), "invalid");
    let e = s.sign_in_finish("si_nope", &pasted, "Mine", NOW).await.unwrap_err();
    assert_eq!(e.code(), "no_such_sign_in");
    let a = s.sign_in_finish(&started.id, &pasted, "Mine", NOW + 1_000).await.unwrap();
    assert_eq!(a.label, "Mine");
    assert_eq!(s.store().credentials(&a.id).unwrap().refresh.expose(), "fake-refresh-1");
    // Used once.
    let e = s.sign_in_finish(&started.id, &pasted, "Mine", NOW + 2_000).await.unwrap_err();
    assert_eq!(e.code(), "no_such_sign_in");
    // An expired one.
    let late = s.sign_in_start(tesla::Region::Global, Redirect::App, NOW).unwrap();
    let e = s.sign_in_finish(&late.id, &pasted, "x", NOW + tesla::auth::SIGN_IN_TTL_MS + 1).await.unwrap_err();
    assert_eq!(e.code(), "no_such_sign_in");
    let token_posts = f.seen().iter().filter(|x| x.path == "/oauth2/v3/token").count();
    assert_eq!(token_posts, 1);
    let body = &f.seen()[0].body;
    assert!(body.contains("grant_type=authorization_code") && body.contains("code_verifier="));
    assert!(body.contains("redirect_uri=tesla%3A%2F%2Fauth%2Fcallback"));
    s.stop();
}

#[tokio::test]
async fn a_refresh_answer_without_a_new_token_keeps_the_old_one() {
    let f = Fake::start(true).await;
    f.add_refresh("made-up-refresh-0");
    {
        let mut st = f.state.lock().unwrap();
        st.omit_refresh = true;
        st.products = json!([]);
    }
    let (_t, data, v) = vault();
    let (s, _) = service(&f, &data, v);
    let a =
        s.add_with_refresh_token("Solo", tesla::Region::Global, Secret::new("made-up-refresh-0"), NOW).await.unwrap();
    assert!(a.cars.is_empty());
    assert_eq!(s.store().credentials(&a.id).unwrap().refresh.expose(), "made-up-refresh-0");
    s.stop();
}

#[tokio::test]
async fn charging_history_and_an_invoice_pdf_over_http2() {
    let f = Fake::start(true).await;
    f.add_refresh("r0");
    let h = http(&f);
    let t = tesla::auth::refresh(&h, &Secret::new("r0")).await.unwrap();
    let c = Client::new(h.clone());
    let page = json!({"data": [{"sessionId": 42, "vin": VIN_A, "siteLocationName": "Made-up Supercharger",
        "chargeStartDateTime": "2026-07-27T11:43:45-07:00", "chargeStopDateTime": "2026-07-27T12:08:35-07:00",
        "fees": [{"feeType": "CHARGING", "currencyCode": "USD", "rateBase": 0.46, "usageBase": 40, "totalDue": 18.4,
                  "netDue": 18.4, "uom": "kwh"}],
        "invoices": [{"fileName": "MADE-UP.pdf", "contentId": "made-up-42"}]}]});
    f.can("/mobile-app/charging/history", 200, vec![], page.to_string());
    let vin = tesla::FullVin::new(VIN_A);
    let p = c.charging_history(&t.access, &vin, Way::PageNo, 0).await.unwrap();
    assert_eq!((p.records, p.sessions[0].total), (1, Some(18.4)));
    f.can(
        "/mobile-app/charging/invoice/made-up-42",
        200,
        vec![("content-type", "application/pdf".into())],
        "%PDF-1.4 made up".into(),
    );
    let pdf = c.invoice_pdf(&t.access, "made-up-42", Some(&vin)).await.unwrap();
    assert!(pdf.starts_with(b"%PDF-"));
    // not a PDF: not taken
    f.can("/mobile-app/charging/invoice/made-up-43", 200, vec![], "<html>sign in</html>".into());
    assert_eq!(c.invoice_pdf(&t.access, "made-up-43", None).await.unwrap_err(), ApiError::BadAnswer);
    // a refused history is the API's error, never a wake or anything else
    f.can("/mobile-app/charging/history", 403, vec![], String::new());
    assert_eq!(c.charging_history(&t.access, &vin, Way::PageNo, 1).await.unwrap_err(), ApiError::Forbidden);
    let seen = f.seen();
    let hist: Vec<_> = seen.iter().filter(|s| s.path == "/mobile-app/charging/history").collect();
    assert_eq!(hist.len(), 2);
    assert!(hist[0].query.contains("pageNo=0") && hist[0].query.contains("operationName=getChargingHistoryV2"));
    assert_eq!(hist[0].bearer.as_deref(), Some(t.access.expose()));
    assert!(seen.iter().all(|s| s.method == "GET" || s.path == "/oauth2/v3/token"));
    assert!(seen.iter().all(|s| !s.path.contains("wake") && !s.path.contains("command")));
}

/// The GraphQL query for a page of the history: Tesla's own operation, as JSON, with the token, the VIN only in the
/// address. An answer that tells of errors is none.
#[tokio::test]
async fn a_history_page_over_graphql() {
    let f = Fake::start(true).await;
    f.add_refresh("r0");
    let h = http(&f);
    let t = tesla::auth::refresh(&h, &Secret::new("r0")).await.unwrap();
    let c = Client::new(h.clone());
    let vin = tesla::FullVin::new(VIN_A);
    let history = json!({"data": [{"sessionId": 42, "vin": VIN_A, "chargeStartDateTime": "2026-07-27T11:43:45-07:00"}],
        "totalResults": 60, "hasMoreData": true, "pageNumber": 2});
    f.can("/graphql", 200, vec![], json!({"data": {"me": {"charging": {"historyV2": history}}}}).to_string());
    let p = c.charging_history(&t.access, &vin, Way::Graphql, 2).await.unwrap();
    assert_eq!((p.sessions[0].id.as_str(), p.total, p.more), ("42", Some(60), Some(true)));
    f.can("/graphql", 200, vec![], json!({"data": null, "errors": [{"message": "Made-up error"}]}).to_string());
    assert_eq!(c.charging_history(&t.access, &vin, Way::Graphql, 1).await.unwrap_err(), ApiError::BadAnswer);
    let seen = f.seen();
    let sent: Vec<_> = seen.iter().filter(|s| s.path == "/graphql").collect();
    assert_eq!((sent.len(), sent[0].method.as_str()), (2, "POST"));
    assert_eq!(sent[0].bearer.as_deref(), Some(t.access.expose()));
    assert!(sent[0].query.contains(VIN_A) && sent[0].query.contains("operationName=getChargingHistoryV2"));
    let body: serde_json::Value = serde_json::from_str(&sent[0].body).unwrap();
    assert_eq!(body["variables"], json!({"sortBy": "start_datetime", "sortOrder": "DESC", "pageNumber": 2}));
    assert!(body["query"].as_str().unwrap().starts_with("query getChargingHistoryV2("));
    assert!(!sent[0].body.contains(VIN_A));
}
