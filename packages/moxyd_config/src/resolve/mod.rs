//! Inheritance and defaults: from what the file says to what applies. Expects a
//! config that passed `check`.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

use moxyd_core::{CoreConfig, CoreLimits, Parameter};
use moxyd_image::{Output, OutputFormat, Quality, SourceFormat};
use moxyd_proxy::{BucketHttp, Caching, ProxyConfig};
use moxyd_storage::{BucketConfig, StorageConfig};

use crate::{
    Config,
    raw::{self, Source},
};

const LISTEN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8080);
const PREFIX: &str = "media";
const COOKIE: &str = "moxyd_token";
const RESPONSE_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

const SOURCE_MEMORY: u64 = 256 << 20;
const UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const IMAGE_UPLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const IMAGE_STORAGE_TIMEOUT: Duration = Duration::from_secs(60);

const MAX_FILE_SIZE: u64 = 100 << 20;
const MAX_IMAGE_SIZE: u64 = 20 << 20;
const MAX_PIXELS: u64 = 50_000_000;

const ACCESS: raw::Access = raw::Access::Private;
const CDN: raw::Cdn = raw::Cdn::None;
const MAX_AGE: Duration = Duration::from_secs(86_400);
const TTL: raw::Ttl = raw::Ttl::Never;
const UNKNOWN: raw::Unknown = raw::Unknown::Deny;
const SERVE_ORIG: bool = false;

pub fn resolve(raw: raw::Config) -> Config {
    let raw::Config {
        server,
        storages,
        encryption,
        issuers,
        image_processing,
        limits,
        buckets,
    } = raw;

    let mut storage_buckets = HashMap::new();
    let mut core_buckets = HashMap::new();
    let mut proxy_buckets = HashMap::new();
    for (name, bucket) in buckets {
        proxy_buckets.insert(name.clone(), http(&server, &name, &bucket));
        storage_buckets.insert(
            name.clone(),
            BucketConfig {
                storage: bucket.storage.clone(),
                encryption: bucket.encryption,
                allow_plaintext: bucket.allow_plaintext,
            },
        );
        core_buckets.insert(name, core(bucket));
    }

    Config {
        core: CoreConfig {
            storage: StorageConfig {
                storages,
                encryption,
                buckets: storage_buckets,
            },
            image_limits: image_processing,
            issuers: issuers.0,
            limits: CoreLimits {
                source_memory: limits.source_memory.unwrap_or(SOURCE_MEMORY),
                upload_idle_timeout: limits.upload_idle_timeout.unwrap_or(UPLOAD_IDLE_TIMEOUT),
                image_upload_timeout: limits.image_upload_timeout.unwrap_or(IMAGE_UPLOAD_TIMEOUT),
                image_storage_timeout: limits
                    .image_storage_timeout
                    .unwrap_or(IMAGE_STORAGE_TIMEOUT),
            },
            buckets: core_buckets,
        },
        proxy: ProxyConfig {
            listen: server.listen.unwrap_or(LISTEN),
            prefix: prefix(&server).into(),
            cors: cors([server.cors.as_ref()]),
            response_idle_timeout: server
                .response_idle_timeout
                .unwrap_or(RESPONSE_IDLE_TIMEOUT),
            shutdown_timeout: server.shutdown_timeout.unwrap_or(SHUTDOWN_TIMEOUT),
            cookie: server.cookie.unwrap_or_else(|| COOKIE.into()),
            buckets: proxy_buckets,
        },
    }
}

pub fn prefix(server: &raw::Server) -> &str {
    server.prefix.as_deref().unwrap_or(PREFIX)
}

pub fn public_url(server: &raw::Server, name: &str, bucket: &raw::Bucket) -> String {
    match (&bucket.public_url, &server.public_url) {
        (Some(url), _) => url.clone(),
        (None, Some(url)) => format!("{url}/{name}"),
        (None, None) => format!("/{}/{name}", prefix(server)),
    }
}

/// The first list that is set, also if it is empty.
pub fn cors<const N: usize>(levels: [Option<&raw::Cors>; N]) -> moxyd_proxy::Cors {
    let origins = levels.into_iter().flatten().next();
    match origins.map(|cors| cors.origins.as_slice()) {
        None | Some([]) => moxyd_proxy::Cors::None,
        Some([any]) if any == "*" => moxyd_proxy::Cors::Any,
        Some(origins) => moxyd_proxy::Cors::Origins(origins.to_vec()),
    }
}

fn http(server: &raw::Server, name: &str, bucket: &raw::Bucket) -> BucketHttp {
    let caching = |tenant: Option<&raw::Tenant>| {
        let cdn = tenant.and_then(|tenant| tenant.cdn).or(bucket.cdn);
        let max_age = tenant.and_then(|tenant| tenant.max_age).or(bucket.max_age);
        Caching {
            cdn: match cdn.unwrap_or(CDN) {
                raw::Cdn::None => moxyd_proxy::Cdn::None,
                raw::Cdn::Revalidate => moxyd_proxy::Cdn::Revalidate,
            },
            max_age: max_age.unwrap_or(MAX_AGE),
        }
    };

    BucketHttp {
        public_url: public_url(server, name, bucket),
        cors: cors([bucket.cors.as_ref(), server.cors.as_ref()]),
        session: bucket.session,
        no_tenant: caching(None),
        tenants: bucket
            .tenants
            .iter()
            .map(|(name, tenant)| (name.clone(), caching(Some(tenant))))
            .collect(),
    }
}

fn core(bucket: raw::Bucket) -> moxyd_core::Bucket {
    let no_tenant = access(None, &bucket);
    let tenants = bucket
        .tenants
        .iter()
        .map(|(name, tenant)| {
            let tenant = moxyd_core::Tenant {
                parameter: tenant.parameter.as_ref().map(parameter),
                access: access(Some(tenant), &bucket),
            };
            (name.clone(), tenant)
        })
        .collect();

    moxyd_core::Bucket {
        require_tenant: bucket.require_tenant,
        files: bucket.files.filter(|files| files.enabled).map(files),
        images: bucket.images.filter(|images| images.enabled).map(images),
        no_tenant,
        tenants,
    }
}

fn access(tenant: Option<&raw::Tenant>, bucket: &raw::Bucket) -> moxyd_core::Access {
    let visibility = tenant.and_then(|tenant| tenant.access).or(bucket.access);
    let ttl = tenant.and_then(|tenant| tenant.ttl).or(bucket.ttl);
    let serve_orig = tenant
        .and_then(|tenant| tenant.images.as_ref()?.serve_orig)
        .or_else(|| bucket.images.as_ref()?.serve_orig);

    moxyd_core::Access {
        visibility: match visibility.unwrap_or(ACCESS) {
            raw::Access::Private => moxyd_core::Visibility::Private,
            raw::Access::Public => moxyd_core::Visibility::Public,
        },
        ttl: match ttl.unwrap_or(TTL) {
            raw::Ttl::Never => None,
            raw::Ttl::After(ttl) => Some(ttl),
        },
        serve_orig: serve_orig.unwrap_or(SERVE_ORIG),
    }
}

fn parameter(parameter: &raw::Parameter) -> Parameter {
    Parameter::new(&parameter.name, &parameter.pattern).expect("`check` has tried every pattern")
}

fn files(files: raw::Files) -> moxyd_core::Files {
    moxyd_core::Files {
        max_size: files.max_size.unwrap_or(MAX_FILE_SIZE),
        allow: files.allow,
        unknown: match files.unknown.unwrap_or(UNKNOWN) {
            raw::Unknown::Deny => moxyd_core::Unknown::Deny,
            raw::Unknown::Allow => moxyd_core::Unknown::Allow,
        },
    }
}

fn images(images: raw::Images) -> moxyd_core::Images {
    let quality = images.quality;

    moxyd_core::Images {
        max_size: images.max_size.unwrap_or(MAX_IMAGE_SIZE),
        max_pixels: images.max_pixels.unwrap_or(MAX_PIXELS),
        variants: images
            .variants
            .into_iter()
            .map(|(name, raw)| (name, variant(raw, &quality)))
            .collect(),
    }
}

fn variant(mut raw: raw::Variant, bucket: &Quality) -> moxyd_core::Variant {
    // Goes into `Output::quality`, so that it is only in one place.
    let own = std::mem::take(&mut raw.transform.quality);
    let output = |format: OutputFormat| Output {
        transform: raw.transform.clone(),
        format,
        quality: own
            .get(format)
            .or(bucket.get(format))
            .or(format.default_quality()),
    };

    moxyd_core::Variant {
        mode: match raw.mode {
            raw::Mode::Sync => moxyd_core::Mode::Sync,
            raw::Mode::DefaultSync => moxyd_core::Mode::DefaultSync,
            raw::Mode::Lazy => moxyd_core::Mode::Lazy,
        },
        outputs: SourceFormat::ALL
            .into_iter()
            .map(|source| {
                let formats = formats(&raw, source).into_iter().flatten();
                (source, formats.copied().map(output).collect())
            })
            .collect(),
    }
}

/// `None` if the variant has neither this format nor `*`.
pub fn formats(variant: &raw::Variant, source: SourceFormat) -> Option<&Vec<OutputFormat>> {
    variant
        .formats
        .get(&Source::Format(source))
        .or_else(|| variant.formats.get(&Source::Others))
}
