use std::ops::Bound;

use axum::{http::request::Parts, response::Response};
use moxyd_auth::{ObjectPath, UrlName};
use moxyd_core::{Error, Found, Read};

use super::collect_credentials;
use crate::{
    Shared,
    error::Refusal,
    request::{RequestedRange, accepted, matches_etag, range},
    response::{self, CacheHeaders},
};

/// `HEAD` does the same as `GET`, and axum drops the body.
pub async fn read(shared: &Shared, parts: &Parts, path: &ObjectPath) -> Result<Response, Refusal> {
    let headers = &parts.headers;
    let credentials = collect_credentials(shared, parts)?;
    let accepted = accepted(headers);
    let open = || shared.core.open(path, &credentials, &accepted);

    let found = open()?;
    let caching = CacheHeaders::new(&shared.config, path, &found);
    if let Some(etag) = found.etag()
        && matches_etag(headers, etag)
    {
        return Ok(response::not_modified(caching, etag));
    }

    let range = match (&path.name, found.etag()) {
        (UrlName::Orig, Some(etag)) => range(headers, etag),
        _ => None,
    };
    let read = match range {
        None => found.read(..).await?,
        Some(RequestedRange::From(start, end)) => {
            let end = end.map_or(Bound::Unbounded, Bound::Included);
            found.read((Bound::Included(start), end)).await?
        }
        Some(RequestedRange::Last(count)) => read_last(found, open()?, count).await?,
    };

    // Only now it is known for sure which format it is.
    if matches_etag(headers, &read.etag) {
        return Ok(response::not_modified(caching, &read.etag));
    }
    Ok(response::content(path, caching, read, range.is_some()))
}

/// `Core` counts only from the start, so the size is needed first. A range that
/// starts beyond every end gives it, without opening the content.
async fn read_last(found: Found, again: Found, count: u64) -> Result<Read, Error> {
    let size = match found.read(u64::MAX..).await {
        Err(Error::RangeNotSatisfiable { size }) => size,
        // Does not happen, no file is that large.
        other => return other,
    };
    if count == 0 {
        return Err(Error::RangeNotSatisfiable { size });
    }
    again.read(size.saturating_sub(count)..).await
}
