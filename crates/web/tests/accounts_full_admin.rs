#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The accounts routes keep one admin who sees every car, save an admin's change of their own role and cars whole, and
//! are not upset by an id asked for before it is an account's. Made-up names and cars only.

use serde_json::{Value, json};
use web::testkit::{ADMIN, ADMIN_PASSWORD, Client, TestServer};

const PW: &str = "a long enough password here";

/// The path and the version of the account `c` is signed in with.
async fn own(c: &mut Client) -> (String, Value) {
    let id = c.get("/api/v1/me").await.json()["id"].as_str().unwrap().to_string();
    let path = format!("/api/v1/accounts/{id}");
    let version = c.get(&path).await.json()["version"].clone();
    (path, version)
}

async fn add_admin(admin: &mut Client, name: &str, cars: Value) -> Value {
    let body =
        json!({ "name": name, "password": PW, "role": "admin", "cars": cars, "confirm_password": ADMIN_PASSWORD });
    let r = admin.post("/api/v1/accounts", body).await;
    assert_eq!(r.status, 201, "{}", r.text());
    r.json()
}

#[tokio::test]
async fn the_last_admin_of_every_car_is_neither_limited_nor_demoted_nor_removed() {
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let (path, version) = own(&mut admin).await;
    let change = |more: Value| {
        let mut body = json!({ "version": version, "confirm_password": ADMIN_PASSWORD });
        for (k, v) in more.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };
    let r = admin.patch(&path, change(json!({ "cars": ["c1"] }))).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("last_full_admin")), "{}", r.text());
    // a second admin of some cars does not count: they could give nobody every car
    add_admin(&mut admin, "fleet", json!(["c1"])).await;
    for more in [
        json!({ "cars": ["c1"] }),
        json!({ "role": "watch" }),
        json!({ "role": "watch", "cars": ["c1"], "password": "a brand new long passphrase 1" }),
    ] {
        let r = admin.patch(&path, change(more.clone())).await;
        assert_eq!((r.status, r.code().as_deref()), (409, Some("last_full_admin")), "{more}: {}", r.text());
    }
    let r = admin.delete(&path, json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("last_full_admin")), "{}", r.text());
    // nothing of it was saved
    let now = admin.get(&path).await.json();
    assert_eq!((&now["version"], &now["role"], &now["cars"]), (&version, &json!("admin"), &json!("all")));
    // with a second admin of every car it is theirs to choose
    add_admin(&mut admin, "other", json!("all")).await;
    let r = admin.patch(&path, change(json!({ "cars": ["c1"] }))).await;
    assert_eq!((r.status, &r.json()["cars"]), (200, &json!(["c1"])), "{}", r.text());
}

/// Each step asks for the acting admin again, and after the role is watch-only they are none: the cars go first.
#[tokio::test]
async fn ones_own_role_and_cars_in_one_change_are_both_saved() {
    for password in [None, Some("a brand new long passphrase 1")] {
        let s = TestServer::start(&[1, 2]).await;
        let mut admin = s.admin().await;
        add_admin(&mut admin, "other", json!("all")).await;
        let (path, version) = own(&mut admin).await;
        let mut body =
            json!({ "version": version, "role": "watch", "cars": ["c1"], "confirm_password": ADMIN_PASSWORD });
        if let Some(p) = password {
            body["password"] = json!(p);
        }
        let r = admin.patch(&path, body).await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!((&r.json()["role"], &r.json()["cars"]), (&json!("watch"), &json!(["c1"])));
        let mut again = s.client();
        let given = password.unwrap_or(ADMIN_PASSWORD);
        let r = again.post("/api/v1/session", json!({ "name": ADMIN, "password": given })).await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!(again.get("/api/v1/me").await.json()["role"], "watch");
    }
}

#[tokio::test]
async fn an_id_asked_for_before_it_is_an_accounts_does_not_break_that_account() {
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let first = add_admin(&mut admin, "first", json!(["c1"])).await["id"].as_str().unwrap().to_string();
    let next = format!("a{}", first[1..].parse::<u64>().unwrap() + 1);
    let r = admin.get(&format!("/api/v1/accounts/{next}")).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_account")));
    let made = add_admin(&mut admin, "second", json!(["c2"])).await;
    assert_eq!((&made["id"], &made["cars"]), (&json!(next), &json!(["c2"])));
    let r = admin.get("/api/v1/accounts").await;
    assert_eq!((r.status, &r.json()["total"]), (200, &json!(3)), "{}", r.text());
    let mut c = s.client();
    let r = c.post("/api/v1/session", json!({ "name": "second", "password": PW })).await;
    assert_eq!(r.status, 200, "{}", r.text());
}
