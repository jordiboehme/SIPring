//! SIPring rings SIP phones via HTTP requests.

mod check;
mod events;
mod http;
mod models;
mod pages;
mod rings;
mod settings;
pub mod sip;
mod storage;

use std::sync::Arc;

pub use http::router;
pub use settings::Settings;

/// Everything a request handler needs.
pub struct App {
    pub settings: Settings,
    pub configs: storage::ConfigStorage,
    pub events: events::EventStorage,
    pub rings: rings::RingManager,
}

impl App {
    pub fn new(settings: Settings) -> Arc<Self> {
        Arc::new(Self {
            configs: storage::ConfigStorage::new(settings.data_dir.join("config.json")),
            events: events::EventStorage::new(
                settings.data_dir.join("events.jsonl"),
                settings.event_retention_days,
            ),
            rings: rings::RingManager::default(),
            settings,
        })
    }
}
