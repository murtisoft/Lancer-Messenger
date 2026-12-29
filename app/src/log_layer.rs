//! Console logging, plus a copy of the app's own `tracing` warnings and errors in the debug log.

use std::{fmt::Debug, sync::Mutex};

use tracing::{
    field::{Field, Visit},
    Event, Level, Subscriber,
};
use tracing_subscriber::{
    filter::{LevelFilter, Targets},
    layer::{Context, SubscriberExt},
    util::SubscriberInitExt,
    Layer,
};

struct ToDebugLog;

#[derive(Default)]
struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S: Subscriber> Layer<S> for ToDebugLog {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let meta = event.metadata();
        // `debuglog`'s own events are in the file already
        if *meta.level() > Level::WARN || !meta.target().starts_with("lancer") || meta.target() == "lancer_core::debuglog" {
            return;
        }
        let mut message = Message::default();
        event.record(&mut message);
        // a warning repeated for every packet or frame must not fill the file
        static LAST: Mutex<String> = Mutex::new(String::new());
        let Ok(mut last) = LAST.lock() else { return };
        if *last != message.0 {
            lancer_core::debuglog::record(meta.level().as_str(), &message.0);
            *last = message.0;
        }
    }
}

/// Install the subscriber; `RUST_LOG` filters the console only.
pub fn init() {
    let console = std::env::var("RUST_LOG").ok().and_then(|v| v.parse::<Targets>().ok()).unwrap_or_else(|| Targets::new().with_default(LevelFilter::INFO));
    tracing_subscriber::registry().with(tracing_subscriber::fmt::layer().with_filter(console)).with(ToDebugLog).init();
}
