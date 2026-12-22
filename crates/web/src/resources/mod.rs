//! One module per resource group of docs/ui-api.md, each with its own `routes()`, so they are built in parallel
//! without touching the same file. The guard (`crate::policy`) checks sign-in, roles, the CSRF header and cars for
//! all of them.

use crate::AppState;
use axum::Router;

pub mod app_logs;
pub mod battery;
pub mod car_picture;
pub mod certificate;
pub mod charges;
pub mod drives;
pub mod efficiency;
pub mod feeds;
pub mod fleet;
pub mod full_rebuild;
pub mod geonames;
pub mod imports;
pub mod invoices;
pub mod link;
pub mod live_link;
pub mod logs;
pub mod mqtt;
pub mod mqtt_broker;
pub mod mqtt_broker_topics;
pub mod notices;
pub mod now;
pub mod overview;
pub mod parked;
pub mod pi_logs;
pub mod places;
pub mod release;
pub mod settings;
pub mod software;
pub mod statistics;
pub mod stream_deck;
pub mod system;
pub mod tesla;
pub mod teslafi;
pub mod teslamate_local;
pub mod timeline;
pub mod tokens;
pub mod travel;
pub mod update_offers;
pub mod wall_connector;
pub mod wall_connector_report;

pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(fleet::routes())
        .merge(car_picture::routes())
        .merge(now::routes())
        .merge(timeline::routes())
        .merge(drives::routes())
        .merge(charges::routes())
        .merge(parked::routes())
        .merge(battery::routes())
        .merge(efficiency::routes())
        .merge(statistics::routes())
        .merge(travel::routes())
        .merge(software::routes())
        .merge(update_offers::routes())
        .merge(places::routes())
        .merge(logs::routes())
        .merge(app_logs::routes())
        .merge(link::routes())
        .merge(pi_logs::routes())
        .merge(settings::routes())
        .merge(mqtt::routes())
        .merge(mqtt_broker::routes())
        .merge(certificate::routes())
        .merge(stream_deck::routes())
        .merge(live_link::routes())
        .merge(imports::routes())
        .merge(system::routes())
        .merge(full_rebuild::routes())
        .merge(notices::routes())
        .merge(tokens::routes())
        .merge(tesla::routes())
        .merge(teslafi::routes())
        .merge(invoices::routes())
        .merge(teslamate_local::routes())
        .merge(wall_connector::routes())
        .merge(wall_connector_report::routes())
        .merge(release::routes())
        .merge(overview::routes())
        .merge(feeds::routes())
}
