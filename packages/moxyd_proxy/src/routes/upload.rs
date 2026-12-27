use axum::http::{
    HeaderMap,
    header::{CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE},
    request::Parts,
};
use futures::TryStreamExt;
use moxyd_auth::UploadPath;

use super::{Answer, collect_credentials};
use crate::{Shared, error::Refusal, request::Lent, response};

pub async fn upload(
    shared: &Shared,
    parts: &Parts,
    path: &UploadPath,
    body: Lent,
) -> Result<Answer, Refusal> {
    check_headers(&parts.headers)?;
    let credentials = collect_credentials(shared, parts)?;
    let size = parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|size| size.to_str().ok()?.parse().ok());

    let uploaded = shared
        .core
        .upload(path, &credentials, size, body.map_err(Into::into))
        .await?;
    Ok(Answer {
        response: response::uploaded(&shared.urls, &uploaded)?,
        unread: uploaded.repeated,
    })
}

/// The body is stored as it is, so it must be the file itself.
fn check_headers(headers: &HeaderMap) -> Result<(), Refusal> {
    let is_multipart = headers.get(CONTENT_TYPE).is_some_and(|value| {
        let essence = value.as_bytes().split(|&byte| byte == b';').next();
        essence.is_some_and(|essence| {
            essence
                .trim_ascii()
                .eq_ignore_ascii_case(b"multipart/form-data")
        })
    });
    if is_multipart {
        return Err(Refusal::MULTIPART);
    }

    let is_encoded = headers.get_all(CONTENT_ENCODING).iter().any(|value| {
        !value
            .as_bytes()
            .trim_ascii()
            .eq_ignore_ascii_case(b"identity")
    });
    match is_encoded {
        true => Err(Refusal::ENCODED),
        false => Ok(()),
    }
}
