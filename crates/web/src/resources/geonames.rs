//! The offline town list (GeoNames), fetched by the server itself when it is missing: the charges, drives and stops
//! with no address of their own are named by the nearest town ([`engine::query`]'s towns), and without the list they
//! show bare coordinates.
//!
//! Only on a server that serves its data (not after a move away), that someone set up (an admin exists) and that
//! has a car: a server nobody set up writes nothing and asks nothing of the network. The chosen dataset
//! (`/settings` `geocode.dataset`) is fetched through the owner's proxy (`outbound.proxy`) with the existing
//! download ([`places::geocode::download_geonames`]): every file checked, then written whole or not at all, so a
//! cut download leaves nothing behind and the next try starts again. The only "done" mark is the files being there,
//! so the step is safe across restarts and safe to repeat. A failure waits 1 min, 5 min, 30 min, 2 h, 6 h, then a
//! day between tries; choosing another dataset starts the count again.
//!
//! Each step loads the list into the engine first ([`super::travel::load_towns`]), so towns are named from the start
//! on every page, and once more after a download lands, so names appear without a restart. Nothing about the step is
//! stored: its state is in memory, per data folder.

use crate::AppState;
use engine::Engine;
use places::geocode::offline::{ADMIN1_FILE, geonames_dir};
use places::geocode::{Dataset, DownloadConfig, DownloadReport};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often the step runs.
pub const EVERY: Duration = Duration::from_secs(60);

/// The waits after a failure, by the number of failures in a row (the last one is kept after).
pub const BACKOFF_MS: [u64; 6] = [60_000, 300_000, 1_800_000, 7_200_000, 21_600_000, 86_400_000];

/// The download: the settings (dataset, proxy) and the data folder; the report or what went wrong.
pub type FetchFn = dyn Fn(&DownloadConfig, &Path) -> Result<DownloadReport, String> + Send + Sync;

/// What fetches the files: a service on the [`AppState`], the real download when none is given (tests give their
/// own, which never touches the network).
#[derive(Clone)]
pub struct GeonamesFetcher(pub Arc<FetchFn>);

impl GeonamesFetcher {
    /// The real download from GeoNames.
    pub fn real() -> GeonamesFetcher {
        GeonamesFetcher(Arc::new(|cfg, dir| places::geocode::download_geonames(cfg, dir).map_err(|e| e.to_string())))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum State {
    /// Nothing to do (the list is there, or the server may not fetch it).
    #[default]
    Idle,
    Running,
    /// Fetched by this server since it started.
    Done,
    /// The last try failed; the next one at `next_try_ms`.
    Failed,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Running => "running",
            State::Done => "done",
            State::Failed => "failed",
        }
    }
}

/// The step's state for one data folder, in memory only.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DownloadState {
    pub state: State,
    /// The dataset it is about.
    pub dataset: String,
    /// Failures in a row.
    pub tries: u32,
    pub last_error: Option<String>,
    pub next_try_ms: Option<u64>,
    /// When the server last asked GeoNames (successful or not).
    pub last_used_ms: Option<u64>,
    /// Towns in the list it fetched.
    pub towns: Option<usize>,
    /// Whether the server may fetch the list (set up, a car, not moved away, lookup not off), at the last step.
    pub allowed: bool,
}

static STATES: Mutex<Option<HashMap<PathBuf, DownloadState>>> = Mutex::new(None);

fn data_dir(app: &AppState) -> Option<PathBuf> {
    app.dir.parent().map(Path::to_path_buf)
}

/// The step's state for this server's data folder.
pub fn state(app: &AppState) -> DownloadState {
    let Some(d) = data_dir(app) else { return DownloadState::default() };
    STATES.lock().unwrap_or_else(|x| x.into_inner()).as_ref().and_then(|m| m.get(&d).cloned()).unwrap_or_default()
}

fn with_state<R>(dir: &Path, f: impl FnOnce(&mut DownloadState) -> R) -> R {
    let mut g = STATES.lock().unwrap_or_else(|x| x.into_inner());
    f(g.get_or_insert_with(HashMap::new).entry(dir.to_path_buf()).or_default())
}

/// The dataset a settings name stands for (the default for an unknown one).
pub fn dataset_named(name: &str) -> Dataset {
    [Dataset::Cities1000, Dataset::Cities500].into_iter().find(|d| d.name() == name).unwrap_or_default()
}

/// Whether the chosen dataset's town list and the region names are both in the data folder.
pub fn present(data: &Path, dataset: Dataset) -> bool {
    let dir = geonames_dir(data);
    dir.join(dataset.txt()).is_file() && dir.join(ADMIN1_FILE).is_file()
}

/// What the server may fetch: the chosen dataset, the proxy and the data folder; `None` on a server whose data moved
/// away, that nobody set up, with no car, or with address lookup off. Reads files and the database: call it off the
/// async threads.
fn allowed(app: &AppState) -> Option<(Dataset, Option<String>, PathBuf)> {
    if crate::moving::data_moved(app) || app.accounts.needs_setup() {
        return None;
    }
    let e = app.service::<Engine>().ok()?;
    if engine::rehome::car_ids(&e).ok()?.is_empty() {
        return None;
    }
    let s = super::settings::load(&e, &[]).ok()?;
    // (no setting turns lookup off yet: one that does is respected)
    if s.geocode.mode == "off" {
        return None;
    }
    Some((dataset_named(&s.geocode.dataset), s.outbound.proxy.clone(), data_dir(app)?))
}

/// What the server should fetch now: [`allowed`], while the dataset's files are not all there.
pub fn wanted(app: &AppState) -> Option<(Dataset, PathBuf)> {
    allowed(app).filter(|(d, _, dir)| !present(dir, *d)).map(|(d, _, dir)| (d, dir))
}

/// The wait after `tries` failures in a row.
pub fn backoff_ms(tries: u32) -> u64 {
    let i = (tries.max(1) as usize - 1).min(BACKOFF_MS.len() - 1);
    BACKOFF_MS[i]
}

/// One step: loads the town list there is, then fetches the chosen one when it is missing and the wait after a
/// failure is over (one download at a time per data folder). `true` when it fetched (whatever came of it).
pub async fn tick(app: &AppState) -> bool {
    super::travel::load_towns(app).await;
    let Some(dir) = data_dir(app) else { return false };
    let a = app.clone();
    let Ok(may) = tokio::task::spawn_blocking(move || allowed(&a)).await else {
        return false;
    };
    let now = app.now();
    let Some((dataset, proxy, data)) = may else {
        with_state(&dir, |s| {
            s.allowed = false;
            if s.state == State::Failed {
                s.state = State::Idle;
                s.next_try_ms = None;
            }
        });
        return false;
    };
    let wanted = !present(&data, dataset);
    let go = with_state(&dir, |s| {
        s.allowed = true;
        if s.state == State::Running {
            // (one download at a time: a dataset chosen meanwhile is taken up at the next step)
            return false;
        }
        if s.dataset != dataset.name() {
            // another dataset chosen: its own count of tries
            *s = DownloadState {
                allowed: true,
                dataset: dataset.name().into(),
                last_used_ms: s.last_used_ms,
                ..DownloadState::default()
            };
        }
        if !wanted {
            if s.state == State::Failed {
                s.state = State::Idle;
                s.next_try_ms = None;
            }
            return false;
        }
        if s.next_try_ms.is_some_and(|t| t > now) {
            return false;
        }
        s.state = State::Running;
        true
    });
    if !go {
        return false;
    }
    let fetch = app.service::<GeonamesFetcher>().map(|f| (*f).clone()).unwrap_or_else(|_| GeonamesFetcher::real());
    let cfg = DownloadConfig {
        dataset,
        http: places::HttpOptions { proxy, ..DownloadConfig::default().http },
        ..DownloadConfig::default()
    };
    // (the outcome is noted on the blocking thread, so a step cut while it waits never leaves it "running")
    let a = app.clone();
    let ok = tokio::task::spawn_blocking(move || {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (fetch.0)(&cfg, &data)))
            .unwrap_or_else(|_| Err("the download stopped unexpectedly".into()));
        let now = a.now();
        with_state(&dir, |s| {
            s.last_used_ms = Some(now);
            match res {
                Ok(r) => {
                    s.state = State::Done;
                    s.tries = 0;
                    s.last_error = None;
                    s.next_try_ms = None;
                    s.towns = Some(r.towns);
                    true
                }
                Err(e) => {
                    s.state = State::Failed;
                    s.tries = s.tries.saturating_add(1);
                    s.next_try_ms = Some(now + backoff_ms(s.tries));
                    s.last_error = Some(e);
                    false
                }
            }
        })
    })
    .await
    .unwrap_or(false);
    if ok {
        tracing::info!("offline place names: {} downloaded", dataset.name());
        super::travel::load_towns(app).await;
    }
    true
}

/// The step every [`EVERY`], the first at once. Started by the program on a server that serves its data.
pub fn spawn(app: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tick(&app).await;
            tokio::time::sleep(EVERY).await;
        }
    })
}

/// `/geocode/status` `offline_data.download`.
pub fn status_json(app: &AppState) -> Value {
    let s = state(app);
    json!({
        "state": s.state.name(), "dataset": (!s.dataset.is_empty()).then_some(s.dataset), "tries": s.tries,
        "last_error": s.last_error, "next_try_ms": s.next_try_ms, "last_used_ms": s.last_used_ms, "towns": s.towns,
    })
}

/// The `/network` outbound row: on while the server may fetch the list (or a download runs).
pub fn network_row(app: &AppState) -> Value {
    let s = state(app);
    let host = super::settings::host_of(places::geocode::download::DEFAULT_GEONAMES_URL);
    json!({ "purpose": "geonames_download", "host": host, "enabled": s.allowed || s.state == State::Running,
            "last_used_ms": s.last_used_ms })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_grows_then_stays_at_a_day() {
        let got: Vec<u64> = (1..=8).map(backoff_ms).collect();
        assert_eq!(got, [60_000, 300_000, 1_800_000, 7_200_000, 21_600_000, 86_400_000, 86_400_000, 86_400_000]);
        assert_eq!(backoff_ms(0), 60_000);
    }

    #[test]
    fn datasets_by_name() {
        assert_eq!(dataset_named("cities500"), Dataset::Cities500);
        assert_eq!(dataset_named("cities1000"), Dataset::Cities1000);
        assert_eq!(dataset_named("nope"), Dataset::default());
    }
}
