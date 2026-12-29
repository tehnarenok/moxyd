//! Changes of one bucket. `path` is that of the bucket.

use std::{collections::BTreeSet, time::Duration};

use moxyd_auth::PublicUrl;
use moxyd_core::{
    Access, Bucket, Files, Images, SourceLimit, Tenant, Unknown, Variant, Visibility,
};
use moxyd_image::SourceFormat;
use moxyd_proxy::{BucketHttp, Caching, Cdn, Cors};
use moxyd_storage::BucketConfig;
use moxyd_types::units::{format_duration, format_size};

use super::{Changes, Effect};

pub fn core(old: &Bucket, new: &Bucket, path: &str, changes: &mut Changes) {
    let Bucket {
        require_tenant,
        files: old_files,
        images: old_images,
        no_tenant,
        tenants,
    } = old;

    if !require_tenant && new.require_tenant {
        changes.error(
            Effect::Links,
            format!("{path}.require_tenant"),
            "uploads without a tenant are refused",
        );
    }
    match (old_files, &new.files) {
        (Some(old), Some(new)) => files(old, new, &format!("{path}.files"), changes),
        (Some(_), None) => turned_off(&format!("{path}.files"), changes),
        (None, _) => {}
    }
    match (old_images, &new.images) {
        (Some(old), Some(new)) => images(old, new, &format!("{path}.images"), changes),
        (Some(_), None) => turned_off(&format!("{path}.images"), changes),
        (None, _) => {}
    }

    let has_images = old_images.is_some() && new.images.is_some();
    access(no_tenant, &new.no_tenant, has_images, path, changes);
    for (name, old) in tenants {
        let path = format!("{path}.tenants.{name}");
        let Some(new) = new.tenants.get(name) else {
            changes.error(Effect::Data, path, "removed, its objects cannot be read");
            continue;
        };
        let Tenant {
            parameter: old_parameter,
            access: old_access,
        } = old;
        match (old_parameter, &new.parameter) {
            (Some(old), Some(new)) => {
                if old.pattern() != new.pattern() {
                    changes.warn(
                        Effect::Check,
                        format!("{path}.parameter.pattern"),
                        "another pattern, some values may no longer match",
                    );
                }
            }
            (None, None) => {}
            (old, _) => changes.error(
                Effect::Data,
                format!("{path}.parameter"),
                format!(
                    "{}, the paths of all objects are different",
                    if old.is_some() { "removed" } else { "added" }
                ),
            ),
        }
        access(old_access, &new.access, has_images, &path, changes);
    }
}

fn turned_off(path: &str, changes: &mut Changes) {
    changes.error(Effect::Data, path, "turned off, they cannot be read");
}

fn files(old: &Files, new: &Files, path: &str, changes: &mut Changes) {
    let Files {
        max_size: old_size,
        allow: old_allow,
        unknown,
    } = old;
    lower_limit(
        *old_size,
        new.max_size,
        format_size,
        format!("{path}.max_size"),
        changes,
    );

    let gone = match (old_allow, &new.allow) {
        (_, None) => String::new(),
        (None, Some(_)) => "only some types are allowed".into(),
        (Some(old), Some(new)) => {
            let gone: BTreeSet<_> = old.iter().filter(|name| !new.contains(name)).collect();
            match gone.is_empty() {
                true => String::new(),
                false => format!("no longer {}", list(gone)),
            }
        }
    };
    if !gone.is_empty() {
        let message = format!("{gone}, some uploads may be refused");
        changes.warn(Effect::Links, format!("{path}.allow"), message);
    }
    if (*unknown, new.unknown) == (Unknown::Allow, Unknown::Deny) {
        changes.warn(
            Effect::Links,
            format!("{path}.unknown"),
            "allow -> deny, some uploads may be refused",
        );
    }
}

fn lower_limit(old: u64, new: u64, show: fn(u64) -> String, path: String, changes: &mut Changes) {
    if new < old {
        let (old, new) = (show(old), show(new));
        let message = format!("{old} -> {new}, some uploads may be refused");
        changes.warn(Effect::Links, path, message);
    }
}

/// One change if it is the same for all formats, otherwise one for each.
fn source_limit(
    old: &SourceLimit,
    new: &SourceLimit,
    show: fn(u64) -> String,
    path: String,
    changes: &mut Changes,
) {
    let all: BTreeSet<_> = old
        .iter()
        .map(|(format, old)| (old, new.get(format)))
        .collect();
    if let (1, Some((old, new))) = (all.len(), all.first()) {
        return lower_limit(*old, *new, show, path, changes);
    }
    for (format, old) in old.iter() {
        let path = format!("{path}.{}", format.name());
        lower_limit(old, new.get(format), show, path, changes);
    }
}

fn images(old: &Images, new: &Images, path: &str, changes: &mut Changes) {
    let Images {
        max_size: old_size,
        max_pixels,
        variants,
    } = old;
    let size = format!("{path}.max_size");
    source_limit(old_size, &new.max_size, format_size, size, changes);
    let pixels = format!("{path}.max_pixels");
    let show = |pixels: u64| pixels.to_string();
    source_limit(max_pixels, &new.max_pixels, show, pixels, changes);
    for (name, old) in variants {
        let path = format!("{path}.variants.{name}");
        match new.variants.get(name) {
            Some(new) => variant(old, new, &path, changes),
            None => changes.error(Effect::Links, path, "removed, its URLs are 404"),
        }
    }
}

fn variant(old: &Variant, new: &Variant, path: &str, changes: &mut Changes) {
    let Variant {
        // Only when the work is done.
        mode: _,
        outputs,
    } = old;

    let mut is_made_again = false;
    // By format, because one can be gone for every source.
    let mut gone = Vec::new();
    for source in SourceFormat::ALL {
        let new_outputs = new.outputs.get(&source).map_or(&[][..], Vec::as_slice);
        for old in outputs.get(&source).into_iter().flatten() {
            match new_outputs.iter().find(|new| new.format == old.format) {
                Some(new) => is_made_again |= new != old,
                None => gone.push((old.format.name(), source)),
            }
        }
    }
    let formats: BTreeSet<_> = gone.iter().map(|(format, _)| *format).collect();
    for format in formats {
        let is_left = new
            .outputs
            .values()
            .flatten()
            .any(|output| output.format.name() == format);
        let of = match is_left {
            true => {
                let sources = gone.iter().filter(|(name, _)| *name == format);
                let names = sources.map(|(_, source)| source.name());
                format!(" of {} images", names.collect::<Vec<_>>().join(", "))
            }
            false => String::new(),
        };
        changes.error(
            Effect::Links,
            format!("{path}.formats"),
            format!("no longer `{format}`{of}, URLs with this format are 404"),
        );
    }
    tiles(old, new, path, changes);
    if is_made_again {
        changes.warn(Effect::Cost, path, "all its images are made again");
    }
}

/// The URL of a tile has no size in it, and browsers and CDNs keep old tiles.
fn tiles(old: &Variant, new: &Variant, path: &str, changes: &mut Changes) {
    // All outputs of a variant have the same settings.
    let output = |variant: &Variant| variant.outputs.values().flatten().next().cloned();
    let (Some(old), Some(new)) = (output(old), output(new)) else {
        return;
    };
    let message = match (old.tiles, new.tiles) {
        (None, None) => return,
        (Some(size), Some(new_size)) if size == new_size => {
            let (old, new) = (&old.transform, &new.transform);
            for (side, old, new) in [
                ("width", old.width, new.width),
                ("height", old.height, new.height),
            ] {
                if old != new {
                    changes.warn(
                        Effect::Links,
                        format!("{path}.{side}"),
                        "larger images get other levels, the same URL can be another part of \
                         them or 404. Use a new name for the variant",
                    );
                }
            }
            return;
        }
        (None, Some(_)) => "added, URLs without a tile are 404".into(),
        (Some(_), None) => "removed, URLs of tiles and of their `.json` are 404".into(),
        (Some(old), Some(new)) => format!(
            "{old} -> {new}, the same URL is another part of the image or 404. Use a new name \
             for the variant"
        ),
    };
    changes.error(Effect::Links, format!("{path}.tiles"), message);
}

/// `path` is that of a tenant, or of the bucket for objects without one.
fn access(old: &Access, new: &Access, has_images: bool, path: &str, changes: &mut Changes) {
    let Access {
        visibility,
        ttl: old_ttl,
        serve_orig,
    } = old;

    match (visibility, new.visibility) {
        (Visibility::Public, Visibility::Private) => changes.error(
            Effect::Links,
            format!("{path}.access"),
            "public -> private, URLs without a signature or a cookie are 401",
        ),
        (Visibility::Private, Visibility::Public) => changes.error(
            Effect::Access,
            format!("{path}.access"),
            "private -> public, everybody can read all objects",
        ),
        (Visibility::Public, Visibility::Public) | (Visibility::Private, Visibility::Private) => {}
    }
    ttl(*old_ttl, new.ttl, path, changes);

    // Files can always be downloaded.
    if !has_images {
        return;
    }
    let path = format!("{path}.images.serve_orig");
    match (serve_orig, new.serve_orig, new.visibility) {
        (true, false, _) => changes.error(
            Effect::Links,
            path,
            "turned off, URLs of original images are 404",
        ),
        (false, true, Visibility::Public) => changes.error(
            Effect::Access,
            path,
            "turned on in a public place, originals can contain GPS data",
        ),
        (false, true, Visibility::Private) => changes.warn(
            Effect::Access,
            path,
            "turned on, originals can contain GPS data",
        ),
        (true, true, _) | (false, false, _) => {}
    }
}

fn ttl(old: Option<Duration>, new: Option<Duration>, path: &str, changes: &mut Changes) {
    let text = |ttl: Option<Duration>| ttl.map_or_else(|| "never".into(), format_duration);
    let change = format!("{} -> {}", text(old), text(new));
    let path = format!("{path}.ttl");
    // `never` is the longest one.
    let is_shorter = new.is_some_and(|new| old.is_none_or(|old| new < old));
    if is_shorter {
        let message = format!("{change}, older objects expire at once");
        changes.error(Effect::Data, path, message);
    } else if old != new {
        let message = format!("{change}, expired objects can be read again");
        changes.warn(Effect::Access, path, message);
    }
}

pub fn storage(old: &BucketConfig, new: &BucketConfig, path: &str, changes: &mut Changes) {
    let BucketConfig {
        // Compared by its place.
        storage: _,
        encryption,
        allow_plaintext,
    } = old;
    match (encryption, new.encryption) {
        (false, true) if !new.allow_plaintext => changes.error(
            Effect::Data,
            format!("{path}.encryption"),
            "turned on without `allow_plaintext`, files that are not encrypted cannot be read",
        ),
        (true, false) => changes.warn(
            Effect::Access,
            format!("{path}.encryption"),
            "turned off, new files are not encrypted",
        ),
        (true, true) if *allow_plaintext && !new.allow_plaintext => changes.warn(
            Effect::Data,
            format!("{path}.allow_plaintext"),
            "turned off, files that are not encrypted cannot be read",
        ),
        _ => {}
    }
}

pub fn http(old: &BucketHttp, new: &BucketHttp, path: &str, changes: &mut Changes) {
    let BucketHttp {
        public_url,
        cors: old_cors,
        session,
        no_tenant,
        tenants,
    } = old;
    let PublicUrl {
        base: _,
        with_moxyd: _,
    } = public_url;

    if *public_url != new.public_url {
        changes.error(
            Effect::Links,
            format!("{path}.public_url"),
            "another address, URLs that clients have must still reach moxyd",
        );
    }
    if *session && !new.session {
        let message = "turned off, pages can no longer start a session";
        changes.error(Effect::Links, format!("{path}.session"), message);
    }
    cors(old_cors, &new.cors, &format!("{path}.cors"), changes);
    caching(*no_tenant, new.no_tenant, path, changes);
    for (name, old) in tenants {
        if let Some(new) = new.tenants.get(name) {
            caching(*old, *new, &format!("{path}.tenants.{name}"), changes);
        }
    }
}

fn cors(old: &Cors, new: &Cors, path: &str, changes: &mut Changes) {
    let missing = |from: &[String], other: &Cors| -> BTreeSet<String> {
        let other = match other {
            Cors::Origins(origins) => origins.as_slice(),
            Cors::None | Cors::Any => &[],
        };
        let missing = from.iter().filter(|origin| !other.contains(origin));
        missing.cloned().collect()
    };
    match (old, new) {
        (Cors::Any, Cors::None | Cors::Origins(_)) => changes.error(
            Effect::Links,
            path,
            "no longer `*`, scripts of other sites are refused",
        ),
        (Cors::Origins(_), Cors::Any) => changes.warn(
            Effect::Links,
            path,
            "`*` is without credentials, scripts can no longer send the cookie",
        ),
        (Cors::Origins(origins), Cors::None | Cors::Origins(_)) => {
            let gone = missing(origins, new);
            if !gone.is_empty() {
                let message = format!("no longer {}, its scripts are refused", list(&gone));
                changes.error(Effect::Links, path, message);
            }
        }
        (Cors::None, _) | (Cors::Any, Cors::Any) => {}
    }
    match new {
        Cors::Any if *old != Cors::Any => {
            changes.warn(Effect::Access, path, "scripts of every site are allowed");
        }
        Cors::Origins(origins) if *old != Cors::Any => {
            let added = missing(origins, old);
            if !added.is_empty() {
                let message = format!("scripts of {} are allowed", list(&added));
                changes.warn(Effect::Access, path, message);
            }
        }
        Cors::Any | Cors::Origins(_) | Cors::None => {}
    }
}

fn caching(old: Caching, new: Caching, path: &str, changes: &mut Changes) {
    let Caching {
        cdn,
        // How long a copy lives. It is always one of an object that could be read.
        max_age: _,
    } = old;
    if (cdn, new.cdn) == (Cdn::None, Cdn::Revalidate) {
        changes.warn(
            Effect::Access,
            format!("{path}.cdn"),
            "none -> revalidate, a CDN stores private objects",
        );
    }
}

fn list(names: impl IntoIterator<Item = impl std::fmt::Display>) -> String {
    let names = names.into_iter().map(|name| format!("`{name}`"));
    names.collect::<Vec<_>>().join(", ")
}
