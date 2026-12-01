//! A car's top-down picture (docs/ui-api.md, "Fleet and cars"): `/cars/{car}/picture`.
//!
//! | Route | |
//! |---|---|
//! | `GET` | the picture's bytes, for every account that sees the car (the guard has checked it: a hidden car is `404 no_such_car`); `ETag`, `304`, `404 no_picture` |
//! | `PUT ?version=&crop=x,y,w,h` | an admin's: the raw picture (at most 1 MiB), checked and cleaned ([`engine::car_picture`]); answers the car |
//! | `PATCH` | an admin's: `{ version, crop: { x, y, w, h } }`, the part the drawing shows; the bytes stay |
//! | `DELETE ?version=` | an admin's: takes the picture away |
//!
//! Each change carries the car's `version` (the picture is part of it: two admins cannot overwrite each other
//! unseen), writes its own audit entry, and answers the car as `PATCH /cars/{car}` does. The type is read from the
//! picture's first bytes, never from what the client called it, and the bytes served are the cleaned ones with their
//! own type, `nosniff`, a fixed file name and `private, no-cache` (the browser keeps the picture and asks again each
//! time: a `304` when it is still the same).

use super::fleet::{done, failed};
use crate::ctx::read_body;
use crate::{ApiError, ApiResult, AppState, CarParam, JsonBody, Params, Viewer};
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use engine::Engine;
use engine::car_picture::{self as pic, Crop, Why};
use engine::query as q;
use serde_json::{Map, Value};

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/cars/{car}/picture", get(show).put(replace).patch(recrop).delete(remove))
}

/// What a file that is not kept is answered with: `415 picture_type`, or `422 picture_invalid` naming the body.
fn refused(why: Why) -> ApiError {
    match why {
        Why::Type => ApiError::new(415, "picture_type", "The picture must be a PNG, JPEG or WebP file."),
        Why::Invalid(m) => ApiError::new(422, "picture_invalid", m)
            .with_fields(Map::from_iter([("body".to_string(), Value::String(m.to_string()))])),
    }
}

/// Whether an `If-None-Match` names the tag.
fn named(headers: &HeaderMap, etag: &str) -> bool {
    headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|v| {
        v.split(',').any(|t| {
            let t = t.trim();
            t == "*" || t.trim_start_matches("W/").trim_matches('"') == etag
        })
    })
}

/// `GET /cars/{car}/picture`.
async fn show(State(app): State<AppState>, CarParam(car): CarParam, headers: HeaderMap) -> ApiResult<Response> {
    let e = app.service::<Engine>()?;
    let p = app
        .blocking(move |_| q::fleet::picture(&e, car).map_err(failed))
        .await?
        .ok_or_else(|| ApiError::not_found("no_picture"))?;
    let tag = format!("\"{}\"", p.etag);
    let mut res = Response::new(Body::empty());
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(crate::delivery::CACHE));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if let Ok(v) = HeaderValue::from_str(&tag) {
        h.insert(header::ETAG, v);
    }
    if named(&headers, &p.etag) {
        *res.status_mut() = StatusCode::NOT_MODIFIED;
        return Ok(res);
    }
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(p.kind.mime()));
    if let Ok(v) = HeaderValue::from_str(&format!("inline; filename=\"car.{}\"", p.kind.ext())) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    *res.body_mut() = Body::from(p.bytes);
    Ok(res)
}

/// The version of a change sent in the query (`?version=`), required.
fn version_of(p: &Params) -> ApiResult<u64> {
    p.uint("version", 0, u64::MAX)?.ok_or_else(|| ApiError::bad_input("version", "Required: the version you loaded."))
}

/// What a change did, for the audit log, with its answer.
async fn changed(
    app: &AppState,
    v: &Viewer,
    car: model::CarId,
    code: &str,
    did: &str,
    r: q::fleet::Patched<q::fleet::CarDetail>,
) -> ApiResult<axum::Json<Value>> {
    let d = done(r)?;
    let name = app.car_name_now(car).await;
    let target = crate::ctx::target("car", Some(car), "");
    v.audit(app, code, Some(&target), &format!("{did} {name}'s picture.")).await?;
    Ok(axum::Json(serde_json::to_value(d).map_err(ApiError::server)?))
}

/// `PUT /cars/{car}/picture?version=&crop=x,y,w,h` (admin): the raw picture as the body.
async fn replace(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    p: Params,
    req: Request,
) -> ApiResult<axum::Json<Value>> {
    let version = version_of(&p)?;
    let crop = match p.get("crop") {
        None => None,
        Some(t) => Some(Crop::parse(t).ok_or_else(|| ApiError::invalid("crop", "Send x,y,w,h as four numbers."))?),
    };
    let bytes = read_body(req, crate::MAX_BODY).await?;
    let e = app.service::<Engine>()?;
    let r = app
        .blocking(move |_| {
            let clean = pic::clean(&bytes).map_err(refused)?;
            q::fleet::put_picture(&e, car, version, &clean, crop).map_err(failed)
        })
        .await?;
    changed(&app, &v, car, "car-picture-changed", "Changed", r).await
}

/// `PATCH /cars/{car}/picture` (admin): `{ version, crop: { x, y, w, h } }`.
async fn recrop(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    body: JsonBody,
) -> ApiResult<axum::Json<Value>> {
    body.only(&["version", "crop"])?;
    let version = body.version()?;
    let crop: Crop = serde_json::from_value(body.get("crop").cloned().unwrap_or(Value::Null))
        .map_err(|_| ApiError::bad_input("crop", "Send { \"x\", \"y\", \"w\", \"h\" } as numbers."))?;
    let e = app.service::<Engine>()?;
    let r = app.blocking(move |_| q::fleet::patch_picture_crop(&e, car, version, crop).map_err(failed)).await?;
    changed(&app, &v, car, "car-picture-changed", "Changed", r).await
}

/// `DELETE /cars/{car}/picture?version=` (admin).
async fn remove(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    p: Params,
) -> ApiResult<axum::Json<Value>> {
    let version = version_of(&p)?;
    let e = app.service::<Engine>()?;
    let r = app.blocking(move |_| q::fleet::delete_picture(&e, car, version).map_err(failed)).await?;
    changed(&app, &v, car, "car-picture-removed", "Removed", r).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_is_named_by_its_quoted_or_weak_form_or_a_star() {
        let with = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::IF_NONE_MATCH, HeaderValue::from_str(v).unwrap());
            h
        };
        assert!(named(&with("\"pabc\""), "pabc"));
        assert!(named(&with("W/\"pabc\""), "pabc"));
        assert!(named(&with("\"x\", \"pabc\""), "pabc"));
        assert!(named(&with("*"), "pabc"));
        assert!(!named(&with("\"pabd\""), "pabc"));
        assert!(!named(&HeaderMap::new(), "pabc"));
    }
}
