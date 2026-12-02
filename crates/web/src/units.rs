//! Units. The API is metric and names the unit in each field (`_km`, `_kwh`, `_c`, `_kpa`, ...) and never converts:
//! pages apply the person's choices. These are the choices themselves, with the server's defaults
//! ([`Defaults`], set from `/api/v1/settings`) that a person's preferences start from.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Distance {
    #[default]
    Km,
    Mi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Temperature {
    #[default]
    C,
    F,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Pressure {
    #[default]
    Bar,
    Psi,
}

/// Which range is shown: the one the car's own screen shows (`car`, the default), or the ideal range. The car's
/// screen figure is the rated range (a Model 3 or Y shows only that), so `car` reads `range_km`; `rated`, what it was
/// called before, is still accepted everywhere and means `car` ([`Range::parse`]). A Model S or X can set its screen to
/// Typical (the ideal range) instead, and nothing Sentry Mate reads says so (it is not on the CAN bus, and no stored
/// value of the Tesla API's `gui_settings` is kept), so for such a car `car` is not what its screen shows and the
/// person chooses `ideal`; the settings pages and help say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Range {
    #[default]
    #[serde(alias = "rated")]
    Car,
    Ideal,
}

impl Range {
    /// The range a word names: `car` (or `rated`, its old name) or `ideal`.
    pub fn parse(word: &str) -> Option<Range> {
        match word {
            "car" | "rated" => Some(Range::Car),
            "ideal" => Some(Range::Ideal),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Units {
    pub distance: Distance,
    pub temperature: Temperature,
    pub pressure: Pressure,
}

/// The allowed words of each unit, for field errors.
pub const DISTANCE: &[&str] = &["km", "mi"];
pub const TEMPERATURE: &[&str] = &["c", "f"];
pub const PRESSURE: &[&str] = &["bar", "psi"];
pub const RANGE: &[&str] = &["car", "ideal"];
/// Words that are also taken for a range, as the one in [`RANGE`] they stand for ([`Range::parse`]).
pub const RANGE_ALSO: &[&str] = &["rated"];

/// What everyone's preferences start from until they choose (server-wide, `/api/v1/settings`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Defaults {
    pub units: Units,
    pub range: Range,
    /// Car ids (`c<n>`) in the server's order; each person's list shows only the cars they see.
    pub car_order: Vec<String>,
}

/// Unit conversions for the few places the server itself writes a unit (texts, CSV headers stay metric).
pub fn km_to_mi(km: f64) -> f64 {
    km / 1.609_344
}

pub fn c_to_f(c: f64) -> f64 {
    c * 9.0 / 5.0 + 32.0
}

pub fn kpa_to_psi(kpa: f64) -> f64 {
    kpa / 6.894_757
}

pub fn kpa_to_bar(kpa: f64) -> f64 {
    kpa / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_range_the_car_shows_is_the_default_and_rated_is_its_old_name() {
        assert_eq!(Range::default(), Range::Car);
        assert_eq!(serde_json::to_value(Range::Car).unwrap(), "car");
        assert_eq!(serde_json::to_value(Range::Ideal).unwrap(), "ideal");
        // a settings file written before `car` holds `rated`
        assert_eq!(serde_json::from_str::<Range>("\"rated\"").unwrap(), Range::Car);
        assert_eq!(serde_json::from_str::<Range>("\"car\"").unwrap(), Range::Car);
        assert_eq!(serde_json::from_str::<Range>("\"ideal\"").unwrap(), Range::Ideal);
        assert_eq!(
            ["car", "rated", "ideal", "far", ""].map(Range::parse),
            [Some(Range::Car), Some(Range::Car), Some(Range::Ideal), None, None]
        );
        // every word of RANGE and RANGE_ALSO names a range
        assert!(RANGE.iter().chain(RANGE_ALSO).all(|w| Range::parse(w).is_some()));
    }
}
