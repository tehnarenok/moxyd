//! Checks that need the path of a setting, or several sections. Everything is
//! reported at once. What a constructor of another crate checks is not repeated.

mod syntax;

use std::collections::HashSet;

use moxyd_auth::{Op, Urls};
use moxyd_core::Parameter;
use moxyd_image::SourceFormat;
use moxyd_proxy::Cors;
use moxyd_types::is_name;

use self::syntax::{check_origin, is_cookie_name};
use crate::{
    error::{Error, Problems, join},
    raw, resolve,
    text::Expanded,
};

const INVALID_NAME: &str =
    "invalid name, it must match `[a-z][a-z0-9_-]*` and have at most 64 characters";
const NOT_IMPLEMENTED: &str = "not implemented yet";
const ZERO: &str = "must be above 0";

pub fn check(config: &raw::Config, expanded: &Expanded) -> Result<(), Error> {
    let mut problems = Problems::default();

    server(&config.server, &mut problems);
    timeouts(config, &mut problems);
    if config.buckets.is_empty() {
        problems.add("buckets", "there must be at least one bucket");
    }
    for (name, settings) in &config.buckets {
        bucket(name, settings, &config.server, &mut problems);
    }
    storages(config, expanded, &mut problems);
    public_urls(config, &mut problems);
    issuers(config, expanded, &mut problems);

    problems.finish()
}

fn server(server: &raw::Server, problems: &mut Problems) {
    if let Some(cookie) = &server.cookie
        && !is_cookie_name(cookie)
    {
        problems.add("server.cookie", "not a valid name of a cookie");
    }
    if let Some(cors) = &server.cors {
        origins(cors, "server.cors.origins", false, problems);
    }
}

fn timeouts(config: &raw::Config, problems: &mut Problems) {
    let (server, limits) = (&config.server, &config.limits);

    for (path, timeout) in [
        ("server.response_idle_timeout", server.response_idle_timeout),
        ("server.shutdown_timeout", server.shutdown_timeout),
        ("limits.upload_idle_timeout", limits.upload_idle_timeout),
        ("limits.image_upload_timeout", limits.image_upload_timeout),
        ("limits.image_storage_timeout", limits.image_storage_timeout),
        ("limits.variant_wait", limits.variant_wait),
        (
            "image_processing.queue_timeout",
            Some(config.image_processing.queue_timeout),
        ),
    ] {
        if timeout.is_some_and(|timeout| timeout.is_zero()) {
            problems.add(path, ZERO);
        }
    }
    for (path, count) in [
        ("limits.file_uploads", limits.file_uploads),
        ("limits.max_waiting_variants", limits.max_waiting_variants),
    ] {
        if count == Some(0) {
            problems.add(path, ZERO);
        }
    }
}

fn bucket(name: &str, bucket: &raw::Bucket, server: &raw::Server, problems: &mut Problems) {
    let path = join("buckets", name);
    let at = |setting: &str| join(&path, setting);

    if !is_name(name) {
        problems.add(&path, INVALID_NAME);
    }
    if let Some(cors) = &bucket.cors {
        origins(cors, &at("cors.origins"), true, problems);
    }
    if bucket.session {
        problems.add(at("session"), NOT_IMPLEMENTED);
        let cors = resolve::cors([bucket.cors.as_ref(), server.cors.as_ref()]);
        if !matches!(cors, Cors::Origins(_)) {
            problems.add(at("session"), "needs at least one exact origin in `cors`");
        }
    }
    if bucket.allow_plaintext && !bucket.encryption {
        problems.add(at("allow_plaintext"), "needs `encryption: true`");
    }
    if bucket.require_tenant && bucket.tenants.is_empty() {
        problems.add(at("require_tenant"), "needs at least one tenant");
    }
    ttl(bucket.ttl, &at("ttl"), problems);

    let images_enabled = bucket.images.as_ref().is_some_and(|images| images.enabled);
    if !images_enabled && !bucket.files.as_ref().is_some_and(|files| files.enabled) {
        problems.add(&path, "`files` or `images` must be enabled");
    }
    if let Some(files) = &bucket.files {
        if files.max_size == Some(0) {
            problems.add(at("files.max_size"), ZERO);
        }
        if files.allow.as_ref().is_some_and(Vec::is_empty) {
            problems.add(
                at("files.allow"),
                "must have at least one type, remove it to allow all",
            );
        }
    }
    if let Some(settings) = &bucket.images {
        images(settings, &at("images"), problems);
        if settings.enabled && settings.variants.is_empty() && !serves_any_orig(bucket) {
            problems.add(
                at("images"),
                "images could never be read, add a variant or `serve_orig: true`",
            );
        }
    }

    for (name, settings) in &bucket.tenants {
        let path = at(&join("tenants", name));
        tenant(name, settings, images_enabled, &path, problems);
    }
}

/// Whether the bucket or one of its tenants turns `serve_orig` on.
fn serves_any_orig(bucket: &raw::Bucket) -> bool {
    let tenants = bucket.tenants.values();
    tenants
        .filter_map(|tenant| tenant.images.as_ref()?.serve_orig)
        .chain(bucket.images.as_ref().and_then(|images| images.serve_orig))
        .any(|serve_orig| serve_orig)
}

fn tenant(
    name: &str,
    tenant: &raw::Tenant,
    images_enabled: bool,
    path: &str,
    problems: &mut Problems,
) {
    if !is_name(name) {
        problems.add(path, INVALID_NAME);
    }
    ttl(tenant.ttl, &join(path, "ttl"), problems);
    if let Some(parameter) = &tenant.parameter
        && let Err(err) = Parameter::new(&parameter.name, &parameter.pattern)
    {
        problems.add(join(path, "parameter.pattern"), err.to_string());
    }
    if let Some(images) = &tenant.images
        && images.serve_orig.is_some()
        && !images_enabled
    {
        problems.add(
            join(path, "images.serve_orig"),
            "`images` are not enabled in this bucket",
        );
    }
}

fn images(images: &raw::Images, path: &str, problems: &mut Problems) {
    limit(images.max_size.as_ref(), &join(path, "max_size"), problems);
    limit(
        images.max_pixels.as_ref(),
        &join(path, "max_pixels"),
        problems,
    );
    if let Err(err) = images.quality.validate() {
        problems.add(join(path, "quality"), err.to_string());
    }
    for (name, settings) in &images.variants {
        variant(
            name,
            settings,
            &join(path, &join("variants", name)),
            problems,
        );
    }
}

fn limit(limit: Option<&raw::Limit>, path: &str, problems: &mut Problems) {
    match limit {
        Some(raw::Limit::All(0)) => problems.add(path, ZERO),
        Some(raw::Limit::Formats(limits)) => {
            for (source, limit) in limits {
                if *limit == 0 {
                    problems.add(join(path, source.name()), ZERO);
                }
            }
        }
        Some(raw::Limit::All(_)) | None => {}
    }
}

fn variant(name: &str, variant: &raw::Variant, path: &str, problems: &mut Problems) {
    if !is_name(name) {
        problems.add(path, INVALID_NAME);
    }

    for (source, formats) in &variant.formats {
        let path = join(path, &join("formats", source.name()));
        if formats.is_empty() {
            problems.add(path, "must have at least one format");
        } else if has_repeated(formats) {
            problems.add(path, "a format is repeated");
        }
    }

    let missing: Vec<_> = SourceFormat::ALL
        .into_iter()
        .filter(|source| resolve::formats(variant, *source).is_none())
        .map(|source| format!("`{}`", source.name()))
        .collect();
    if !missing.is_empty() {
        problems.add(
            join(path, "formats"),
            format!("nothing for {}, add them or `\"*\"`", missing.join(", ")),
        );
    }
}

fn ttl(ttl: Option<raw::Ttl>, path: &str, problems: &mut Problems) {
    if let Some(raw::Ttl::After(ttl)) = ttl
        && ttl.is_zero()
    {
        problems.add(path, ZERO);
    }
}

fn origins(cors: &raw::Cors, path: &str, any_allowed: bool, problems: &mut Problems) {
    let mut seen = HashSet::new();

    for (i, origin) in cors.origins.iter().enumerate() {
        let path = join(path, &format!("[{i}]"));
        if !seen.insert(origin) {
            problems.add(path, "the origin is repeated");
        } else if origin == "*" {
            if !any_allowed {
                problems.add(path, "`*` is allowed only in a bucket");
            } else if cors.origins.len() > 1 {
                problems.add(path, "`*` is allowed only alone");
            }
        } else if let Err(reason) = check_origin(origin) {
            problems.add(path, reason);
        }
    }
}

/// `Urls::new` stops at the first problem, so buckets are added one by one.
fn public_urls(config: &raw::Config, problems: &mut Problems) {
    let reason = |err: moxyd_auth::Error| {
        // The path already names the setting and the bucket.
        let text = err.to_string();
        text.rsplit(": ").next().unwrap_or_default().to_owned()
    };

    // Reported here, otherwise every bucket would do it.
    let inherited = resolve::public_url([config.server.public_url.as_ref()]);
    let inherited_is_valid = match &inherited {
        None => true,
        Some(url) => match Urls::new(&[("server", url)]) {
            Ok(_) => true,
            Err(err) => {
                problems.add("server.public_url", reason(err));
                false
            }
        },
    };

    let mut urls = Vec::with_capacity(config.buckets.len());
    for (name, bucket) in &config.buckets {
        let own = resolve::public_url([bucket.public_url.as_ref()]);
        let is_valid = own.is_some() || inherited_is_valid;
        match own.or_else(|| inherited.clone()) {
            None => problems.add(
                format!("buckets.{name}.public_url"),
                "must be set here or in `server`",
            ),
            Some(url) if is_valid && is_name(name) => urls.push((name.as_str(), url)),
            Some(_) => {}
        }
    }
    let mut accepted = Vec::with_capacity(urls.len());
    for (name, url) in &urls {
        accepted.push((*name, url));
        if let Err(err) = Urls::new(&accepted) {
            accepted.pop();
            problems.add(format!("buckets.{name}.public_url"), reason(err));
        }
    }
}

/// `Storage::new` checks this too, but it quotes the name, which can be the
/// variable of a secret.
fn storages(config: &raw::Config, expanded: &Expanded, problems: &mut Problems) {
    for (name, bucket) in &config.buckets {
        if !config.storages.contains_key(&bucket.storage) {
            let path = format!("buckets.{name}.storage");
            let storage = quoted(&path, &bucket.storage, expanded);
            problems.add(path, format!("there is no storage {storage}"));
        }
    }
}

/// Without this, a typo in a rule would only show as a 403, and deletion would
/// seem to be allowed.
fn issuers(config: &raw::Config, expanded: &Expanded, problems: &mut Problems) {
    for name in &config.delete_lifetimes {
        let path = format!("issuers.{name}.max_lifetime.delete");
        problems.add(path, NOT_IMPLEMENTED);
    }
    for issuer in &config.issuers.0 {
        for (i, rule) in issuer.allow.iter().enumerate() {
            let path = format!("issuers.{}.allow[{i}]", issuer.name);
            for (i, op) in rule.ops.iter().enumerate() {
                if *op == Op::Delete {
                    problems.add(format!("{path}.ops[{i}]"), NOT_IMPLEMENTED);
                }
            }
            let Some(bucket) = config.buckets.get(&rule.bucket) else {
                let path = join(&path, "bucket");
                let message = format!(
                    "there is no bucket {}",
                    quoted(&path, &rule.bucket, expanded)
                );
                problems.add(path, message);
                continue;
            };
            for (i, name) in rule.tenants.iter().enumerate() {
                if !bucket.tenants.contains_key(name) {
                    let path = format!("{path}.tenants[{i}]");
                    let name = quoted(&path, name, expanded);
                    let message = format!("there is no tenant {name} in bucket `{}`", rule.bucket);
                    problems.add(path, message);
                }
            }
        }
    }
}

/// The name in a message, unless it comes from a variable.
fn quoted(path: &str, name: &str, expanded: &Expanded) -> String {
    match expanded.contains(path) {
        true => "with this name".into(),
        false => format!("`{name}`"),
    }
}

fn has_repeated<T: PartialEq>(items: &[T]) -> bool {
    items
        .iter()
        .enumerate()
        .any(|(i, item)| items[..i].contains(item))
}
