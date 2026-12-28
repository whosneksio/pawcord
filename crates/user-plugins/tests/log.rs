//! What scripts write to the log. Alone in its file, since the scripts' threads need the log of the whole process.

mod common;

use std::fmt::Debug;
use std::sync::{Arc, Mutex};

use common::Bench;
use pawcord_user_plugins::LOG_TARGET;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<(Level, String)>>>);

struct Text(String);

impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S: Subscriber> Layer<S> for Lines {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == LOG_TARGET {
            let mut text = Text(String::new());
            event.record(&mut text);
            let line = (*event.metadata().level(), text.0);
            self.0.lock().unwrap().push(line);
        }
    }
}

#[tokio::test]
async fn every_way_to_write_a_line() {
    let lines = Lines::default();
    let all = tracing_subscriber::registry().with(lines.clone());
    tracing::subscriber::set_global_default(all).unwrap();
    let take = || std::mem::take(&mut *lines.0.lock().unwrap());

    let _bench = Bench::one(
        "",
        r"pawcord.log.debug('a', { b: [1, 'c'], d: null });
          pawcord.log.info('a');
          pawcord.log.warn('a');
          pawcord.log.error('a');
          console.debug('b');
          console.log('b', undefined, 5);
          console.info('b');
          console.warn('b');
          console.error('b');
          console.log('\x1b[32mgreen\x1b[0m \x1b[2J\nnext', { text: '\x1b[31m' });
          const loop = {}; loop.loop = loop;
          console.log(loop, 5n);",
    )
    .await;
    let expected = [
        (Level::DEBUG, r#"a {"b":[1,"c"],"d":null}"#),
        (Level::INFO, "a"),
        (Level::WARN, "a"),
        (Level::ERROR, "a"),
        (Level::DEBUG, "b"),
        (Level::INFO, "b undefined 5"),
        (Level::INFO, "b"),
        (Level::WARN, "b"),
        (Level::ERROR, "b"),
        (
            Level::INFO,
            "\x1b[32mgreen\x1b[0m  [2J next {\"text\":\"\\u001b[31m\"}\x1b[0m",
        ),
        (Level::INFO, "[object Object] 5"),
    ];
    assert_eq!(
        take(),
        expected.map(|(level, text)| (level, text.to_owned()))
    );

    // All levels count together. A slow PC may begin a second one.
    let _bench = Bench::one(
        "",
        "for (let n = 0; n < 500; n++) { console.log(n); pawcord.log.debug(n); }",
    )
    .await;
    let count = take().len();
    assert!((50..=100).contains(&count), "{count}");
}
