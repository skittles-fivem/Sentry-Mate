//! Travel: `/visits[/summary|/places|/cities|/regions|/countries|/days]`, `/tracks`, over the engine's
//! [`engine::query::travel`].
//!
//! Reads only, for every account over the cars it sees (the guard has checked each car of `cars=`). A stop is made from
//! the drives as they are read; the lists keep only their page while they read, the summary and the groups keep
//! counters and one entry per group. `/tracks` shares `max_points` over the drives and never sends more.

use super::now::{answer, list_answer, period, run_stoppable, text};
use super::statistics::cars_of;
use crate::{ApiResult, AppState, CarsParam, Params, Viewer};
use axum::Router;
use axum::extract::State;
use axum::response::Response;
use axum::routing::get;
use engine::Engine;
use engine::query as q;
use engine::query::travel::Level;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/visits", get(visits))
        .route("/api/v1/visits/summary", get(summary))
        .route("/api/v1/visits/places", get(places))
        .route("/api/v1/visits/cities", get(cities))
        .route("/api/v1/visits/regions", get(regions))
        .route("/api/v1/visits/countries", get(countries))
        .route("/api/v1/visits/days", get(days))
        .route("/api/v1/tracks", get(tracks))
}

/// The town list in use: the file it was read from, its size and change time, and the list.
type OpenTowns = (std::path::PathBuf, u64, Option<SystemTime>, Arc<places::geocode::OfflineGeocoder>);
static OPEN_TOWNS: Mutex<Option<OpenTowns>> = Mutex::new(None);

/// Gives the engine the offline town list in the data folder (the settings' dataset) for the stops' cities and the
/// names of drives, charges and parked spells with no place or address of their own ([`engine::query`]'s towns), read
/// again when the file changes. Nothing is sent anywhere and nothing is written; with no list there, nothing is named
/// by town.
pub(crate) async fn load_towns(app: &AppState) {
    let (Ok(e), Some(dir)) = (app.service::<Engine>(), app.dir.parent().map(std::path::Path::to_path_buf)) else {
        return;
    };
    let _ = app
        .blocking(move |_| {
            let name = super::settings::load(&e, &[]).map(|s| s.geocode.dataset).unwrap_or_default();
            let dataset = [places::geocode::Dataset::Cities1000, places::geocode::Dataset::Cities500]
                .into_iter()
                .find(|d| d.name() == name)
                .unwrap_or_default();
            let path = places::geocode::offline::geonames_dir(&dir).join(dataset.txt());
            let meta = std::fs::metadata(&path).ok();
            let (len, modified) =
                (meta.as_ref().map_or(0, std::fs::Metadata::len), meta.and_then(|m| m.modified().ok()));
            let mut open = OPEN_TOWNS.lock().unwrap_or_else(|x| x.into_inner());
            if open.as_ref().is_some_and(|(p, l, m, _)| *p == path && *l == len && *m == modified) {
                if e.offline_towns().is_none()
                    && let Some((_, _, _, g)) = open.as_ref()
                {
                    e.set_offline_towns(Some(g.clone()));
                }
                return Ok(());
            }
            match places::geocode::OfflineGeocoder::open(&dir, dataset) {
                Ok((g, _)) => {
                    let g = Arc::new(g);
                    *open = Some((path, len, modified, g.clone()));
                    e.set_offline_towns(Some(g));
                }
                Err(_) => {
                    *open = None;
                    e.set_offline_towns(None);
                }
            }
            Ok(())
        })
        .await;
}

/// The filters every visits resource takes (the sort is each resource's own).
fn filters(p: &Params) -> ApiResult<q::travel::VisitsQuery> {
    Ok(q::travel::VisitsQuery {
        period: period(p)?,
        q: text(p, "q")?,
        place: text(p, "place")?,
        country: text(p, "country")?,
        region: text(p, "region")?,
        city: text(p, "city")?,
        sort: None,
    })
}

async fn visits(State(app): State<AppState>, v: Viewer, named: CarsParam, p: Params) -> ApiResult<Response> {
    load_towns(&app).await;
    let mut query = filters(&p)?;
    query.sort = p.one_of("sort", &["arrived_desc", "arrived_asc", "dwell_desc"])?.map(str::to_string);
    let access = v.cars().clone();
    let z = crate::prefs::account_zone(&app, v.id());
    list_answer(&app, &p, "visits", move |e, pg| {
        let e = &e.for_viewer(z.as_deref());
        q::travel::visits(e, &cars_of(e, &access, &named)?, &query, pg)
    })
    .await
}

async fn summary(State(app): State<AppState>, v: Viewer, named: CarsParam, p: Params) -> ApiResult<Response> {
    load_towns(&app).await;
    let (query, access) = (filters(&p)?, v.cars().clone());
    let z = crate::prefs::account_zone(&app, v.id());
    answer(&app, &p, "visits-summary", move |e| {
        let e = &e.for_viewer(z.as_deref());
        q::travel::visits_summary(e, &cars_of(e, &access, &named)?, &query)
    })
    .await
}

async fn grouped(
    app: AppState,
    v: Viewer,
    named: CarsParam,
    p: Params,
    level: Level,
    name: &str,
) -> ApiResult<Response> {
    load_towns(&app).await;
    let query = filters(&p)?;
    let sort = p.one_of("sort", &["visits", "dwell", "last", "name"])?;
    let access = v.cars().clone();
    let z = crate::prefs::account_zone(&app, v.id());
    list_answer(&app, &p, name, move |e, pg| {
        let e = &e.for_viewer(z.as_deref());
        q::travel::visit_groups(e, &cars_of(e, &access, &named)?, &query, level, sort, pg)
    })
    .await
}

async fn places(State(app): State<AppState>, v: Viewer, named: CarsParam, p: Params) -> ApiResult<Response> {
    grouped(app, v, named, p, Level::Place, "visit-places").await
}

async fn cities(State(app): State<AppState>, v: Viewer, named: CarsParam, p: Params) -> ApiResult<Response> {
    grouped(app, v, named, p, Level::City, "visit-cities").await
}

async fn regions(State(app): State<AppState>, v: Viewer, named: CarsParam, p: Params) -> ApiResult<Response> {
    grouped(app, v, named, p, Level::Region, "visit-regions").await
}

async fn countries(State(app): State<AppState>, v: Viewer, named: CarsParam, p: Params) -> ApiResult<Response> {
    grouped(app, v, named, p, Level::Country, "visit-countries").await
}

async fn days(State(app): State<AppState>, v: Viewer, named: CarsParam, p: Params) -> ApiResult<Response> {
    load_towns(&app).await;
    let (query, access) = (filters(&p)?, v.cars().clone());
    let z = crate::prefs::account_zone(&app, v.id());
    list_answer(&app, &p, "visit-days", move |e, pg| {
        let e = &e.for_viewer(z.as_deref());
        q::travel::visit_days(e, &cars_of(e, &access, &named)?, &query, pg)
    })
    .await
}

async fn tracks(State(app): State<AppState>, v: Viewer, named: CarsParam, p: Params) -> ApiResult<Response> {
    let (per, max, access) = (period(&p)?, p.uint("max_points", 2, 200_000)?, v.cars().clone());
    // (stopped at its next drive once its request is gone: other pages wait for the places its drives are read in)
    p.wants_csv()?;
    let value = run_stoppable(&app, move |e| q::travel::tracks(e, &cars_of(e, &access, &named)?, &per, max)).await?;
    crate::csv::answer(&p, "tracks", value)
}
