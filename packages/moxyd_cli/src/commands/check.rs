use std::{collections::HashMap, time::Duration};

use moxyd_auth::{MediaType, Tenant, UploadPath, Urls};
use moxyd_config::Config;
use moxyd_core::{Access, Core, Visibility};
use moxyd_proxy::{Caching, Cdn, Proxy, ProxyConfig};

use super::print;
use crate::{args::ConfigArgs, config, error::Result};

const HEADER: [&str; 8] = [
    "BUCKET",
    "TENANT",
    "ACCESS",
    "TTL",
    "SERVE_ORIG",
    "CDN",
    "MAX_AGE",
    "URL",
];

/// In the place of a tenant, for objects without one.
const NO_TENANT: &str = "-";

type Row = [String; HEADER.len()];

pub async fn check(args: &ConfigArgs, connect: bool) -> Result<()> {
    let config = config::read(args)?;
    // The constructors check what `Config` does not.
    let core = Core::new(config.core.clone())?;
    Proxy::new(core.clone(), config.proxy.clone())?;
    if connect {
        core.check().await?;
    }
    print(&table(rows(&config)?))
}

/// What applies after inheritance, sorted by bucket and tenant.
fn rows(config: &Config) -> Result<Vec<Row>> {
    let urls = urls(&config.proxy)?;
    let mut rows = Vec::new();
    for (name, bucket) in sorted(&config.core.buckets) {
        let http = &config.proxy.buckets[name];
        let url = area_url(&urls, name, None)?;
        rows.push(row(name, NO_TENANT, &bucket.no_tenant, http.no_tenant, url));

        for (tenant, settings) in sorted(&bucket.tenants) {
            let mut url = area_url(&urls, name, Some(tenant))?;
            if let Some(parameter) = &settings.parameter {
                url = format!("{url}/{{{}}}", parameter.name());
            }
            rows.push(row(
                name,
                tenant,
                &settings.access,
                http.tenants[tenant],
                url,
            ));
        }
    }
    Ok(rows)
}

fn row(bucket: &str, tenant: &str, access: &Access, caching: Caching, url: String) -> Row {
    let visibility = match access.visibility {
        Visibility::Private => "private",
        Visibility::Public => "public",
    };
    let cdn = match caching.cdn {
        Cdn::None => "none",
        Cdn::Revalidate => "revalidate",
    };
    [
        bucket.into(),
        tenant.into(),
        visibility.into(),
        access.ttl.map_or_else(|| "never".into(), duration),
        if access.serve_orig { "yes" } else { "no" }.into(),
        cdn.into(),
        duration(caching.max_age),
        url,
    ]
}

pub fn urls(config: &ProxyConfig) -> Result<Urls> {
    let public_urls: Vec<_> = config
        .buckets
        .iter()
        .map(|(name, bucket)| (name.as_str(), &bucket.public_url))
        .collect();
    Ok(Urls::new(&public_urls)?)
}

/// Where the objects of a tenant begin, without its value.
fn area_url(urls: &Urls, bucket: &str, tenant: Option<&str>) -> Result<String> {
    let upload = urls.build_upload(&UploadPath {
        bucket: bucket.into(),
        tenant: tenant.map(|name| Tenant {
            name: name.into(),
            value: None,
        }),
        media: MediaType::Files,
    })?;
    // Without `/files`.
    let area = upload.rsplit_once('/').map_or(&*upload, |(area, _)| area);
    Ok(area.into())
}

fn sorted<T>(map: &HashMap<String, T>) -> Vec<(&String, &T)> {
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_by_key(|(name, _)| *name);
    entries
}

/// In the largest unit without a rest, as one would write it in the config.
fn duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    let units = [
        ("d", 86_400_000),
        ("h", 3_600_000),
        ("m", 60_000),
        ("s", 1000),
    ];
    match units.iter().find(|(_, unit)| millis.is_multiple_of(*unit)) {
        _ if millis == 0 => "0s".into(),
        Some((name, unit)) => format!("{}{name}", millis / unit),
        None => format!("{millis}ms"),
    }
}

fn table(rows: Vec<Row>) -> String {
    let rows: Vec<Row> = [HEADER.map(Into::into)].into_iter().chain(rows).collect();
    let widths: [usize; HEADER.len()] =
        std::array::from_fn(|i| rows.iter().map(|row| row[i].len()).max().unwrap_or(0));
    let lines = rows.iter().map(|row| {
        let cells = row.iter().zip(widths);
        let line: String = cells
            .map(|(cell, width)| format!("{cell:width$}  "))
            .collect();
        line.trim_end().to_owned()
    });
    lines.collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        for (millis, expected) in [
            (0, "0s"),
            (1, "1ms"),
            (1500, "1500ms"),
            (30_000, "30s"),
            (90_000, "90s"),
            (300_000, "5m"),
            (86_400_000, "1d"),
            (90 * 86_400_000, "90d"),
            (25 * 3_600_000, "25h"),
        ] {
            assert_eq!(duration(Duration::from_millis(millis)), expected);
        }
    }
}
