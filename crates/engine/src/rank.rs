//! Which of two values of the car's Now is shown: the rules the stored Now is merged by ([`crate::pipeline`]) and
//! the Overview's live values are put over it by ([`crate::query::now::with_live_as`]), so both rank inputs alike.
//! Pure: no db, no clock.

use model::{Input, SocBasis, SourceOrder};

/// Values whose SMO reading beats a newer API one for a minute: the API's times lag behind the car. (For `soc` this
/// orders the API inputs among themselves; the screen's figure over theirs is [`soc_takes`].)
pub(crate) const FAST_FIELDS: &[&str] =
    &["lat", "lon", "gps_accuracy_m", "elevation_m", "speed_kmh", "gear", "battery_power_kw", "soc"];

/// How long an SMO value of a fast field beats a newer API value (ms).
pub(crate) const SMO_FAST_WINS_MS: u64 = 60_000;

/// A battery % from a source lower in [`soc_rank`] is shown only once the higher one has sent none for this long
/// (ms): the car's screen figure stays while it comes, and an API's `battery_level` (which can be minutes old, or
/// another input's figure sent again with a new time) does not flip it.
pub(crate) const SOC_FALLBACK_AFTER_MS: u64 = 600_000;

/// Whether `input`'s value of `field` recorded at `t` replaces the one kept (`kept`: when it was recorded and which
/// input sent it; none kept: it does), the inputs winning in `order` (the car's).
pub(crate) fn takes(field: &str, t: u64, input: Input, kept: Option<(u64, Input)>, order: &SourceOrder) -> bool {
    let Some((kept, kept_from)) = kept else { return true };
    if kept_from != input && FAST_FIELDS.contains(&field) {
        // the input that wins (in the car's order: by default SMO over the APIs, the Tesla API over TeslaFi) keeps its
        // value a minute
        return if order.rank(input) < order.rank(kept_from) {
            t.saturating_add(SMO_FAST_WINS_MS) >= kept
        } else {
            t > kept.saturating_add(SMO_FAST_WINS_MS)
        };
    }
    t >= kept
}

/// The rank of a battery % from `input` with this basis: 0 the car's screen figure on CAN (SMO), 1 an API input's
/// `battery_level` (the Tesla API, TeslaFi, local TeslaMate: the car's own figure as it reports it), 2 Sentry Mate's
/// estimate (the pack's energy, the rated range), which is never shown.
pub(crate) fn soc_rank(input: Input, basis: Option<SocBasis>) -> u8 {
    match (input, basis) {
        (_, Some(b)) if b.is_estimate() => 2,
        (Input::Smo, _) => 0,
        _ => 1,
    }
}

/// Whether the car's battery % from `input` recorded at `t` replaces the kept one (`kept`: when it was recorded,
/// which input sent it and its basis; none kept: it does): from the same rank the newer one (among the API inputs,
/// the car's `order` as for any value); from a higher rank once it is no more than [`SOC_FALLBACK_AFTER_MS`] older
/// than the kept one; from a lower rank only once it is more than that newer (the higher source has sent nothing for
/// that long). Never by what came last alone, so inputs that come in turn do not flip it.
pub(crate) fn soc_takes(
    t: u64,
    input: Input,
    kept: Option<(u64, Input, Option<SocBasis>)>,
    order: &SourceOrder,
) -> bool {
    let Some((kept_t, kept_from, kept_basis)) = kept else { return true };
    let (new, kept) = (soc_rank(input, None), soc_rank(kept_from, kept_basis));
    if kept == 2 {
        // (an estimate a Now kept from before: any figure of the car's replaces it)
        return true;
    }
    match new.cmp(&kept) {
        std::cmp::Ordering::Equal if new == 0 => t >= kept_t,
        std::cmp::Ordering::Equal => takes("soc", t, input, Some((kept_t, kept_from)), order),
        std::cmp::Ordering::Less => t.saturating_add(SOC_FALLBACK_AFTER_MS) >= kept_t,
        std::cmp::Ordering::Greater => t > kept_t.saturating_add(SOC_FALLBACK_AFTER_MS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api_first() -> SourceOrder {
        serde_json::from_str(r#"["tesla_api","smo","teslafi_api","teslamate_local"]"#).unwrap_or_default()
    }

    #[test]
    fn nothing_kept_is_always_taken() {
        let o = SourceOrder::default();
        assert!(takes("speed_kmh", 0, Input::TeslaApi, None, &o));
        assert!(soc_takes(0, Input::TeslaApi, None, &o));
    }

    #[test]
    fn a_slow_value_goes_to_the_newer_or_as_new_whoever_sent_it() {
        let o = SourceOrder::default();
        assert!(takes("battery_temp_c", 1_000, Input::TeslaApi, Some((1_000, Input::Smo)), &o));
        assert!(!takes("battery_temp_c", 999, Input::Smo, Some((1_000, Input::TeslaApi)), &o));
        assert!(takes("battery_temp_c", 1_000, Input::Smo, Some((1_000, Input::Smo)), &o));
    }

    #[test]
    fn a_fast_value_of_the_higher_input_holds_a_minute_against_a_newer_lower_one() {
        let o = SourceOrder::default();
        let t = 1_000_000;
        // SMO (first by default) over a Tesla API value up to a minute newer, not past it
        assert!(takes("speed_kmh", t, Input::Smo, Some((t + SMO_FAST_WINS_MS, Input::TeslaApi)), &o));
        assert!(!takes("speed_kmh", t, Input::Smo, Some((t + SMO_FAST_WINS_MS + 1, Input::TeslaApi)), &o));
        // the API's newer value does not replace SMO's within the minute
        assert!(!takes("speed_kmh", t + SMO_FAST_WINS_MS, Input::TeslaApi, Some((t, Input::Smo)), &o));
        assert!(takes("speed_kmh", t + SMO_FAST_WINS_MS + 1, Input::TeslaApi, Some((t, Input::Smo)), &o));
        // with the Tesla API first, the other way round
        let a = api_first();
        assert!(!takes("speed_kmh", t, Input::Smo, Some((t + 1, Input::TeslaApi)), &a));
        assert!(takes("speed_kmh", t + 1, Input::TeslaApi, Some((t + SMO_FAST_WINS_MS, Input::Smo)), &a));
    }

    #[test]
    fn the_screen_battery_figure_holds_ten_minutes_against_an_api_one() {
        let o = SourceOrder::default();
        let t = 10_000_000;
        assert!(soc_takes(t, Input::Smo, Some((t + SOC_FALLBACK_AFTER_MS, Input::TeslaApi, None)), &o));
        assert!(!soc_takes(t, Input::Smo, Some((t + SOC_FALLBACK_AFTER_MS + 1, Input::TeslaApi, None)), &o));
        assert!(!soc_takes(t + SOC_FALLBACK_AFTER_MS, Input::TeslaApi, Some((t, Input::Smo, None)), &o));
        assert!(soc_takes(t + SOC_FALLBACK_AFTER_MS + 1, Input::TeslaApi, Some((t, Input::Smo, None)), &o));
        // an estimate kept goes to any figure of the car's
        let est = Some(SocBasis::BmsEnergy);
        assert!(soc_takes(0, Input::TeslaApi, Some((t, Input::Smo, est)), &o));
        // SMO against SMO: the newer or as new
        assert!(soc_takes(t, Input::Smo, Some((t, Input::Smo, None)), &o));
        assert!(!soc_takes(t - 1, Input::Smo, Some((t, Input::Smo, None)), &o));
    }
}
