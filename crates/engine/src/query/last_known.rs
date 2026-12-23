//! What is last known of a car that an import alone knows (one sold before this server, say): it has no newest values
//! ([`super::now::NowView::at_ms`] is null), and its newest imported drive and charge say where it was left and with
//! how much in the battery. Told beside the Now ([`super::now::NowView::last_known`]) and never as a part of it: its
//! state stays unknown, and what goes by the Now's values (MQTT, the notices, the Stream Deck, the car's events) has
//! nothing of it. Worked out when read, nothing is stored.
//!
//! Each value is the newest of the two rows that have it, at that row's end; the range is of the row the battery % is
//! from, as one of another moment would not go with it.

use super::now::{At, Location, V, vf};
use super::system::Shown;
use super::{Address, PlaceBrief, QResult, SourceRef, place_ref};
use crate::Engine;
use model::{CarId, Charge, Drive, Origin, Position, Source};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LastKnown {
    /// When the newest imported drive or charge ended.
    pub at_ms: u64,
    /// The import that row is of.
    pub sources: Vec<SourceRef>,
    pub soc_pct: Option<V<f64>>,
    pub range_km: Option<V<f64>>,
    pub odometer_km: Option<V<f64>>,
    pub location: Option<Location>,
}

/// The end of a drive or charge.
struct End {
    at: At,
    soc: Option<f64>,
    range_km: Option<f64>,
    odometer_km: Option<f64>,
    position: Option<Position>,
    address: Option<String>,
}

fn at(end_ms: u64, source: Source) -> Option<At> {
    Some(At(end_ms, Origin::Import(source.site()?)))
}

fn of_drive(d: Drive) -> Option<End> {
    Some(End {
        at: at(d.end_ms, d.source)?,
        soc: d.end_soc,
        range_km: d.end_range_km,
        odometer_km: d.end_odometer_km,
        position: d.end,
        address: d.end_address,
    })
}

fn of_charge(c: Charge) -> Option<End> {
    Some(End {
        at: at(c.end_ms.max(c.start_ms), c.source)?,
        soc: c.end_soc,
        range_km: c.end_range_km,
        odometer_km: c.position.as_ref().and_then(|p| p.odometer_km),
        position: c.position,
        address: c.address,
    })
}

/// The newest row shown of the car.
fn newest<T: db::Item>(e: &Engine, car: CarId, shown: &Shown) -> QResult<Option<T>> {
    let mut out = None;
    super::drives::each_by::<T>(e, car, 0, u64::MAX, None, shown, true, 8, |row| {
        out = Some(row);
        Ok(false)
    })?;
    Ok(out)
}

/// What is last known of `car`; none for a car with rows of its own inputs, or with no imported drive or charge.
pub(crate) fn last_known(e: &Engine, car: CarId) -> QResult<Option<LastKnown>> {
    if super::timeline::imported_history_end(e, car)?.is_none() {
        return Ok(None);
    }
    let shown = Shown::new(e, car, None)?;
    let drive = newest::<Drive>(e, car, &shown)?.and_then(of_drive);
    let charge = newest::<Charge>(e, car, &shown)?.and_then(of_charge);
    let mut ends: Vec<End> = drive.into_iter().chain(charge).collect();
    ends.sort_by_key(|x| std::cmp::Reverse(x.at.0));
    let Some(last) = ends.first() else { return Ok(None) };
    let charged = ends.iter().find(|x| x.soc.is_some());
    let location = ends.iter().find_map(|x| Some((x, x.position.as_ref()?))).map(|(x, p)| {
        let place = e.places().place_at(p.lat, p.lon).map(|p| PlaceBrief { id: place_ref(p.id), name: p.name.clone() });
        let short = x.address.clone().or_else(|| super::towns::Towns::new(e).line_at(p.lat, p.lon));
        Location {
            lat: vf(Some(p.lat), 6, x.at),
            lon: vf(Some(p.lon), 6, x.at),
            accuracy_m: None,
            elevation_m: None,
            heading_deg: None,
            place,
            address: short.map(|s| Address { short: Some(s), ..Address::default() }),
        }
    });
    Ok(Some(LastKnown {
        at_ms: last.at.0,
        sources: vec![last.at.1.into()],
        soc_pct: charged.and_then(|x| vf(x.soc, 1, x.at)),
        range_km: charged.and_then(|x| vf(x.range_km, 1, x.at)),
        odometer_km: ends.iter().find_map(|x| vf(x.odometer_km, 1, x.at)),
        location,
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::query::now::{now_view, published_now};
    use crate::query::vehicle::BuildRead;
    use std::sync::Arc;

    const H: u64 = 3_600_000;
    const T: u64 = 1_700_000_000_000;

    fn car() -> (tempfile::TempDir, Engine, CarId) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let car = db
            .create_car(model::Car {
                id: 0,
                name: "Made-up".into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 0,
                inputs: Default::default(),
            })
            .unwrap()
            .id;
        let e = Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default());
        (dir, e, car)
    }

    fn drive(car: CarId, source: Source, start_ms: u64) -> Drive {
        let end_ms = start_ms + H;
        Drive {
            id: if source == Source::Live {
                timeline::drive_id(car, start_ms)
            } else {
                crate::importer::imported_id_of(source, car, (start_ms / H) as i64)
            },
            car,
            start_ms,
            end_ms,
            start: None,
            end: Some(Position { t_ms: end_ms, lat: -30.0, lon: -140.0, ..Position::default() }),
            start_place: None,
            end_place: None,
            start_address: None,
            end_address: Some("1 Example Road".into()),
            start_odometer_km: Some(4980.0),
            end_odometer_km: Some(5000.0),
            distance_km: Some(20.0),
            speed_max_kmh: None,
            power_max_kw: None,
            power_min_kw: None,
            energy_used_kwh: None,
            start_soc: Some(60.0),
            end_soc: Some(55.0),
            start_range_km: Some(260.0),
            end_range_km: Some(240.0),
            outside_temp_avg_c: None,
            inside_temp_avg_c: None,
            ascent_m: None,
            descent_m: None,
            source,
            inputs: if source == Source::Live { model::Inputs::SMO } else { model::Inputs::NONE },
            rules_version: timeline::RULES_VERSION,
        }
    }

    fn charge(car: CarId, start_ms: u64) -> Charge {
        Charge {
            id: crate::importer::imported_id_of(Source::Teslamate, car, 1),
            car,
            start_ms,
            end_ms: start_ms + H,
            position: None,
            place: None,
            address: None,
            kind: Some(model::ChargeKind::Ac),
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: Some(10.0),
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: Some(55.0),
            end_soc: Some(70.0),
            start_range_km: None,
            end_range_km: None,
            power_max_kw: None,
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: Source::Teslamate,
            inputs: Default::default(),
            rules_version: timeline::RULES_VERSION,
        }
    }

    fn seen(e: &Engine, car: CarId) -> Option<LastKnown> {
        let n = now_view(e, car, BuildRead::Kept).unwrap();
        // (never as the car's own newest values, nor to what publishes them)
        assert!(n.soc_pct.is_none() && n.range_km.is_none() && n.odometer_km.is_none() && n.location.is_none());
        assert_eq!((n.state, n.at_ms), ("unknown", None));
        assert!(published_now(e, car).unwrap().is_none());
        n.last_known
    }

    #[test]
    fn a_car_only_an_import_knows_has_what_its_newest_rows_say() {
        let (_dir, e, car) = car();
        assert_eq!(seen(&e, car), None, "nothing imported");
        e.db().upsert(car, &[drive(car, Source::Teslamate, T), drive(car, Source::Teslamate, T - 50 * H)]).unwrap();
        let k = seen(&e, car).unwrap();
        let end = T + H;
        assert_eq!((k.at_ms, k.sources[0].kind), (end, "import"));
        assert_eq!(k.sources[0].site, Some("teslamate"));
        let told = |x: Option<V<f64>>| x.map(|x| (x.value, x.at_ms));
        assert_eq!(told(k.soc_pct), Some((55.0, end)));
        assert_eq!(told(k.range_km), Some((240.0, end)));
        assert_eq!(told(k.odometer_km), Some((5000.0, end)));
        let l = k.location.unwrap();
        assert_eq!((told(l.lat), told(l.lon)), (Some((-30.0, end)), Some((-140.0, end))));
        assert_eq!(l.address.unwrap().short.as_deref(), Some("1 Example Road"));

        // a charge after it: its battery %, and no range of before it; where it stood and how far it came stay the
        // drive's, at the drive's time
        e.db().upsert(car, &[charge(car, T + 5 * H)]).unwrap();
        let k = seen(&e, car).unwrap();
        assert_eq!((k.at_ms, told(k.soc_pct), told(k.range_km)), (T + 6 * H, Some((70.0, T + 6 * H)), None));
        assert_eq!(told(k.odometer_km), Some((5000.0, end)));
        assert_eq!(told(k.location.unwrap().lat), Some((-30.0, end)));
    }

    #[test]
    fn a_car_with_data_of_its_own_has_none() {
        let (_dir, e, car) = car();
        e.db().upsert(car, &[drive(car, Source::Teslamate, T), drive(car, Source::Live, T - 50 * H)]).unwrap();
        assert_eq!(seen(&e, car), None);
    }
}
