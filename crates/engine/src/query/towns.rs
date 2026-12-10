//! Names for positions that have none: the offline town list ([`Engine::set_offline_towns`], the nearest GeoNames
//! town within 50 km; nothing is sent anywhere), looked up once per position rounded to about 10 m. Worked out when a
//! row is read, never written into it: a drive, charge or stop with no saved place and no address kept by its source
//! (TeslaMate's, typed by the owner) is named by the town it is in, the stored rows stay as they are, and every row
//! already stored is named the first time it is read after an update.

use crate::Engine;
use places::geocode::{OfflineGeocoder, RoundedPos};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Farthest a position can be from a town and still be called in it, m.
pub(crate) const TOWN_MAX_M: f64 = 50_000.0;

/// The town a position is in, as the offline list gives it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Town {
    pub name: String,
    pub region: Option<String>,
    pub country_code: String,
}

impl Town {
    /// "Town, Region, CC" (the region left out when it is the town's own name or unknown).
    pub(crate) fn line(&self) -> String {
        match &self.region {
            Some(r) if *r != self.name => format!("{}, {r}, {}", self.name, self.country_code),
            _ => format!("{}, {}", self.name, self.country_code),
        }
    }
}

/// The offline town list in use when a read started, and the towns found so far by rounded position.
#[derive(Default)]
pub(crate) struct Towns {
    list: Option<Arc<OfflineGeocoder>>,
    found: Mutex<HashMap<RoundedPos, Option<Town>>>,
}

impl Towns {
    pub(crate) fn new(e: &Engine) -> Towns {
        Towns { list: e.offline_towns(), found: Mutex::default() }
    }

    /// The town at a position (cached per position rounded to about 10 m); `None` with no town list or no town near.
    pub(crate) fn at(&self, lat: f64, lon: f64) -> Option<Town> {
        let g = self.list.as_ref()?;
        let key = RoundedPos::new(lat, lon)?;
        let mut found = self.found.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(t) = found.get(&key) {
            return t.clone();
        }
        let t = g.nearest(key.lat(), key.lon()).filter(|t| t.distance_m <= TOWN_MAX_M).map(|t| Town {
            name: t.name.to_string(),
            region: t.region.map(str::to_string),
            country_code: t.country_code.to_string(),
        });
        found.insert(key, t.clone());
        t
    }

    /// [`Towns::at`] as one line ([`Town::line`]).
    pub(crate) fn line_at(&self, lat: f64, lon: f64) -> Option<String> {
        self.at(lat, lon).map(|t| t.line())
    }
}

/// Which town list an engine has now, for the stamp of an answer kept while it is the same (0: none).
pub(crate) fn list_key(e: &Engine) -> usize {
    e.offline_towns().map_or(0, |g| Arc::as_ptr(&g) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_towns_line_leaves_out_a_region_named_as_the_town() {
        let t = |region: Option<&str>| Town {
            name: "Testville".into(),
            region: region.map(str::to_string),
            country_code: "XA".into(),
        };
        assert_eq!(t(Some("Made-up Region")).line(), "Testville, Made-up Region, XA");
        assert_eq!(t(Some("Testville")).line(), "Testville, XA");
        assert_eq!(t(None).line(), "Testville, XA");
    }

    #[test]
    fn with_no_town_list_no_position_is_named() {
        let towns = Towns::default();
        assert_eq!(towns.at(10.0, 20.0), None);
        assert_eq!(towns.line_at(10.0, 20.0), None);
    }
}
