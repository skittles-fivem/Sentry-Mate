//! Supercharger invoices on the web API: off until an admin turns them on (with the password again, audited), the
//! charge priced from its made-up invoice with the PDF to download for whoever sees the car, the admins' list, its
//! CSV and the zip of every PDF (audited). Everything is made up.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use engine::Engine;
use engine::invoices::{Fee, Session};
use model::{CarId, Charge, ChargeKind, Position, Source};
use serde_json::{Value, json};
use std::sync::Arc;
use web::resources::tesla::TeslaService;
use web::testkit::{ADMIN_PASSWORD, TestServer};

const T0: u64 = 1_800_000_000_000;
const MIN: u64 = 60_000;

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

struct World {
    s: TestServer,
    svc: Arc<TeslaService>,
    engine: Engine,
    db: db::Db,
    car: CarId,
    _dir: tempfile::TempDir,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, engine::Options { workers: 1, ..engine::Options::default() });
    engine.start().unwrap();
    let car = engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: Some("5YJ3E1EA0PF".into()),
            model: Some('3'),
            year: Some(2023),
            display_name: Some("Made-up three".into()),
        })
        .unwrap();
    let svc = Arc::new(tesla::Service::new(
        &data,
        v,
        Arc::new(engine::TeslaSink::new(engine.clone())),
        tesla::Options::default(),
    ));
    let (e2, d2, s2) = (engine.clone(), db.clone(), svc.clone());
    let s = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2)).service(s2)).await;
    World { s, svc, engine, db, car, _dir: dir }
}

fn seed(w: &World) {
    let ch = Charge {
        id: 900,
        car: w.car,
        start_ms: T0,
        end_ms: T0 + 30 * MIN,
        position: Some(Position { lat: 45.0, lon: 7.0, ..Position::default() }),
        place: None,
        address: None,
        kind: Some(ChargeKind::Dc),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(30.0),
        energy_used_kwh: None,
        start_soc: Some(20.0),
        end_soc: Some(70.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: Some(150.0),
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        energy_spans: None,
        source: Source::Live,
        inputs: Default::default(),
        rules_version: 0,
    };
    w.db.replace_window::<Charge>(w.car, T0 - 3_600_000, T0 + 3_600_000, &[ch]).unwrap();
    let s = |key: &str, car: Option<CarId>, start: u64, total: f64| Session {
        key: key.into(),
        source: "tesla".into(),
        account: "ta1".into(),
        vehicle: Some("tv1".into()),
        car,
        invoice_id: Some(format!("made-up-{key}")),
        invoice_name: Some("MADE-UP.pdf".into()),
        site: Some("Made-up Supercharger, Hilltown".into()),
        lat: None,
        lon: None,
        country_code: Some("US".into()),
        start_ms: start,
        end_ms: start + 32 * MIN,
        total: Some(total),
        currency: Some("USD".into()),
        kwh_billed: Some(31.0),
        minutes_billed: None,
        fees: vec![Fee {
            kind: "charging".into(),
            amount: total,
            rate: Some(0.45),
            usage: Some(31.0),
            unit: Some("kwh".into()),
        }],
        first_seen_ms: 0,
        updated_ms: 0,
        pdf: false,
        pdf_bytes: 0,
        pdf_read: 0,
        taxed: None,
    };
    w.engine
        .invoice_upsert(&[s("tesla-1", Some(w.car), T0 + MIN, 13.95), s("tesla-2", None, T0 + 86_400_000, 4.5)])
        .unwrap();
    assert!(w.engine.invoice_put_pdf("tesla-1", b"%PDF-1.4\n% made-up invoice one\n").unwrap());
}

#[tokio::test]
async fn invoices_are_opt_in_priced_on_the_charge_and_downloadable() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let r = admin.get("/api/v1/integrations/tesla").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let inv = &r.json()["invoices"];
    assert_eq!(
        (inv["enabled"].clone(), inv["gives_pdfs"].clone(), inv["backfill"].clone()),
        (json!(false), json!(true), json!("off"))
    );
    assert!(!w.svc.cadence().invoices, "off by default");
    // turning them on asks for the password again, and is audited
    let r = admin.patch("/api/v1/integrations/tesla", json!({ "version": 1, "invoices": true })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin
        .patch(
            "/api/v1/integrations/tesla",
            json!({ "version": 1, "invoices": true, "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["invoices"]["enabled"], json!(true));
    assert!(w.svc.cadence().invoices);
    let r = admin.get("/api/v1/audit?limit=50").await;
    assert!(r.text().contains("tesla-invoices-changed"), "{}", r.text());

    seed(&w);
    let car = format!("c{}", w.car);
    let r = admin.get(&format!("/api/v1/cars/{car}/charges/900")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let d = r.json();
    assert_eq!((d["cost"]["amount"].clone(), d["cost"]["source"].clone()), (json!(13.95), json!("tesla_invoice")));
    assert_eq!(d["invoices"][0]["id"], json!("tesla-1"));
    assert_eq!((d["invoices"][0]["pdf"].clone(), d["invoices"][0]["applied"].clone()), (json!(true), json!(true)));
    let r = admin.get(&format!("/api/v1/cars/{car}/charges")).await;
    assert_eq!(r.json()["items"][0]["cost"]["source"], json!("tesla_invoice"));

    // the PDF, for whoever sees the car; not another invoice through this charge
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    let r = watch.get(&format!("/api/v1/cars/{car}/charges/900/invoices/tesla-1/pdf")).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("application/pdf"));
    assert!(r.header("content-disposition").unwrap().starts_with("attachment;"));
    assert!(r.body.starts_with(b"%PDF-"));
    let r = watch.get(&format!("/api/v1/cars/{car}/charges/900/invoices/tesla-2/pdf")).await;
    assert_eq!(r.status, 404);
    // the list, its CSV and the zip are the admins'
    assert_eq!(watch.get("/api/v1/integrations/invoices").await.status, 403);
    let r = admin.get("/api/v1/integrations/invoices").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let l = r.json();
    assert_eq!(
        (l["totals"]["sessions"].clone(), l["totals"]["matched"].clone(), l["totals"]["unmatched"].clone()),
        (json!(2), json!(1), json!(1))
    );
    assert_eq!(l["items"][0]["id"], json!("tesla-2"), "newest first");
    assert_eq!(l["items"][1]["charge"], json!("900"));
    let r = admin.get("/api/v1/integrations/invoices?matched=false&limit=1").await;
    assert_eq!(r.json()["items"].as_array().unwrap().len(), 1);
    // paged by the cursor the server gave, as every list: a number someone made up is not one
    let r = admin.get("/api/v1/integrations/invoices?limit=1").await;
    let next = r.json()["next"].as_str().expect("a second page").to_string();
    assert_eq!(r.json()["items"][0]["id"], json!("tesla-2"));
    let r = admin.get(&format!("/api/v1/integrations/invoices?limit=1&after={next}")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["items"][0]["id"].clone(), r.json()["next"].clone()), (json!("tesla-1"), Value::Null));
    for made_up in ["1", "5", "18446744073709551615"] {
        let r = admin.get(&format!("/api/v1/integrations/invoices?limit=1&after={made_up}")).await;
        assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")), "after={made_up}: {}", r.text());
        assert!(r.json()["error"]["fields"]["after"].is_string(), "{}", r.text());
    }
    let r =
        admin.get(&format!("/api/v1/integrations/invoices?format=csv&from_ms={}&to_ms={}", T0, T0 + 3_600_000)).await;
    assert_eq!(r.status, 200);
    assert!(r.header("content-type").unwrap().starts_with("text/csv"));
    let csv = r.text();
    assert_eq!(csv.lines().count(), 2, "{csv}");
    assert!(csv.contains("tesla-1") && !csv.contains("tesla-2"));
    let r = admin.get("/api/v1/integrations/invoices/zip").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("application/zip"));
    assert!(r.body.starts_with(b"PK"));
    assert!(r.body.windows(9).any(|x| x == b"tesla-1.p"));
    let r = admin.get(&format!("/api/v1/integrations/invoices/zip?from_ms={}", T0 + 3_600_000)).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_invoices")));
    let r = admin.get("/api/v1/integrations/invoices/tesla-1/pdf").await;
    assert_eq!(r.status, 200);
    let r = admin.get("/api/v1/audit?limit=50").await;
    assert!(r.text().contains("invoices-downloaded"));

    // a typed cost wins over the invoice
    let r = admin
        .put(
            &format!("/api/v1/cars/{car}/charges/900/cost"),
            json!({ "mode": "total", "amount": 9.5, "currency": "EUR" }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let d = admin.get(&format!("/api/v1/cars/{car}/charges/900")).await.json();
    assert_eq!(d["cost"]["source"], json!("manual"));
    assert_eq!(d["invoices"][0]["applied"], json!(false));
}

/// The PDFs still to download are those a check asks for: not one Tesla refused each time it was asked, nor one of an
/// account removed since, which are counted apart.
#[tokio::test]
async fn a_pdf_nothing_asks_for_is_not_still_to_download() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    seed(&w);
    let pdfs = |r: web::testkit::Res| {
        let inv = &r.json()["invoices"];
        (inv["pdfs"].clone(), inv["pdfs_waiting"].clone(), inv["pdfs_unavailable"].clone())
    };
    // (the sessions of an account that is not here)
    let r = admin.get("/api/v1/integrations/tesla").await;
    assert_eq!(pdfs(r), (json!(1), json!(0), json!(1)));

    let account = tesla::Account {
        id: String::new(),
        label: "Made-up account".into(),
        region: tesla::Region::Global,
        redirect: tesla::Redirect::App,
        added_ms: T0,
        version: 0,
        paused: false,
        location: tesla::Location::default(),
        state: tesla::AccountState::Ok,
        last_ok_ms: None,
        last_error: None,
        cars: Vec::new(),
    };
    let creds =
        tesla::Credentials { refresh: tesla::Secret::new("made-up-refresh-token"), access: None, access_expires_ms: 0 };
    let a = w.svc.store().add(account, &creds).unwrap();
    assert_eq!(a.id, "ta1");
    let r = admin.get("/api/v1/integrations/tesla").await;
    assert_eq!(pdfs(r), (json!(1), json!(1), json!(0)));

    let mut p = w.svc.invoice_progress("ta1").unwrap();
    p.pdf_failed.insert("tesla-2".into(), (T0, tesla::invoices::PDF_TRIES));
    w.svc.store().set_invoice_progress("ta1", &p).unwrap();
    let r = admin.get("/api/v1/integrations/tesla").await;
    assert_eq!(pdfs(r), (json!(1), json!(0), json!(1)));
}

/// How the read of Tesla's history ended is told, with the oldest session's date: the worst of the cars', none while
/// one is still read, and a car left out holds nothing up.
#[tokio::test]
async fn the_integrations_page_is_told_how_the_history_ended() {
    use tesla::invoices::{Backfill, End};
    let w = world().await;
    let mut admin = w.s.admin().await;
    seed(&w);
    let r = admin
        .patch(
            "/api/v1/integrations/tesla",
            json!({ "version": 1, "invoices": true, "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    // (the account comes after the switch: nothing is started for it)
    let car = |n: u32, matched| tesla::AccountCar {
        vehicle: format!("tv{n}"),
        tesla_id: format!("100{n}"),
        tesla_vehicle_id: None,
        vin_prefix: None,
        vin_tag: None,
        model: None,
        year: None,
        display_name: None,
        matched,
    };
    let account = tesla::Account {
        id: String::new(),
        label: "Made-up account".into(),
        region: tesla::Region::Global,
        redirect: tesla::Redirect::App,
        added_ms: T0,
        version: 0,
        paused: false,
        location: tesla::Location::default(),
        state: tesla::AccountState::Ok,
        last_ok_ms: None,
        last_error: None,
        cars: vec![car(1, None), car(2, None), car(3, Some(tesla::Match::LeaveOut))],
    };
    let creds =
        tesla::Credentials { refresh: tesla::Secret::new("made-up-refresh-token"), access: None, access_expires_ms: 0 };
    w.svc.store().add(account, &creds).unwrap();
    let done = |end| Backfill { done: true, end: Some(end), ..Backfill::default() };
    let cases = [
        (vec![done(End::Reached)], json!("running"), Value::Null),
        (vec![done(End::Reached), done(End::Reached)], json!("done"), json!("reached")),
        (vec![done(End::Reached), done(End::Unsure)], json!("done"), json!("unsure")),
        (vec![done(End::SamePage), done(End::Unsure)], json!("done"), json!("same_page")),
        (vec![done(End::SamePage), done(End::Refused)], json!("done"), json!("refused")),
    ];
    for (cars, backfill, end) in cases {
        let mut p = w.svc.invoice_progress("ta1").unwrap();
        p.backfill = cars.into_iter().zip(1..).map(|(b, n)| (format!("100{n}"), b)).collect();
        w.svc.store().set_invoice_progress("ta1", &p).unwrap();
        let inv = admin.get("/api/v1/integrations/tesla").await.json()["invoices"].clone();
        assert_eq!((inv["backfill"].clone(), inv["end"].clone()), (backfill, end), "{inv}");
        assert_eq!((inv["sessions"].clone(), inv["oldest_ms"].clone()), (json!(2), json!(T0 + MIN)));
    }
}

/// An admin limited to some cars sees only the Supercharger sessions of cars they see: one of another car, or of no
/// car known, is not in the list, the totals, a PDF or the zip.
#[tokio::test]
async fn an_admin_of_some_cars_sees_only_their_cars_invoices() {
    let w = world().await;
    seed(&w);
    let other = w
        .engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: Some("7SAYGDEE1PF".into()),
            model: Some('Y'),
            year: Some(2024),
            display_name: Some("Hidden Y".into()),
        })
        .unwrap();
    let mut hidden = w.engine.invoice_sessions().unwrap().get("tesla-1").unwrap().clone();
    hidden.key = "tesla-3".into();
    hidden.car = Some(other);
    hidden.site = Some("Made-up Supercharger, Far Valley".into());
    hidden.invoice_id = Some("made-up-tesla-3".into());
    hidden.pdf = false;
    w.engine.invoice_upsert(&[hidden]).unwrap();
    assert!(w.engine.invoice_put_pdf("tesla-3", b"%PDF-1.4\n% made-up invoice three\n").unwrap());
    let mut admin = w.s.admin().await;
    let all = admin.get("/api/v1/integrations/invoices").await.json();
    assert_eq!(all["totals"]["sessions"], 3, "{all}");
    let mut some = w.s.admin_of(&mut admin, &[w.car]).await;
    let r = some.get("/api/v1/integrations/invoices").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let t = r.text();
    assert!(!t.contains("Far Valley") && !t.contains("tesla-3") && !t.contains("tesla-2"), "{t}");
    assert!(!t.contains(&format!("\"c{other}\"")), "{t}");
    assert_eq!(r.json()["totals"]["sessions"], 1);
    assert_eq!(r.json()["items"][0]["id"], "tesla-1");
    assert_eq!(r.json()["items"][0]["account"], Value::Null, "the account it was read with is not theirs to know");
    let missing = some.get("/api/v1/integrations/invoices/tesla-99/pdf").await;
    assert_eq!(missing.status, 404);
    for key in ["tesla-3", "tesla-2"] {
        let r = some.get(&format!("/api/v1/integrations/invoices/{key}/pdf")).await;
        assert_eq!((r.status, r.json()), (404, missing.json()), "{key}");
    }
    assert_eq!(some.get("/api/v1/integrations/invoices/tesla-1/pdf").await.status, 200);
    assert_eq!(admin.get("/api/v1/integrations/invoices/tesla-3/pdf").await.status, 200);
    let r = some.get("/api/v1/integrations/invoices/zip").await;
    assert_eq!(r.status, 200);
    assert!(!r.text().contains("invoice three"), "the hidden car's PDF in the zip");
}

/// A made-up invoice PDF: a plain font, its rows drawn as text, the amount right of each label.
fn invoice_pdf(subtotal: &str, tax: &str, total: &str) -> Vec<u8> {
    let c = format!(
        "BT /F1 10 Tf 1 0 0 -1 435 454 Tm (Subtotal) Tj 250 0 Td ({subtotal}) Tj ET\n\
         BT /F1 10 Tf 1 0 0 -1 435 474 Tm (Total Tax) Tj 250 0 Td ({tax}) Tj ET\n\
         BT /F1 10 Tf 1 0 0 -1 435 494 Tm (Total Amount \\(USD\\)) Tj 250 0 Td ({total}) Tj ET\n"
    );
    let mut out =
        b"%PDF-1.4\n1 0 obj\n<< /Type /Page /Resources << /Font << /F1 2 0 R >> >> /Contents 3 0 R >>\nendobj\n\
        2 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n"
            .to_vec();
    out.extend_from_slice(
        format!("3 0 obj\n<< /Length {} >>\nstream\n{c}\nendstream\nendobj\n%%EOF\n", c.len()).as_bytes(),
    );
    out
}

/// The tax an invoice's PDF gives is in the charge's cost, the admins' list, its totals and its CSV; a session with
/// no PDF says its total is before tax.
#[tokio::test]
async fn the_tax_the_pdf_gives_is_in_the_cost_and_the_list() {
    let w = world().await;
    seed(&w);
    assert!(w.engine.invoice_put_pdf("tesla-1", &invoice_pdf("13.95", "0.84", "14.79")).unwrap());
    let mut admin = w.s.admin().await;
    let car = format!("c{}", w.car);
    let d = admin.get(&format!("/api/v1/cars/{car}/charges/900")).await.json();
    assert_eq!(
        d["cost"],
        json!({ "amount": 14.79, "currency": "USD", "source": "tesla_invoice", "before_tax": 13.95, "tax": 0.84 })
    );
    assert_eq!(d["price_per_kwh"]["basis"], json!("billed_with_tax"), "{d}");
    let i = &d["invoices"][0];
    assert_eq!(json!([i["total"], i["before_tax"], i["tax"], i["tax_note"]]), json!([14.79, 13.95, 0.84, null]));
    let rows = admin.get(&format!("/api/v1/cars/{car}/charges")).await.json();
    assert_eq!(rows["items"][0]["cost"]["amount"], json!(14.79));

    let l = admin.get("/api/v1/integrations/invoices").await.json();
    let one = &l["items"][1];
    assert_eq!(
        json!([one["total"], one["before_tax"], one["tax"], one["tax_note"]]),
        json!([14.79, 13.95, 0.84, null])
    );
    let two = &l["items"][0];
    assert_eq!(
        json!([two["total"], two["before_tax"], two["tax"], two["tax_note"]]),
        json!([4.5, 4.5, null, "no_pdf"])
    );
    assert_eq!(l["totals"]["cost_by_currency"], json!([{ "currency": "USD", "amount": 19.29 }]));
    let csv = admin.get("/api/v1/integrations/invoices?format=csv").await.text();
    let head = csv.trim_start_matches('\u{feff}').lines().next().unwrap().to_string();
    assert!(head.contains("before_tax") && head.contains(",tax,") && head.contains("tax_note"), "{head}");
    let r = admin.get("/api/v1/integrations/tesla").await.json();
    assert_eq!((r["invoices"]["pdfs"].clone(), r["invoices"]["pdfs_taxed"].clone()), (json!(1), json!(1)));
}
