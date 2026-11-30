//! Which charger a charge (or a charging second) was on when no input said it ([`crate::ChargeKind`] unknown): told
//! from what else is known of it. Never stored as if an input said it: imports and inputs that leave the kind out
//! (TeslaFi without `fast_charger_present`, TeslaMate's MQTT, a TeslaMate backup with it NULL) store none, and a stored
//! charge with no kind is told when shown, marked as inferred.

use crate::{ChargeKind, PlaceKind};

/// The most an AC charge can take on the cars this serves (kW): 48 A on a 240 V line, 16 A on three 230 V phases.
pub const AC_MAX_KW: f64 = 11.5;

/// Above this charge power (kW) no onboard charger can be the one: a DC charger.
pub const DC_MIN_KW: f64 = 25.0;

/// A charger voltage above this (V) with no AC phases is the pack's own (a DC charger feeds the pack directly at its
/// 300-800 V); an AC line is 100-277 V a phase.
pub const DC_MIN_V: f64 = 300.0;

/// A charge this long (ms) that never went above [`AC_MAX_KW`] is AC wherever it was: a DC charger tapers below it
/// only for a few minutes at the very top.
pub const SLOW_LONG_MS: u64 = 30 * 60_000;

/// What is known of a charge besides its kind. All optional.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct KindHints {
    /// AC phases in use while charging (1 to 3; the Tesla API's count already turned into phases).
    pub phases: Option<f64>,
    /// The charger voltage the car reported while charging, V.
    pub charger_voltage_v: Option<f64>,
    /// The highest charge power, kW (or a sane average where the highest is not known).
    pub power_kw: Option<f64>,
    /// The kind of saved place the charge was at.
    pub place: Option<PlaceKind>,
    /// How long it charged, ms.
    pub charging_ms: Option<u64>,
}

/// Why a kind was inferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KindWhy {
    /// The car charged on AC phases.
    AcPhases,
    /// The charger voltage was the pack's, with no AC phases.
    PackVoltage,
    /// More power than any onboard charger takes.
    FastPower,
    /// At most AC power, for a long time.
    SlowForLong,
    /// At most AC power at home or work.
    SlowAtHomeOrWork,
    /// At a saved charger place (a Supercharger).
    ChargerPlace,
}

impl KindWhy {
    /// The API's word.
    pub fn word(self) -> &'static str {
        match self {
            KindWhy::AcPhases => "ac_phases",
            KindWhy::PackVoltage => "pack_voltage",
            KindWhy::FastPower => "fast_power",
            KindWhy::SlowForLong => "slow_for_long",
            KindWhy::SlowAtHomeOrWork => "slow_at_home_or_work",
            KindWhy::ChargerPlace => "charger_place",
        }
    }

    /// The reason as a sentence to show with the kind.
    pub fn sentence(self) -> &'static str {
        match self {
            KindWhy::AcPhases => "No input said which charger; the car reported AC phases in use, so AC.",
            KindWhy::PackVoltage => {
                "No input said which charger; the charger voltage was the pack's (over 300 V) with no AC phases, so DC."
            }
            KindWhy::FastPower => "No input said which charger; it charged at over 25 kW, more than AC can, so DC.",
            KindWhy::SlowForLong => {
                "No input said which charger; it charged for over 30 min at no more than 11.5 kW (AC power), so AC."
            }
            KindWhy::SlowAtHomeOrWork => {
                "No input said which charger; it charged at home or work at no more than 11.5 kW (AC power), so AC."
            }
            KindWhy::ChargerPlace => "No input said which charger; it was at a saved charger place, so DC.",
        }
    }
}

/// The kind a charge most likely was on, and why; `None` when nothing known tells.
pub fn infer_charge_kind(h: &KindHints) -> Option<(ChargeKind, KindWhy)> {
    let phases = h.phases.filter(|p| p.is_finite() && *p >= 1.0);
    if phases.is_some() {
        return Some((ChargeKind::Ac, KindWhy::AcPhases));
    }
    if h.charger_voltage_v.is_some_and(|v| v.is_finite() && v > DC_MIN_V) {
        return Some((ChargeKind::Dc, KindWhy::PackVoltage));
    }
    let power = h.power_kw.filter(|p| p.is_finite() && *p > 0.0);
    if power.is_some_and(|p| p > DC_MIN_KW) {
        return Some((ChargeKind::Dc, KindWhy::FastPower));
    }
    let slow = power.is_some_and(|p| p <= AC_MAX_KW);
    if slow && h.charging_ms.is_some_and(|ms| ms >= SLOW_LONG_MS) {
        return Some((ChargeKind::Ac, KindWhy::SlowForLong));
    }
    if slow && matches!(h.place, Some(PlaceKind::Home | PlaceKind::Work)) {
        return Some((ChargeKind::Ac, KindWhy::SlowAtHomeOrWork));
    }
    if h.place == Some(PlaceKind::Charger) {
        return Some((ChargeKind::Dc, KindWhy::ChargerPlace));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(h: KindHints) -> Option<ChargeKind> {
        infer_charge_kind(&h).map(|(k, _)| k)
    }

    #[test]
    fn phases_say_ac_and_the_pack_voltage_says_dc() {
        assert_eq!(
            kind(KindHints { phases: Some(3.0), charger_voltage_v: Some(230.0), ..KindHints::default() }),
            Some(ChargeKind::Ac)
        );
        // (phases win over a voltage that reads high)
        assert_eq!(
            kind(KindHints { phases: Some(1.0), charger_voltage_v: Some(390.0), ..KindHints::default() }),
            Some(ChargeKind::Ac)
        );
        assert_eq!(kind(KindHints { charger_voltage_v: Some(380.0), ..KindHints::default() }), Some(ChargeKind::Dc));
        // a 240 V line alone says nothing
        assert_eq!(kind(KindHints { charger_voltage_v: Some(240.0), ..KindHints::default() }), None);
        // no phases (0) is no phase count
        assert_eq!(kind(KindHints { phases: Some(0.0), ..KindHints::default() }), None);
    }

    #[test]
    fn power_and_place_tell_the_rest() {
        let at = |place, power, min: u64| KindHints {
            place,
            power_kw: Some(power),
            charging_ms: Some(min * 60_000),
            ..KindHints::default()
        };
        assert_eq!(infer_charge_kind(&at(None, 120.0, 20)), Some((ChargeKind::Dc, KindWhy::FastPower)));
        assert_eq!(
            infer_charge_kind(&at(Some(PlaceKind::Home), 11.0, 5)),
            Some((ChargeKind::Ac, KindWhy::SlowAtHomeOrWork))
        );
        assert_eq!(
            infer_charge_kind(&at(Some(PlaceKind::Work), 7.9, 371)),
            Some((ChargeKind::Ac, KindWhy::SlowForLong))
        );
        assert_eq!(infer_charge_kind(&at(None, 7.9, 120)), Some((ChargeKind::Ac, KindWhy::SlowForLong)));
        // short and slow somewhere unknown: could be a DC charger's last minutes
        assert_eq!(kind(at(None, 9.0, 10)), None);
        assert_eq!(kind(at(Some(PlaceKind::Other), 18.0, 60)), None);
        // a saved charger place, at no telling power
        assert_eq!(
            infer_charge_kind(&at(Some(PlaceKind::Charger), 18.0, 10)),
            Some((ChargeKind::Dc, KindWhy::ChargerPlace))
        );
        // slow for long at a charger place: a destination (AC) charger there
        assert_eq!(kind(at(Some(PlaceKind::Charger), 11.0, 120)), Some(ChargeKind::Ac));
        assert_eq!(kind(KindHints::default()), None);
        assert_eq!(kind(KindHints { power_kw: Some(f64::NAN), ..KindHints::default() }), None);
    }
}
