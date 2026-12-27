//! Everything that asks moxyd itself. See `SPEC.md`, section 7.

use std::time::{Duration, SystemTime};

use moxyd_auth::{Op, UploadPath};
use moxyd_types::{MediaType, ObjectId, Tenant, is_value};
use reqwest::{Method, RequestBuilder, StatusCode, redirect};
use uuid::Uuid;

use crate::{
    Endpoint, Inner,
    config::Place,
    error::{Error, Result},
    trace,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// For everything but uploads.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Longer than any request, so that small differences of the clocks do no harm.
const EXISTS_LIFETIME: Duration = Duration::from_secs(60);

pub struct Client {
    http: reqwest::Client,
    endpoint: Endpoint,
}

impl Client {
    pub fn new(endpoint: Endpoint) -> Result<Self> {
        // Requests go only to the endpoint. Following a redirect or a proxy from
        // the environment, they would take the token somewhere else.
        let http = reqwest::Client::builder()
            .redirect(redirect::Policy::none())
            .no_proxy()
            .retry(reqwest::retry::never())
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(failed)?;
        Ok(Self { http, endpoint })
    }

    pub fn upload(&self, path: &UploadPath, token: &str) -> Result<RequestBuilder> {
        let url = self.endpoint.urls.build_upload(path)?;
        let request = self.http.post(format!("{url}?token={token}"));
        Ok(trace::continued(request))
    }

    async fn status(&self, method: Method, url: String) -> Result<StatusCode> {
        let request = self.http.request(method, url).timeout(TIMEOUT);
        let response = trace::continued(request).send().await.map_err(failed)?;
        trace::answered(response.status());
        Ok(response.status())
    }
}

impl Inner {
    pub fn client(&self) -> Result<&Client> {
        self.client.as_ref().ok_or_else(|| {
            Error::InvalidConfig("requests to moxyd need an `endpoint` in the settings".into())
        })
    }

    /// The caller has checked that the backend may ask.
    pub async fn exists(&self, object: &ObjectId, place: &Place) -> Result<bool> {
        let client = self.client()?;
        let mut url = client.endpoint.urls.build_unnamed(object)?;
        if !place.public {
            // The verifier limits it like that of a signed URL.
            let max = self.config.max_lifetime.read_url.map(Duration::from_secs);
            let lifetime = max.map_or(EXISTS_LIFETIME, |max| max.min(EXISTS_LIFETIME));
            let query = self
                .signer
                .sign_exists(object, lifetime, SystemTime::now())?;
            url = format!("{url}?{query}");
        }
        match client.status(Method::HEAD, url).await? {
            StatusCode::OK => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            status => Err(self.unexpected(status)),
        }
    }

    pub async fn check_connection(&self) -> Result<()> {
        if let Some((object, place)) = self.any_private_object() {
            self.exists(&object, place).await?;
            return Ok(());
        }
        let client = self.client()?;
        let url = format!("{}/ping", client.endpoint.base);
        match client.status(Method::GET, url).await? {
            StatusCode::OK => Ok(()),
            status => Err(self.unexpected(status)),
        }
    }

    /// Of a random id, in the first private place for which a value is known.
    fn any_private_object(&self) -> Option<(ObjectId, &Place)> {
        self.config.buckets.iter().find_map(|(name, bucket)| {
            let media = match (&bucket.files, &bucket.images) {
                (Some(_), _) => MediaType::Files,
                (None, Some(_)) => MediaType::Images,
                (None, None) => return None,
            };
            let object = |tenant| ObjectId {
                bucket: name.clone(),
                tenant,
                media,
                id: Uuid::now_v7(),
            };
            let is_usable = |place: &Place| !place.public && may_ask(place);

            if let Some(place) = bucket.no_tenant.as_ref().filter(|place| is_usable(place)) {
                return Some((object(None), place));
            }
            bucket.tenants.iter().find_map(|(tenant, settings)| {
                if !is_usable(&settings.place) {
                    return None;
                }
                let key = (name.clone(), tenant.clone());
                let value = match self.parameters.get(&key) {
                    Some(parameter) => Some(example(|value| parameter.matches(value))?),
                    None => None,
                };
                let tenant = Tenant {
                    name: tenant.clone(),
                    value,
                };
                Some((object(Some(tenant)), &settings.place))
            })
        })
    }

    /// For a status that is no answer to the question.
    pub fn unexpected(&self, status: StatusCode) -> Error {
        let key = &self.config.key_id;
        match status {
            StatusCode::UNAUTHORIZED => Error::InvalidConfig(format!(
                "moxyd does not accept the signature: wrong secret for key `{key}`, \
                 or the clocks differ"
            )),
            StatusCode::FORBIDDEN => Error::InvalidConfig(format!(
                "moxyd does not allow this to key `{key}`, \
                 make the config again with `moxyd config sdk`"
            )),
            StatusCode::SERVICE_UNAVAILABLE => Error::Busy,
            status => Error::Request(format!("unexpected status {status}").into()),
        }
    }
}

/// One of these is enough for a signature with `for=exists`.
pub fn may_ask(place: &Place) -> bool {
    let is_enough = |op: &Op| match op {
        Op::Read | Op::ReadUrl | Op::Write | Op::WriteMany => true,
        Op::Delete => false,
    };
    place.public || place.ops.iter().any(is_enough)
}

/// A value for common patterns: numbers, words and UUIDs.
fn example(matches: impl Fn(&str) -> bool) -> Option<String> {
    let id = Uuid::nil();
    let mut values = vec![
        id.hyphenated().to_string(),
        id.simple().to_string(),
        id.simple().to_string().to_uppercase(),
    ];
    // Of every length, because a pattern can ask for one.
    for length in 1..=64 {
        values.extend(["1", "a", "A"].map(|text| text.repeat(length)));
    }
    values
        .into_iter()
        .find(|value| is_value(value) && matches(value))
}

/// **Without the URL,** which has a token or a signature.
pub fn failed(err: reqwest::Error) -> Error {
    Error::Request(err.without_url().into())
}
