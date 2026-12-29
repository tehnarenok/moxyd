//! A span, a line in the log and a metric for every operation.

use std::time::{Duration, Instant};

use moxyd_types::{ObjectId, metric, metrics::millis};
use tracing::{Span, debug, field::Empty, info_span};

use crate::{
    error::{Error, Result},
    tree::Part,
};

/// One that has started. Ends without a result if it is only dropped.
pub struct Operation<'a> {
    name: &'static str,
    storage: &'a str,
    object: Option<&'a ObjectId>,
    part: Option<&'a Part>,
    span: Span,
    begin: Instant,
}

impl<'a> Operation<'a> {
    /// `name` is also the value in the metric, so there must be few of them.
    pub fn start(
        name: &'static str,
        storage: &'a str,
        object: Option<&'a ObjectId>,
        part: Option<&'a Part>,
    ) -> Self {
        let span = info_span!(
            "storage",
            otel.name = format!("storage {name}"),
            otel.kind = "client",
            otel.status_code = Empty,
            storage,
            object = object.map(display),
            part = part.map(debug),
            result = Empty,
        );
        Self {
            name,
            storage,
            object,
            part,
            span,
            begin: Instant::now(),
        }
    }

    /// For the work.
    pub fn span(&self) -> Span {
        self.span.clone()
    }

    pub fn finish<T>(self, result: &Result<T>) {
        let duration = self.begin.elapsed();
        self.finish_after(result, duration);
    }

    /// If only a part of the time was spent in the storage.
    pub fn finish_after<T>(self, result: &Result<T>, duration: Duration) {
        let (operation, storage) = (self.name, self.storage);
        let duration_ms = millis(duration);
        let result = outcome(result);
        self.span.record("result", result);
        if result == FAILED {
            self.span.record("otel.status_code", "ERROR");
        }

        let _entered = self.span.enter();
        debug!(
            operation,
            storage,
            object = self.object.map(display),
            part = self.part.map(debug),
            result,
            duration_ms,
            "storage"
        );
        metric!(
            histogram.moxyd.storage.duration_ms = duration_ms,
            storage,
            operation,
            result,
        );
    }
}

const FAILED: &str = "failed";

fn outcome<T>(result: &Result<T>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(Error::NotFound) => "not_found",
        // Not the fault of the storage.
        Err(
            Error::Body(_)
            | Error::RangeNotSatisfiable { .. }
            | Error::Replaced
            | Error::ReservedContent
            | Error::InvalidKey(_)
            | Error::UnknownBucket,
        ) => "refused",
        Err(_) => FAILED,
    }
}
