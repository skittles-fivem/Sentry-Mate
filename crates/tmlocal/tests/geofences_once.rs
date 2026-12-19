#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A geofence of the local TeslaMate is brought in as a place once: the catch-ups after it leave it out, so a place the
//! owner renamed, moved or deleted does not come back. Everything is made up.

use std::collections::BTreeMap;
use tmlocal::catchup::{Columns, Cursor, plan};

/// Which geofences a catch-up with this cursor reads (the end of its query).
fn geofences_read(cursor: &Cursor) -> String {
    let of = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<String>>();
    let cols: Columns = [
        ("cars", of(&["id", "vin", "name"])),
        ("drives", of(&["id", "car_id", "start_date", "end_date"])),
        ("geofences", of(&["id", "name", "latitude", "longitude", "radius"])),
        ("positions", of(&["id", "car_id", "date", "latitude", "longitude"])),
    ]
    .into_iter()
    .map(|(t, c)| (t.to_string(), c))
    .collect();
    let steps = plan(&cols, cursor, &[1]).unwrap();
    let sql = &steps.iter().find(|s| s.table == "geofences").unwrap().sql;
    sql.split_once(" WHERE ").unwrap().1.to_string()
}

#[test]
fn a_geofence_is_read_once() {
    // a new connection: all of them
    assert_eq!(geofences_read(&Cursor::default()), "TRUE ORDER BY id) TO STDOUT");
    // those brought in are left out, a new one comes in
    let mut cursor = Cursor { cars: BTreeMap::from([(1, 1_800_000_000_000)]), ..Cursor::default() };
    cursor.geofences = Some([3, 7].into());
    assert_eq!(geofences_read(&cursor), "id NOT IN (3, 7) ORDER BY id) TO STDOUT");
    // also once the car was matched again and is read from its start
    cursor.cars.clear();
    assert_eq!(geofences_read(&cursor), "id NOT IN (3, 7) ORDER BY id) TO STDOUT");
    // a TeslaMate that had none: its first one comes in
    let cursor =
        Cursor { cars: BTreeMap::from([(1, 1_800_000_000_000)]), geofences: Some([].into()), ..Cursor::default() };
    assert_eq!(geofences_read(&cursor), "TRUE ORDER BY id) TO STDOUT");
}

/// A cursor of the version that read every geofence each time: what is gone from the places was taken away by the
/// owner, so none is read.
#[test]
fn a_cursor_stored_before_the_geofences_were_kept_brings_none_back() {
    let old: Cursor = serde_json::from_str(r#"{"cars":{"1":1800000000000},"ids":{"1":{"drives":4}}}"#).unwrap();
    assert_eq!(old.geofences, None);
    assert_eq!(geofences_read(&old), "FALSE ORDER BY id) TO STDOUT");
    // and the ids are kept with the rest from then on
    let kept = Cursor { geofences: Some([3].into()), ..old };
    let back: Cursor = serde_json::from_str(&serde_json::to_string(&kept).unwrap()).unwrap();
    assert_eq!(back, kept);
}
