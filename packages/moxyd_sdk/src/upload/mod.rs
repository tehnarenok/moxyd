//! Sending a file from the backend. See `SPEC.md`, section 5.

mod answer;
mod body;

use std::{pin::pin, time::Duration};

use bytes::Bytes;
use futures_util::{Stream, StreamExt, stream};
use moxyd_auth::Op;
use moxyd_types::MediaType;
use reqwest::{Method, RequestBuilder, header::CONTENT_LENGTH};
use tokio::time::{Instant, sleep, timeout_at};
use tracing::{Instrument, debug, warn};

pub use answer::{Tiles, Uploaded, UploadedImage, UploadedVariant};

use crate::{
    Area,
    error::{BoxError, Error, Result},
    request::failed,
    trace::{self, Call},
};
use body::Progress;

/// Of the token. Only the beginning of the request has to be within it.
const TOKEN_LIFETIME: Duration = Duration::from_secs(300);
/// Longest time without any progress, also while moxyd makes variants.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// After a broken connection, the first attempt can still be running in moxyd.
/// Until it ends, the token is busy.
const BUSY_ATTEMPTS: usize = 10;
const BUSY_DELAY: Duration = Duration::from_millis(500);

/// One upload. Nothing happens before `send` or `send_bytes`.
#[derive(Clone, Debug)]
#[must_use = "nothing is sent before `send` or `send_bytes`"]
pub struct Upload {
    area: Area,
    media: MediaType,
    size: Option<u64>,
    max_size: Option<u64>,
}

/// Why an attempt has no answer.
enum Failure {
    /// Without an answer. Moxyd may have stored the file or not.
    Broken(Error),
    Other(Error),
}

impl Upload {
    pub(crate) fn new(area: Area, media: MediaType) -> Self {
        Self {
            area,
            media,
            size: None,
            max_size: None,
        }
    }

    /// If it is known: moxyd then refuses a file that is too large at once. A body
    /// with another size is an error, and is not stored.
    pub fn size(mut self, size: u64) -> Self {
        self.size = Some(size);
        self
    }

    /// In bytes. Can only lower the limit of moxyd.
    pub fn max_size(mut self, max_size: u64) -> Self {
        self.max_size = Some(max_size);
        self
    }

    /// Sends the stream without collecting it. **If it has an error, nothing is
    /// stored.** So a check that needs the whole file can return one instead of
    /// the end.
    ///
    /// The same if the returned future is dropped before the end.
    pub async fn send<S, E>(self, body: S) -> Result<Uploaded>
    where
        S: Stream<Item = Result<Bytes, E>> + Send,
        E: Into<BoxError>,
    {
        let body = body.map(|part| part.map_err(Into::into));
        called(&self.area, self.send_stream(body)).await
    }

    /// Repeats once if the connection breaks. It cannot be stored twice, because
    /// the token works only once.
    pub async fn send_bytes(self, body: Bytes) -> Result<Uploaded> {
        let area = self.area.clone();
        called(&area, self.send_repeatedly(body)).await
    }

    async fn send_stream(
        &self,
        body: impl Stream<Item = Result<Bytes, BoxError>> + Send,
    ) -> Result<Uploaded> {
        let request = self.request(&self.token()?)?;
        self.attempt(request, body)
            .await
            .map_err(|failure| match failure {
                Failure::Broken(err) | Failure::Other(err) => err,
            })
    }

    async fn send_repeatedly(mut self, body: Bytes) -> Result<Uploaded> {
        let size = body.len() as u64;
        if self.size.is_some_and(|expected| expected != size) {
            return Err(body::WRONG_SIZE);
        }
        self.size = Some(size);
        let token = self.token()?;
        let attempt = async || {
            let part = Ok::<_, BoxError>(body.clone());
            self.attempt(self.request(&token)?, stream::iter([part]))
                .await
        };

        match attempt().await {
            Ok(uploaded) => return Ok(uploaded),
            Err(Failure::Other(err)) => return Err(err),
            Err(Failure::Broken(err)) => {
                let error = &err as &dyn std::error::Error;
                warn!(error, "the connection broke, sending the upload again");
            }
        }
        let mut attempts = 1;
        loop {
            match attempt().await {
                Ok(uploaded) => return Ok(uploaded),
                Err(Failure::Other(Error::Busy)) if attempts < BUSY_ATTEMPTS => {
                    attempts += 1;
                    debug!("moxyd is busy, maybe still with the first attempt");
                    sleep(BUSY_DELAY).await;
                }
                Err(Failure::Broken(err) | Failure::Other(err)) => return Err(err),
            }
        }
    }

    fn token(&self) -> Result<String> {
        let max = self.area.moxyd.config.max_lifetime.write;
        let lifetime = max.map_or(TOKEN_LIFETIME, |max| {
            TOKEN_LIFETIME.min(Duration::from_secs(max))
        });
        self.area
            .write_token(Op::Write, self.media, self.max_size, lifetime)
    }

    fn request(&self, token: &str) -> Result<RequestBuilder> {
        let path = self.area.upload_path(self.media);
        self.area.moxyd.client()?.upload(&path, token)
    }

    async fn attempt(
        &self,
        mut request: RequestBuilder,
        body: impl Stream<Item = Result<Bytes, BoxError>> + Send,
    ) -> Result<Uploaded, Failure> {
        // An empty body with a size would be complete before the stream ends.
        if let Some(size) = self.size.filter(|size| *size > 0) {
            request = request.header(CONTENT_LENGTH, size);
        }
        let progress = Progress::new();
        let (sender, receiver) = body::channel();
        let request = request.body(reqwest::Body::wrap_stream(receiver));

        let mut response = pin!(request.send());
        let mut pump = pin!(body::pump(body, self.size, sender, &progress));
        let mut is_sent = false;
        let response = loop {
            tokio::select! {
                // An error of the stream is also one of the request, but says
                // more.
                biased;
                sent = &mut pump, if !is_sent => {
                    sent.map_err(Failure::Other)?;
                    is_sent = true;
                }
                response = &mut response => {
                    break response.map_err(|err| Failure::Broken(failed(err)))?;
                }
                () = progress.stopped(IDLE_TIMEOUT) => return Err(no_progress()),
            }
        };
        trace::answered(response.status());
        // Everything that is still in the stream is not wanted. But it is dropped
        // only after the answer, because this closes the connection.
        let answer = answer::read(&self.area, self.media, response);
        match timeout_at(Instant::now() + IDLE_TIMEOUT, answer).await {
            Ok(answer) => answer,
            Err(_) => Err(no_progress()),
        }
    }
}

/// With a span and a line in the log.
async fn called(area: &Area, work: impl Future<Output = Result<Uploaded>>) -> Result<Uploaded> {
    let mut call = Call::start("upload", &Method::POST, Some(area));
    let result = work.instrument(call.span()).await;
    if let Ok(uploaded) = &result {
        call.set_object(&uploaded.object.object);
    }
    call.finish(result.as_ref().map(|_| "stored"));
    result
}

fn no_progress() -> Failure {
    Failure::Other(Error::Request("moxyd does not answer".into()))
}

impl From<Error> for Failure {
    fn from(err: Error) -> Self {
        Self::Other(err)
    }
}
