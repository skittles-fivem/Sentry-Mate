//! The Overview's live feed: the cars whose Overview shows their live CAN stream ([`Engine::set_live_now_cars`]:
//! each car's own switch, kept by the web server), their Now with the stream's values over it
//! ([`crate::query::now::shown_view`]). Memory only: the values are shown, never stored.

use crate::{Engine, lock};
use model::CarId;
use std::collections::HashSet;
use std::sync::Mutex;

/// The engine's part of the Overview's live feed ([`crate::Inner::live_tick`]).
#[derive(Default)]
pub(crate) struct LiveTick {
    /// The cars opted in.
    cars: Mutex<HashSet<CarId>>,
}

impl Engine {
    /// The cars whose Overview shows their live stream, all of them (replacing the set before): set at the start
    /// and each time a car's switch changes. A car not in it has its Now shown as stored, as before.
    pub fn set_live_now_cars(&self, cars: impl IntoIterator<Item = CarId>) {
        *lock(&self.inner.live_tick.cars) = cars.into_iter().collect();
    }

    /// Whether the car's Overview shows its live stream ([`Engine::set_live_now_cars`]).
    pub fn live_now_on(&self, car: CarId) -> bool {
        lock(&self.inner.live_tick.cars).contains(&car)
    }

    /// The cars whose Overview shows their live stream.
    pub fn live_now_cars(&self) -> Vec<CarId> {
        let mut v: Vec<CarId> = lock(&self.inner.live_tick.cars).iter().copied().collect();
        v.sort_unstable();
        v
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod overview_tests {
    use crate::live_can::LiveCanNow;
    use crate::query::now::{LiveMode, NowView, V, now_view, shown_over, with_live_as};
    use model::{Input, Origin, Sample, SourceOrder};

    const T: u64 = 1_800_000_000_000;

    fn stored() -> (tempfile::TempDir, NowView) {
        let (dir, e, car) = crate::live_can::tests::kit();
        let n = now_view(&e, car).unwrap();
        (dir, n)
    }

    fn live(sample: Sample, age_ms: u64) -> LiveCanNow {
        LiveCanNow {
            seen: crate::query::now::live_seen(&sample),
            sample,
            arrived_ms: T + 500,
            age_ms,
            frames: 10,
            gear_held: None,
            charging_held: None,
            time_to_full_since_ms: None,
        }
    }

    fn moving(kph: f64) -> Sample {
        Sample { t_ms: T, speed_kmh: Some(kph), battery_temp_c: Some(25.0), ..Sample::default() }
    }

    fn api_first() -> SourceOrder {
        serde_json::from_str(r#"["tesla_api","smo","teslafi_api","teslamate_local"]"#).unwrap()
    }

    #[test]
    fn the_overview_shows_the_live_values_while_a_frame_came_in_the_fresh_window() {
        let (_d, base) = stored();
        let mut n = base.clone();
        shown_over(&mut n, &live(moving(50.0), 10_000), None, T + 10_500, SourceOrder::default(), 10_000, 5_000);
        let speed = n.speed_kph.unwrap();
        assert_eq!((speed.value, speed.at_ms, speed.origin), (50.0, T, Origin::SmoLive));
        let l = n.live.clone().unwrap();
        assert_eq!((l.state, l.last_frame_ms, l.arrived_ms, l.age_s, l.every_s), ("live", T, T + 500, 10, 5));
        assert_eq!(n.inputs[0].input.kind, "smo_live");
        // a millisecond past it: the stored Now's own values, and the stream said to have stopped
        let mut n = base.clone();
        shown_over(&mut n, &live(moving(50.0), 10_001), None, T + 10_501, SourceOrder::default(), 10_000, 5_000);
        assert_eq!(n.speed_kph, base.speed_kph);
        assert_eq!(n.inputs, base.inputs);
        assert_eq!(n.live.unwrap().state, "stopped");
    }

    #[test]
    fn the_overview_ranks_the_live_values_as_the_stored_now_ranks_its_inputs() {
        let (_d, base) = stored();
        let with_api = |api_at: u64| {
            let mut n = base.clone();
            n.speed_kph = Some(V { value: 80.0, at_ms: api_at, origin: Origin::TeslaApi });
            n
        };
        let shown = |mut n: NowView, order| {
            with_live_as(&mut n, &live(moving(50.0), 1_000), None, T + 1_000, LiveMode::Overview(order));
            n.speed_kph.unwrap().value
        };
        // by default (SMO first) the stream's speed holds against an API value up to a minute newer, not past it
        assert_eq!(shown(with_api(T + 60_000), SourceOrder::default()), 50.0);
        assert_eq!(shown(with_api(T + 60_001), SourceOrder::default()), 80.0);
        // with the Tesla API ranked above SMO its newer value wins
        assert_eq!(shown(with_api(T + 1), api_first()), 80.0);
        assert_eq!(shown(with_api(T - 60_001), api_first()), 50.0);
        // the deck as before: the stream's unless the Now's is newer
        let mut n = with_api(T + 1);
        with_live_as(&mut n, &live(moving(50.0), 1_000), None, T + 1_000, LiveMode::Deck);
        assert_eq!(n.speed_kph.unwrap().value, 80.0);
        // the battery %: the screen's figure on the stream holds ten minutes against a newer API one
        let mut n = base.clone();
        n.soc_pct = Some(V { value: 70.0, at_ms: T + 300_000, origin: Origin::TeslaApi });
        let s = Sample { t_ms: T, soc: Some(71.0), ..Sample::default() };
        with_live_as(&mut n, &live(s, 1_000), None, T + 1_000, LiveMode::Overview(SourceOrder::default()));
        assert_eq!(n.soc_pct.unwrap().value, 71.0);
        assert_eq!(Origin::TeslaApi.input(), Some(Input::TeslaApi));
    }

    #[test]
    fn a_value_the_stream_stopped_giving_falls_back_on_the_overview_and_is_none_on_the_deck() {
        let (_d, base) = stored();
        let mut stored_temp = base.clone();
        stored_temp.battery_c = Some(V { value: 21.0, at_ms: T - 90_000, origin: Origin::Smo });
        // the stream carried the battery's temperature, and no longer gives it
        let mut view = live(Sample { t_ms: T, speed_kmh: Some(10.0), ..Sample::default() }, 1_000);
        view.seen |= crate::query::now::live_seen(&moving(0.0));
        let mut over = stored_temp.clone();
        with_live_as(&mut over, &view, None, T + 1_000, LiveMode::Overview(SourceOrder::default()));
        assert_eq!(over.battery_c, stored_temp.battery_c, "the stored value, with its own source and age");
        assert_eq!(over.speed_kph.unwrap().origin, Origin::SmoLive);
        let mut deck = stored_temp.clone();
        with_live_as(&mut deck, &view, None, T + 1_000, LiveMode::Deck);
        assert_eq!(deck.battery_c, None);
        let speed = deck.speed_kph.unwrap();
        assert_eq!((speed.value, speed.origin), (10.0, Origin::Smo), "the deck's values stay SMO's");
        assert!(deck.inputs.iter().all(|i| i.input.kind != "smo_live"));
    }

    #[test]
    fn a_live_only_car_is_not_stale_and_its_delay_stays_the_stored_datas() {
        let (_d, mut n) = stored();
        assert!(n.stale, "nothing stored arrived");
        n.delay_s = Some(75.0);
        let received = n.received_ms;
        shown_over(&mut n, &live(moving(30.0), 2_000), None, T + 2_500, SourceOrder::default(), 10_000, 5_000);
        assert!(!n.stale);
        assert_eq!((n.delay_s, n.received_ms), (Some(75.0), received));
        assert_eq!(n.at_ms, Some(T));
    }
}
