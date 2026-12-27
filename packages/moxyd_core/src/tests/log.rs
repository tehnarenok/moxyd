use std::{
    fmt,
    sync::{Arc, Mutex, OnceLock},
};

use tracing::{
    Dispatch, Event, Level, Metadata, Subscriber,
    field::{Field, Visit},
    span,
};

use super::*;

type Values = Vec<(&'static str, String)>;

/// Level and fields of every event of this crate.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<(Level, Values)>>>);

/// Becomes the subscriber of this thread until the guard is dropped.
///
/// With only one subscriber in the process, `tracing` asks the thread that comes
/// first to an event whether it is wanted, and remembers the answer for all. That
/// can be the thread of another test, which has none. A second one prevents it.
fn listen() -> (Log, tracing::subscriber::DefaultGuard) {
    static SECOND: OnceLock<Dispatch> = OnceLock::new();
    SECOND.get_or_init(|| Dispatch::new(Log::default()));
    let log = Log::default();
    let guard = tracing::subscriber::set_default(log.clone());
    (log, guard)
}

impl Log {
    /// Warnings and errors.
    fn problems(&self) -> Vec<(Level, Values)> {
        let mut events = self.0.lock().unwrap().clone();
        events.retain(|(level, _)| *level <= Level::WARN);
        events
    }
}

struct Fields(Values);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.push((field.name(), format!("{value:?}")));
    }
}

impl Subscriber for Log {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target().starts_with("moxyd_core")
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields(vec![]);
        event.record(&mut fields);
        let level = *event.metadata().level();
        self.0.lock().unwrap().push((level, fields.0));
    }

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
}

#[tokio::test]
async fn the_log_names_the_image() {
    let env = Env::new();
    let object = ObjectId {
        bucket: BUCKET.into(),
        tenant: tenant(USER),
        media: MediaType::Images,
        id: uuid::Uuid::now_v7(),
    };
    use moxyd_image::Error as Image;

    let (log, _guard) = listen();
    let store = &env.core.inner.store;
    let err = store.image_failed(&object, Some("a.webp"), Image::Encode("broken".into()));
    assert!(matches!(err, Error::Encode(_)));
    // The client learns about these.
    store.image_failed(&object, None, Image::Busy);
    store.image_failed(&object, None, Image::TooLarge("reason".into()));

    let events = log.problems();
    let [(level, fields)] = &events[..] else {
        panic!("{events:#?}");
    };
    assert_eq!(*level, Level::ERROR);
    let text = format!("{fields:?}");
    for expected in [&object.id.to_string(), "a.webp", "broken"] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
}

/// Tasks run on the thread of the test, so their events are seen too.
#[tokio::test]
async fn a_failed_variant_is_logged_once() {
    let env = Env::with(|config| {
        let images = &mut config.buckets.get_mut(BUCKET).unwrap().images;
        let variants = &mut images.as_mut().unwrap().variants;
        variants.retain(|name, _| name == "first");
    });
    env.break_storage(|_, part| match part {
        Some(Part::Variant(_)) => Action::Fail,
        _ => Action::Pass,
    });

    let (log, _guard) = listen();
    let area = area(USER, MediaType::Images);
    env.upload(&area, png(50, 50)).await.unwrap();
    let events = log.problems();
    assert_eq!(events.len(), 1, "{events:#?}");
}

/// Otherwise nobody can find the image. The conversion does not know it, so it
/// must leave the log to its caller.
#[test]
fn a_failed_encoding_is_logged_with_its_object() {
    let (log, _guard) = listen();
    let _ = Error::from(moxyd_image::Error::Encode("broken".into()));
    for (_, fields) in log.0.lock().unwrap().iter() {
        let has_object = fields.iter().any(|(name, _)| *name == "object");
        assert!(has_object, "{fields:?}");
    }
}
