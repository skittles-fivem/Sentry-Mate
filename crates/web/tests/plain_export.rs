#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The export without encryption (`kind: plain_no_secrets`) through the real router: a seeded server with every
//! integration set up with made-up tokens and passwords, accounts with passwords, two-step sign-in, recovery codes and
//! sessions, CAN Bridge upload tokens, its TLS key and the database's name key; the file made, downloaded, and scanned
//! for every one of those secrets (none may be in it, in any form: the token, its hash, the key's bytes). Then the
//! file restored on a new server: no recovery key, the first admin made there, the other accounts "password
//! needed", the integrations off, the notice of what to add again.

use base64::Engine as _;
use serde_json::{Value, json};
use sha2::Digest;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer, WATCH};

const APP: &str = env!("CARGO_PKG_VERSION");

const TESLA_REFRESH: &str = "made-up-tesla-refresh-EU-0f1e2d3c4b5a69788796a5b4c3d2e1f0";
const TESLA_ACCESS: &str = "made-up-tesla-access-eyJhbGciOiJub25lIn0.e30.c2lnbmF0dXJl";
const TESLAFI_TOKEN: &str = "madeupteslafitoken0123456789abcdef";
const TM_MQTT_PASSWORD: &str = "made-up-teslamate-mqtt-password-7731";
/// A built-in broker login's password hash (made up).
const BROKER_LOGIN_SHA256: &str = "5eed00000000000000000000000000000000000000000000000000000000c0de";
const TM_DB_PASSWORD: &str = "made-up-teslamate-db-password-4402";
const BROKER_PASSWORD: &str = "made-up-broker-password-9150";
const GEOCODE_KEY: &str = "madeupgeocodeapikey5521";
const TM_BACKUP_ACCESS: &str = "made-up-teslamate-backup-access-token-1186";
const TM_BACKUP_REFRESH: &str = "made-up-teslamate-backup-refresh-token-2297";
const VIN: &str = "5YJ3E1EA0PF000321";
const HA_PASSWORD: &str = "madeuphapassword7340";
const HA_TOKEN: &str = "madeuphatoken5512";
const TILES_KEY: &str = "madeuptileskey8873";

fn code_now(s: &TestServer, secret: &[u8]) -> String {
    accounts::totp::code_for_step(secret, accounts::totp::step_at(s.clock_ms.load(Ordering::Relaxed)))
}

struct Old {
    s: TestServer,
    admin: Client,
    watch: Client,
    totp: Vec<u8>,
    recovery_codes: Vec<String>,
    upload_tokens: Vec<String>,
    _engine: engine::Engine,
}

/// The old server: its own folders, the move side on them, an engine on its database, everything set up.
async fn old_server() -> Old {
    let mut s = TestServer::start_with(|b| b).await;
    let (data, keys) = (s.dir.path().join("data"), s.dir.path().join("keys"));
    let v = s.app.vault.clone();
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let eng = engine::Engine::new(db.clone(), store, engine::Options { workers: 1, ..engine::Options::default() });
    let mut o = moving::Options::new(APP);
    o.min_free = 0;
    let site = Arc::new(web::moving::MoveSite::new(data.clone(), keys.clone(), APP).with_import_options(o));
    let e2 = eng.clone();
    s.restart(move |b| b.service(site).service(Arc::new(e2))).await;
    let mut admin = s.admin().await;
    let watch = s.watch(&mut admin, &[]).await;
    // two-step sign-in on for the admin: its secret and recovery codes
    let r = admin.post("/api/v1/me/two-step", json!({})).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let totp = accounts::totp::base32_decode(r.json()["secret"].as_str().unwrap()).unwrap();
    let code = code_now(&s, &totp);
    let r = admin.post("/api/v1/me/two-step/confirm", json!({ "password": ADMIN_PASSWORD, "code": code })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let recovery_codes =
        r.json()["recovery_codes"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().into()).collect();
    // CAN Bridge upload tokens
    let tokens = ingest::Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
    let mut upload_tokens = Vec::new();
    for car in ["Model Y", "Model 3"] {
        let (t, _) = tokens.create(car).await.unwrap();
        upload_tokens.push(t);
    }
    // the integrations, with made-up tokens and passwords, each through the store or the setting's own type, so the shape is the one the server writes
    let ta: tesla::Account = serde_json::from_value(json!({ "id": "", "label": "Family", "region": "global",
        "added_ms": 1, "version": 0 }))
    .unwrap();
    let creds = tesla::Credentials {
        refresh: tesla::Secret::new(TESLA_REFRESH),
        access: Some(tesla::Secret::new(TESLA_ACCESS)),
        access_expires_ms: 9,
    };
    assert_eq!(tesla::Store::new(&data, v.clone()).add(ta, &creds).unwrap().id, "ta1");
    // a TeslaFi account whose car is matched to car 7, tagged with this server's key
    let fi = teslafi::Store::new(&data, v.clone());
    let car = teslafi::AccountCar {
        vehicle: "fv1".into(),
        vin_prefix: Some(VIN[..11].to_string()),
        vin_tag: Some(fi.vin_tag(&tesla::FullVin::new(VIN))),
        model: Some('3'),
        year: Some(2023),
        display_name: None,
        matched: Some(teslafi::Match::Car { car: 7 }),
    };
    let a = teslafi::Account {
        id: String::new(),
        label: "Old logger".into(),
        added_ms: 1,
        version: 0,
        paused: false,
        time_zone: Some("UTC".into()),
        state: teslafi::AccountState::Ok,
        last_ok_ms: None,
        last_error: None,
        cars: vec![car],
    };
    assert_eq!(fi.add(a, &tesla::Secret::new(TESLAFI_TOKEN)).unwrap().id, "fa1");
    // a TeslaMate backup uploaded to import: its tokens table, and the same upload packed (the kept-pack format)
    std::fs::create_dir_all(data.join("web/imports/im1")).unwrap();
    v.write_file(&data.join("web/imports/im1/job"), "web/imports/im1/job", br#"{"kind":"teslamate","state":"done"}"#)
        .unwrap();
    let mut b = v.records(&data.join("web/imports/im1/backup"), "web/imports/im1/backup").unwrap();
    b.append(
        format!(
            "COPY private.tokens (id, access, refresh) FROM stdin;\n1\t{TM_BACKUP_ACCESS}\t{TM_BACKUP_REFRESH}\n\\.\n"
        )
        .as_bytes(),
    )
    .unwrap();
    drop(b);
    let mut packed = b"SMKPK\x01".to_vec();
    packed.extend_from_slice(&v.seal("web/imports/im1/backup.pack", TM_BACKUP_REFRESH.as_bytes()).unwrap());
    std::fs::write(data.join("web/imports/im1/backup.pack"), packed).unwrap();
    let tm = tmlocal::Config {
        version: 0,
        added_ms: 0,
        paused: false,
        mqtt: tmlocal::MqttConfig {
            host: "192.0.2.40".into(),
            username: Some("teslamate".into()),
            ..Default::default()
        },
        database: tmlocal::DbConfig { host: "192.0.2.40".into(), ..Default::default() },
        cars: Vec::new(),
    };
    tmlocal::Store::new(&data, v.clone())
        .put(
            0,
            tm,
            &tmlocal::Password::Set(tesla::Secret::new(TM_MQTT_PASSWORD)),
            &tmlocal::Password::Set(tesla::Secret::new(TM_DB_PASSWORD)),
            1,
        )
        .unwrap();
    let broker = web::resources::mqtt::Stored {
        settings: mqtt::Settings {
            enabled: true,
            broker: "192.0.2.41".into(),
            username: Some("sentry".into()),
            password: Some(BROKER_PASSWORD.into()),
            ..Default::default()
        },
        ha_url: Some(format!("https://ha-user:{HA_PASSWORD}@192.0.2.42/ha?token={HA_TOKEN}")),
        no_place_text: String::new(),
        version: 1,
    };
    db.set_setting(web::resources::mqtt::KEY, serde_json::to_value(&broker).unwrap()).unwrap();
    // the built-in MQTT broker on, with a login (its password's hash is a secret too)
    let built_in = web::resources::mqtt_broker::Stored {
        version: 2,
        enabled: true,
        next_id: 1,
        logins: vec![web::resources::mqtt_broker::StoredLogin {
            id: "b1".into(),
            name: "CAN Bridge".into(),
            username: "can-bridge".into(),
            password_sha256: BROKER_LOGIN_SHA256.into(),
            access: "bridge".into(),
            prefix: Some("screenmate".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    db.set_setting(web::resources::mqtt_broker::KEY, serde_json::to_value(&built_in).unwrap()).unwrap();
    let mut server = web::resources::settings::ServerSettings::default();
    server.geocode.url = Some(format!("https://geo.example/v1?key={GEOCODE_KEY}"));
    server.tiles.online_url = Some(format!("https://tiles.example/{{z}}/{{x}}/{{y}}.png?api_key={TILES_KEY}"));
    db.set_setting(web::resources::settings::KEY, serde_json::to_value(&server).unwrap()).unwrap();
    db.kv().put("drives", "c1/purpose/7", b"to the office").unwrap();
    // (the Pis' signed schedule lists: of pairings, which are left out too)
    db.kv().put(web::control::sched::NS, "c1", b"{}").unwrap();
    // car control's history, and what is of the pairing with a Sentry USB
    db.kv().put("car-commands", "c1/00497222", b"[]").unwrap();
    db.kv().put("car-links", "c1", b"{\"pairing\":\"made-up-pairing-6613\"}").unwrap();
    db.kv().put("car-pi-log", "c1/000001/0000000000", b"[]").unwrap();
    db.add_place(model::Place {
        id: 0,
        name: "Home".into(),
        kind: model::PlaceKind::Home,
        lat: 1.5,
        lon: 2.5,
        radius_m: 200.0,
        price: None,
    })
    .unwrap();
    std::fs::create_dir_all(data.join("can/k1")).unwrap();
    v.write_file(
        &data.join("can/k1/k1_20261108T100000Z_1.log.xz"),
        "can/k1/k1_20261108T100000Z_1.log.xz",
        b"made-up log bytes",
    )
    .unwrap();
    Old { s, admin, watch, totp, recovery_codes, upload_tokens, _engine: eng }
}

/// Every secret of the old server, as the bytes that must not be in the file (each also in hex and base64).
fn secrets_of(o: &Old) -> Vec<(String, Vec<u8>)> {
    let data = o.s.dir.path().join("data");
    let v = &o.s.app.vault;
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut add = |what: &str, b: &[u8]| {
        assert!(b.len() >= 8, "{what}: too short to look for");
        out.push((what.to_string(), b.to_vec()));
    };
    for t in [
        TESLA_REFRESH,
        TESLA_ACCESS,
        TESLAFI_TOKEN,
        TM_MQTT_PASSWORD,
        BROKER_LOGIN_SHA256,
        TM_DB_PASSWORD,
        BROKER_PASSWORD,
        GEOCODE_KEY,
        TM_BACKUP_ACCESS,
        TM_BACKUP_REFRESH,
        HA_PASSWORD,
        HA_TOKEN,
        TILES_KEY,
    ] {
        add(t, t.as_bytes());
    }
    add("the admin's password", ADMIN_PASSWORD.as_bytes());
    add("the watch account's password", web::testkit::WATCH_PASSWORD.as_bytes());
    add("the two-step secret", &o.totp);
    add("the two-step secret (base32)", accounts::totp::base32_encode(&o.totp).as_bytes());
    for c in &o.recovery_codes {
        add("a recovery code", c.as_bytes());
    }
    for t in &o.upload_tokens {
        add("an upload token", t.as_bytes());
        add("an upload token's hash", hex::encode(sha2::Sha256::digest(t.trim().as_bytes())).as_bytes());
    }
    // the accounts' own files: password hashes, the two-step secret, the recovery codes' salt and hashes
    for e in std::fs::read_dir(data.join("accounts")).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(id) = name.strip_prefix("account-").and_then(|n| n.strip_suffix(".sealed")) {
            let raw = v.read_file(&e.path(), &format!("accounts/{id}")).unwrap().unwrap();
            let j: Value = serde_json::from_slice(&raw).unwrap();
            add("a password hash", j["password"].as_str().unwrap().as_bytes());
            let salt_hash = j["password"].as_str().unwrap().rsplit('$').next().unwrap().to_string();
            add("a password hash's digest", salt_hash.as_bytes());
            add("a recovery salt", j["recovery_salt"].as_str().unwrap().as_bytes());
            for h in j["recovery"].as_array().unwrap() {
                add("a recovery code's hash", h.as_str().unwrap().as_bytes());
            }
        }
    }
    // the sessions' token hashes
    let mut sessions = 0;
    v.records_read(&data.join("accounts/sessions.journal"), "accounts/sessions")
        .unwrap()
        .read_all(|rec| {
            for line in rec.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
                if let Ok(j) = serde_json::from_slice::<Value>(line)
                    && let Some(h) = j["h"].as_str()
                {
                    out.push(("a session's hash".into(), h.as_bytes().to_vec()));
                    sessions += 1;
                }
            }
            Ok(())
        })
        .unwrap();
    assert!(sessions >= 2, "the sessions are looked for");
    // the TLS private key, as PEM and as its DER bytes
    let pem = v.read_file(&data.join("tls/key.sealed"), "tls/key").unwrap().unwrap();
    let pem = String::from_utf8(pem.to_vec()).unwrap();
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(&body).unwrap();
    out.push(("the TLS key (PEM)".into(), body.as_bytes()[..48].to_vec()));
    out.push(("the TLS key (DER)".into(), der[der.len() - 40..].to_vec()));
    // the database's name key (the last 32 bytes of its plaintext)
    let nk = v.read_file(&data.join("db/kv/names.key"), "db/kv/names.key").unwrap().unwrap();
    out.push(("the database's name key".into(), nk[nk.len() - 32..].to_vec()));
    // the vault file: its wrapped keys
    out.push(("vault.json".into(), std::fs::read(data.join(vault::VAULT_FILE)).unwrap()[..64].to_vec()));
    let mut forms = Vec::new();
    for (what, b) in out {
        forms.push((format!("{what} (hex)"), hex::encode(&b).into_bytes()));
        forms.push((format!("{what} (base64)"), base64::engine::general_purpose::STANDARD.encode(&b).into_bytes()));
        forms.push((what, b));
    }
    forms
}

fn find(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

async fn ready_export(o: &mut Old, kind: &str) -> Value {
    // a step whose code was not used yet
    o.s.advance(31_000);
    let code = code_now(&o.s, &o.totp);
    let r = o
        .admin
        .post("/api/v1/system/exports", json!({ "password": ADMIN_PASSWORD, "two_step": code, "kind": kind }))
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(r.json()["kind"], kind);
    let id = r.json()["id"].as_str().unwrap().to_string();
    for _ in 0..600 {
        let e = o.admin.get(&format!("/api/v1/system/exports/{id}")).await.json();
        match e["state"].as_str() {
            Some("ready") => return e,
            Some("preparing") => {
                if kind != "sealed" {
                    assert_eq!(e["progress"]["steps"], 4, "{e}");
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await
            }
            _ => panic!("{e}"),
        }
    }
    panic!("never ready");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_export_holds_no_secret_and_restores_on_a_new_server() {
    let mut o = old_server().await;
    // admins only; a watch account makes neither kind; an unknown kind is refused
    for kind in ["sealed", "plain_no_secrets"] {
        let r = o
            .watch
            .post("/api/v1/system/exports", json!({ "password": web::testkit::WATCH_PASSWORD, "kind": kind }))
            .await;
        assert_eq!(r.status, 403, "{}", r.text());
    }
    let r = o.admin.post("/api/v1/system/exports", json!({ "password": ADMIN_PASSWORD, "kind": "zip" })).await;
    assert_eq!((r.status, r.code()), (400, Some("bad_input".into())), "{}", r.text());
    // the same password and two-step check as the sealed one
    let r = o.admin.post("/api/v1/system/exports", json!({ "password": "not it", "kind": "plain_no_secrets" })).await;
    assert_eq!((r.status, r.code()), (403, Some("wrong_password".into())), "{}", r.text());

    let e = ready_export(&mut o, "plain_no_secrets").await;
    assert!(e["file_name"].as_str().unwrap().ends_with("-plain.tar"), "{e}");
    assert!(e["add_again"].as_array().unwrap().len() >= 4, "{e}");
    let url = e["url"].as_str().unwrap().to_string();
    let got = o.admin.get(&url).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.header("content-type"), Some("application/x-tar"));
    let file = got.body.clone();
    assert_eq!(file.len() as u64, e["size"].as_u64().unwrap());
    // a range, as a resumed download asks
    let part = o.admin.request("GET", &url, None, &[("Range", "bytes=1000-1999")]).await;
    assert_eq!(part.status, 206);
    assert_eq!(part.body, file[1000..2000]);
    // the same checksum, once worked out
    let mut sha = Value::Null;
    for _ in 0..200 {
        sha = o.admin.get(&format!("/api/v1/system/exports/{}", e["id"].as_str().unwrap())).await.json()["sha256"]
            .clone();
        if sha.is_string() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(sha, json!(hex::encode(sha2::Sha256::digest(&file))));

    // not one secret, in any form
    let secrets = secrets_of(&o);
    assert!(secrets.len() > 60, "{}", secrets.len());
    for (what, b) in &secrets {
        assert!(!find(&file, b), "{what} is in the plain export");
    }
    // what is kept: the history, places, settings without secrets, the logbook's notes, the audit
    assert!(find(&file, b"made-up log bytes"), "the CAN log");
    assert!(find(&file, b"to the office"), "the key/value store");
    assert!(find(&file, b"192.0.2.41"), "the MQTT settings, without the password");
    assert!(find(&file, b"Family") && find(&file, b"Old logger"), "the integrations' settings");
    assert!(find(&file, b"export-made") || find(&file, b"two-step"), "the audit log");
    // the import's job is carried, its uploads are not; the VIN tags are not
    assert!(find(&file, b"data/web/imports/im1/job"));
    assert!(!find(&file, b"data/web/imports/im1/backup"), "the TeslaMate backup upload");
    let old_tag =
        teslafi::Store::new(&o.s.dir.path().join("data"), o.s.app.vault.clone()).vin_tag(&tesla::FullVin::new(VIN));
    assert!(!find(&file, old_tag.as_bytes()), "a VIN tag keyed with the old server's key");
    let left = e["left_out"].to_string();
    assert!(left.contains("uploaded to import"), "{left}");
    assert!(!find(&file, b"made-up-pairing-6613"), "a car's link");
    assert!(find(&file, b"their own logs, links and schedule lists"), "and the manifest says so");
    // the audit says which kind was made
    let audit = o.admin.get("/api/v1/audit?action=export-made").await;
    assert!(audit.text().contains("plain_no_secrets"), "{}", audit.text());

    // the restore, on a new server: no recovery key, the admin made there
    // its own folders, as the real server's: what its first start made there is set aside at the switch
    let mut t = TestServer::start_with(|b| b).await;
    let (data, keys) = (t.dir.path().join("data"), t.dir.path().join("keys"));
    let mut io = moving::Options::new(APP);
    io.min_free = 0;
    io.first_start_also = moving::import::WEB_FIRST_START.iter().map(|s| s.to_string()).collect();
    let site = Arc::new(web::moving::MoveSite::new(data.clone(), keys.clone(), APP).with_import_options(io));
    let s2 = site.clone();
    t.restart(move |b| b.service(s2)).await;
    let mut c = t.client();
    let r = c.post("/api/v1/setup/claim", json!({ "setup_code": t.setup_code })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let head = base64::engine::general_purpose::STANDARD.encode(&file[..file.len().min(65_536)]);
    let start = |extra: Value| {
        let mut b = json!({ "name": "old-plain.tar", "size": file.len(), "header": head });
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    let r = c.post("/api/v1/setup/restore", start(json!({ "recovery_key": "SMRK-0000" }))).await;
    assert_eq!((r.status, r.code()), (400, Some("bad_input".into())), "no recovery key for a plain file: {}", r.text());
    let r = c.post("/api/v1/setup/restore", start(json!({}))).await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    assert!(
        r.json()["error"]["fields"]["admin_name"].is_string()
            && r.json()["error"]["fields"]["admin_password"].is_string()
    );
    let r = c
        .post(
            "/api/v1/setup/restore",
            start(json!({ "admin_name": "new-owner", "admin_password": "a long new made-up password" })),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(r.json()["export_kind"], "plain_no_secrets");
    let mut at = 0usize;
    let mut last = Value::Null;
    while at < file.len() {
        let end = (at + 300_000).min(file.len());
        let off = at.to_string();
        let r = c
            .request(
                "PATCH",
                "/api/v1/setup/restore",
                Some(&file[at..end]),
                &[("Content-Type", "application/offset+octet-stream"), ("Upload-Offset", off.as_str())],
            )
            .await;
        assert_eq!(r.status, 200, "at {at}: {}", r.text());
        last = r.json();
        at = end;
    }
    assert_eq!(last["state"], "checking", "{last}");
    assert!(matches!(moving::import::pending(&data, &keys), moving::Pending::Ready { .. }));
    let sw = moving::import::switch(&data, &keys).unwrap();
    assert!(!sw.replaced_first_start, "this server keeps its own vault");
    let j = c.get("/api/v1/setup/job").await.json();
    assert_eq!(j["state"], "done", "{j}");
    assert_eq!(j["result"]["kind"], "plain_no_secrets");
    assert!(
        j["result"]["add_again"].as_array().unwrap().iter().any(|a| a.as_str().unwrap().contains("TeslaFi")),
        "{j}"
    );

    // what came across, sealed with this server's own vault, and nothing in the clear
    let v = t.app.vault.clone();
    for (path, bytes) in walk(&data) {
        for (what, b) in &secrets {
            assert!(!find(&bytes, b), "{what} in {path}");
        }
        if !path.ends_with(".pem") && bytes.len() > 16 {
            assert!(!find(&bytes, b"made-up log bytes") && !find(&bytes, b"to the office"), "{path} is in the clear");
        }
    }
    let clock = accounts::system_clock();
    let audit = Arc::new(accounts::Audit::open(data.join("audit"), v.clone(), clock.clone()).unwrap());
    let acc = accounts::Accounts::open(
        data.join("accounts"),
        v.clone(),
        audit,
        accounts::Options { hashing: accounts::Hashing::FAST_FOR_TESTS, ..accounts::Options::default() },
    )
    .unwrap();
    let client = accounts::Client::new("192.0.2.9".parse().unwrap(), "test");
    assert!(acc.sign_in("new-owner", "a long new made-up password", &client).is_ok(), "the first admin signs in");
    assert!(acc.sign_in(WATCH, web::testkit::WATCH_PASSWORD, &client).is_err(), "no password came across");
    assert!(acc.sign_in(web::testkit::ADMIN, ADMIN_PASSWORD, &client).is_err());
    let list = acc.list(None, 100);
    assert_eq!(list.iter().filter(|a| a.password_needed).count(), 2, "{list:?}");
    assert!(list.iter().all(|a| !a.two_step));
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    // read back through the setting's own type: publishing off, no password
    let m: web::resources::mqtt::Stored = serde_json::from_value(db.setting("mqtt").unwrap().unwrap()).unwrap();
    assert!(!m.settings.enabled, "MQTT publishing off");
    assert_eq!(m.settings.password, None);
    assert_eq!(m.settings.broker, "192.0.2.41");
    assert_eq!(m.ha_url.as_deref(), Some("https://192.0.2.42/ha"));
    // the built-in broker: off, no login
    let b: web::resources::mqtt_broker::Stored =
        serde_json::from_value(db.setting("mqtt_broker").unwrap().unwrap()).unwrap();
    assert!(!b.enabled && b.logins.is_empty(), "{b:?}");
    let srv: web::resources::settings::ServerSettings =
        serde_json::from_value(db.setting("server").unwrap().unwrap()).unwrap();
    assert_eq!(srv.geocode.url.as_deref(), Some("https://geo.example/v1"));
    assert_eq!(srv.tiles.online_url.as_deref(), Some("https://tiles.example/{z}/{x}/{y}.png"));
    let tmc = tmlocal::Store::new(&data, v.clone());
    assert!(tmc.get().unwrap().paused, "the local TeslaMate paused");
    assert_eq!(db.kv().get("drives", "c1/purpose/7").unwrap().as_deref(), Some(&b"to the office"[..]));
    assert_eq!(db.kv().get(web::control::sched::NS, "c1").unwrap(), None);
    assert_eq!(db.kv().get("car-commands", "c1/00497222").unwrap().as_deref(), Some(&b"[]"[..]));
    for (ns, key) in [("car-links", "c1"), ("car-pi-log", "c1/000001/0000000000")] {
        assert_eq!(db.kv().get(ns, key).unwrap(), None, "{ns}");
    }
    assert_eq!(db.places().unwrap().len(), 1);
    let tesla: Value = serde_json::from_slice(
        &v.read_file(&data.join("tesla/accounts/ta1.json"), "tesla/accounts/ta1.json").unwrap().unwrap(),
    )
    .unwrap();
    assert_eq!(tesla["account"]["paused"], json!(true), "{tesla}");
    // the TeslaFi car: its match kept, its tag left behind; the same VIN's next poll gives it this server's tag, and
    // the match waits for an admin (TeslaFi has no id of a car: another car of that prefix could be the poll's)
    let fi = teslafi::Store::new(&data, v.clone());
    let a = fi.get("fa1").unwrap();
    assert_eq!((a.cars.len(), a.cars[0].vin_tag.as_ref()), (1, None), "{:?}", a.cars);
    assert_eq!(a.cars[0].matched, Some(teslafi::Match::Car { car: 7 }));
    assert!(a.paused);
    fi.update("fa1", None, Some(&tesla::Secret::new("made-up-new-teslafi-token")), |a| a.paused = false).unwrap();
    let sink = Arc::new(Points::default());
    let mut p =
        teslafi::Poller::new(fi.clone(), "fa1", OnePoll, sink.clone(), teslafi::Cadence::default(), chrono_tz::Tz::UTC)
            .unwrap();
    p.tick(clock()).await;
    let a = fi.get("fa1").unwrap();
    assert_eq!(a.cars.len(), 1, "no new car: {:?}", a.cars);
    assert_eq!(a.cars[0].vin_tag, Some(fi.vin_tag(&tesla::FullVin::new(VIN))));
    assert_eq!(a.cars[0].matched, None, "an admin confirms which car it is");
    assert!(sink.cars.lock().unwrap().is_empty(), "nothing lands before that");
    // confirmed (Settings suggests the restored car, same VIN prefix): the polls land on it
    fi.update("fa1", None, None, |a| a.cars[0].matched = Some(teslafi::Match::Car { car: 7 })).unwrap();
    let mut p =
        teslafi::Poller::new(fi.clone(), "fa1", OnePoll, sink.clone(), teslafi::Cadence::default(), chrono_tz::Tz::UTC)
            .unwrap();
    p.tick(clock() + 60_000).await;
    assert_eq!(sink.cars.lock().unwrap().as_slice(), [7], "the poll lands on the restored car");
    let n = web::resources::notices::plain_restore_notice(&data, &v, clock()).unwrap();
    assert_eq!(n.code, "plain_restore_add_again");
    assert!(n.message.contains("TeslaFi"), "{}", n.message);
}

fn walk(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    fn go(d: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                go(&p, root, out);
            } else {
                out.push((p.strip_prefix(root).unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap()));
            }
        }
    }
    go(dir, dir, &mut out);
    out
}

/// TeslaFi, answering every read with a new poll of [`VIN`] (each a minute after the one before, all of the last half
/// hour: the poller is driven by the real clock, and a poll dated days ahead of it is none).
struct OnePoll;

static POLLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl teslafi::Feed for OnePoll {
    async fn read(&self, _: &tesla::Secret, _: teslafi::Read) -> Result<teslafi::api::Poll, teslafi::FeedError> {
        let n = POLLS.fetch_add(1, Ordering::SeqCst) + 1;
        let clock = accounts::system_clock();
        let at = clock() - 1_800_000 + n * 60_000;
        let date = chrono::DateTime::from_timestamp_millis(at as i64).unwrap().format("%Y-%m-%d %H:%M:%S").to_string();
        let v = json!({ "data_id": n.to_string(), "Date": date, "carState": "Idling", "vin": VIN,
                        "latitude": "1.5", "longitude": "2.5", "battery_level": "70", "odometer": "1000" });
        match v {
            Value::Object(o) => Ok(o),
            _ => Err(teslafi::FeedError::NotData),
        }
    }
}

/// The cars the poller's points went to.
#[derive(Default)]
struct Points {
    cars: std::sync::Mutex<Vec<u32>>,
}

impl teslafi::Sink for Points {
    fn new_car(&self, _: &tesla::NewCar) -> Result<u32, tesla::SinkError> {
        panic!("no new car is made")
    }
    fn points(&self, car: u32, _: &[model::Sample], _: &[tesla::ApiFact]) -> Result<(), tesla::SinkError> {
        self.cars.lock().unwrap().push(car);
        Ok(())
    }
    fn off_can(&self, _: u32, _: u64, _: &model::OffCan) -> Result<(), tesla::SinkError> {
        Ok(())
    }
}
