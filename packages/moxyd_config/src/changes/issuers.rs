//! Changes of what backends may do. Their rights are compared, not their rules:
//! two rules can be written as one.

use std::{collections::BTreeSet, time::Duration};

use moxyd_auth::{Issuer, IssuerKey, MaxLifetime, Op, Rule};
use moxyd_core::CoreConfig;
use moxyd_types::units::format_duration;

use super::{Changes, Effect};
use crate::{Config, sdk::Rights};

pub fn issuers(old: &[Issuer], new: &CoreConfig, changes: &mut Changes) {
    for old in old {
        match find(&new.issuers, &old.name) {
            Some(new_issuer) => issuer(old, new_issuer, new, changes),
            None => changes.error(
                Effect::Links,
                format!("issuers.{}", old.name),
                "removed, its tokens and signed URLs are 401",
            ),
        }
    }
    for new in &new.issuers {
        if find(old, &new.name).is_none() {
            let path = format!("issuers.{}", new.name);
            changes.warn(Effect::Access, path, "new, it can issue tokens");
        }
    }
}

fn find<'a>(issuers: &'a [Issuer], name: &str) -> Option<&'a Issuer> {
    issuers.iter().find(|issuer| issuer.name == name)
}

fn issuer(old: &Issuer, new: &Issuer, config: &CoreConfig, changes: &mut Changes) {
    let Issuer {
        name,
        keys: old_keys,
        max_lifetime: old_lifetime,
        allow: _,
    } = old;
    let path = format!("issuers.{name}");
    keys(old_keys, &new.keys, &path, changes);
    max_lifetime(old_lifetime, &new.max_lifetime, &path, changes);

    for (bucket, tenant) in &(&places(old) | &places(new)) {
        // Reported there, with everything that was in it.
        let exists = config
            .buckets
            .get(*bucket)
            .is_some_and(|bucket| tenant.is_none_or(|tenant| bucket.tenants.contains_key(tenant)));
        if exists {
            let old = Rights::new(old, bucket, *tenant);
            let new = Rights::new(new, bucket, *tenant);
            let place = match tenant {
                Some(tenant) => format!("{bucket}/{tenant}"),
                None => (*bucket).into(),
            };
            rights(&old, &new, &place, &format!("{path}.allow"), changes);
        }
    }
}

/// Bucket and tenant of every rule.
fn places(issuer: &Issuer) -> BTreeSet<(&str, Option<&str>)> {
    let mut places = BTreeSet::new();
    for rule in &issuer.allow {
        let Rule {
            bucket,
            no_tenant,
            tenants,
            any_param: _,
            ops: _,
        } = rule;
        if *no_tenant {
            places.insert((bucket.as_str(), None));
        }
        places.extend(
            tenants
                .iter()
                .map(|name| (bucket.as_str(), Some(name.as_str()))),
        );
    }
    places
}

fn rights(old: &Rights, new: &Rights, place: &str, path: &str, changes: &mut Changes) {
    let missing = |from: &Rights, other: &Rights| {
        let ops = from.ops.iter().filter(|op| !other.ops.contains(op));
        let names: Vec<_> = ops.map(|op| format!("`{}`", op.name())).collect();
        names.join(", ")
    };
    let gone = missing(old, new);
    if !gone.is_empty() {
        let message = format!("no longer {gone} for `{place}`");
        changes.error(Effect::Links, path, message);
    }
    let added = missing(new, old);
    if !added.is_empty() {
        let message = format!("{added} for `{place}`");
        changes.warn(Effect::Access, path, message);
    }

    let can_read = new.ops.contains(&Op::Read);
    if old.read_any && !new.read_any && can_read {
        let message = format!("no longer all values of `{place}` at once");
        changes.error(Effect::Links, path, message);
    }
    if new.read_any && !old.read_any {
        let message = format!("all values of `{place}` at once");
        changes.warn(Effect::Access, path, message);
    }
}

fn keys(old: &[IssuerKey], new: &[IssuerKey], path: &str, changes: &mut Changes) {
    for IssuerKey { id, secret } in old {
        let path = format!("{path}.keys.{id}");
        match new.iter().find(|key| key.id == *id) {
            None => changes.error(
                Effect::Links,
                path,
                "removed, everything that it has signed is 401",
            ),
            Some(key) if !key.secret.is_same(secret) => changes.error(
                Effect::Links,
                path,
                "another secret under the same id, everything that was signed is 401",
            ),
            Some(_) => {}
        }
    }
    for new in new {
        if !old.iter().any(|key| key.id == new.id) {
            let path = format!("{path}.keys.{}", new.id);
            changes.warn(Effect::Access, path, "new, it can sign");
        }
    }
}

fn max_lifetime(old: &MaxLifetime, new: &MaxLifetime, path: &str, changes: &mut Changes) {
    let MaxLifetime {
        read,
        read_url,
        write,
        delete,
    } = old;
    for (name, old, new) in [
        ("read", *read, new.read),
        ("read_url", *read_url, new.read_url),
        ("write", *write, new.write),
        ("delete", *delete, new.delete),
    ] {
        lifetime(old, new, &format!("{path}.max_lifetime.{name}"), changes);
    }
}

fn lifetime(old: Duration, new: Duration, path: &str, changes: &mut Changes) {
    let change = format!("{} -> {}", format_duration(old), format_duration(new));
    if new < old {
        let message = format!("{change}, longer ones are 401, also those that are already out");
        changes.warn(Effect::Links, path, message);
    } else if new > old {
        let message = format!("{change}, access can be given for longer");
        changes.warn(Effect::Access, path, message);
    }
}

/// Backends have a copy of a part of the config.
pub fn sdk_configs(old: &Config, new: &Config, changes: &mut Changes) {
    for old_issuer in &old.core.issuers {
        let Some(new_issuer) = find(&new.core.issuers, &old_issuer.name) else {
            continue;
        };
        // Which key a backend uses is not known here.
        if old.sdk_config(old_issuer, "") != new.sdk_config(new_issuer, "") {
            changes.warn(
                Effect::Check,
                format!("issuers.{}", old_issuer.name),
                "the config for `moxyd_sdk` changes, make it again",
            );
        }
    }
}
