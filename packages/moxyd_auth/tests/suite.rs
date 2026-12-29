//! The public API from both sides. See `SPEC.md`, section 9.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use moxyd_auth::{
    Deletion, DerivedKey, Error, Expected, Grant, Issuer, IssuerKey, MaxLifetime, MediaType,
    ObjectId, ObjectPath, ObjectUrl, Op, Param, PublicUrl, Purpose, ROOT, Rule, Scope, Secret,
    Signer, Target, TargetTenant, Tenant, UnixDay, Upload, UploadPath, UrlName, Urls, Verifier,
};
use rand::{RngExt, SeedableRng, rngs::SmallRng};
use serde_json::Value;

const SECRET: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const KEY_ID: &str = "backend-1";
/// 2026-12-25 09:00 UTC.
const NOW: u64 = 1_798_189_200;
/// 2026-12-26 00:00 UTC.
const MIDNIGHT: u64 = 1_798_243_200;
const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);

const HOST: &str = "https://media.example.com";
/// With `/moxyd`, as by default.
const BASE: &str = "https://media.example.com/moxyd/my-bucket";
const ID: &str = "01a2a995-da60-7000-8000-000000000001";
const OTHER_ID: &str = "01a2a995-da60-7000-8000-000000000002";

const NO_TENANT: Target = target(None);
const PUBLIC: Target = target(Some(("public", None)));
const USER: Target = target(Some(("users", Some("123"))));
const OTHER_USER: Target = target(Some(("users", Some("124"))));

const fn target(tenant: Option<(&'static str, Option<&'static str>)>) -> Target<'static> {
    Target {
        bucket: "my-bucket",
        tenant: match tenant {
            Some((name, value)) => Some(TargetTenant { name, value }),
            None => None,
        },
    }
}

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn secs(secs: u64) -> Duration {
    Duration::from_secs(secs)
}

fn secret() -> Secret {
    Secret::from_base64(SECRET).unwrap()
}

fn signer() -> Signer {
    Signer::new(KEY_ID, secret()).unwrap()
}

fn tenant(name: &str, param: Param) -> Scope {
    Scope::Tenant {
        name: name.into(),
        param,
    }
}

fn user(value: &str) -> Scope {
    tenant("users", Param::Exact(value.into()))
}

fn grant(scope: Scope) -> Grant {
    Grant {
        bucket: "my-bucket".into(),
        scope,
    }
}

fn upload(scope: Scope) -> Upload {
    Upload {
        bucket: "my-bucket".into(),
        scope,
        media: MediaType::Images,
        max_size: Some(1 << 20),
    }
}

fn deletion(scope: Scope) -> Deletion {
    Deletion {
        bucket: "my-bucket".into(),
        scope,
    }
}

/// `None` stands for objects without a tenant.
fn rule(tenants: &[Option<&str>], any_param: bool, ops: &[Op]) -> Rule {
    Rule {
        bucket: "my-bucket".into(),
        no_tenant: tenants.contains(&None),
        tenants: tenants.iter().flatten().map(|&name| name.into()).collect(),
        any_param,
        ops: ops.into(),
    }
}

const ALL_TENANTS: [Option<&str>; 3] = [None, Some("public"), Some("users")];

fn issuer(allow: Vec<Rule>) -> Issuer {
    Issuer {
        name: "app".into(),
        keys: vec![IssuerKey {
            id: KEY_ID.into(),
            secret: secret(),
        }],
        max_lifetime: MaxLifetime::default(),
        allow,
    }
}

fn verifier_with(allow: Vec<Rule>) -> Verifier {
    Verifier::new(vec![issuer(allow)]).unwrap()
}

/// Allows everything in `my-bucket`.
fn verifier() -> Verifier {
    let ops = [Op::Read, Op::ReadUrl, Op::Write, Op::WriteMany, Op::Delete];
    verifier_with(vec![rule(&ALL_TENANTS, true, &ops)])
}

fn urls() -> Urls {
    Urls::new(&[("my-bucket", &public_url(HOST, true))]).unwrap()
}

fn public_url(base: &str, with_moxyd: bool) -> PublicUrl {
    PublicUrl {
        base: base.into(),
        with_moxyd,
    }
}

fn url(path: &str) -> ObjectUrl {
    urls().parse(&format!("{BASE}/{path}")).unwrap()
}

/// Path as the proxy sees it, and the query.
fn split(signed: &str) -> (String, String) {
    let (url, query) = signed.split_once('?').unwrap();
    let path = url.strip_prefix("https://media.example.com/moxyd").unwrap();
    (path.into(), query.into())
}

fn object_path(path: &str) -> ObjectPath {
    ObjectPath::parse(path).unwrap()
}

/// As the proxy does it: parses the path, then verifies.
fn check_url(path: &str, query: &str, now: u64) -> Result<(), Error> {
    verifier()
        .signed_url(&ObjectPath::parse(path)?, query, at(now))
        .expect("`sig` is present")
        .map(drop)
}

fn is_lifetime<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::InvalidLifetime { .. }))
}

fn is_expired<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::Expired { .. }))
}

fn is_bad_signature<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::BadSignature { .. }))
}

fn is_malformed<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::Malformed(_)))
}

fn is_wrong_kind<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::WrongKind { .. }))
}

fn is_invalid_request<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::InvalidRequest(_)))
}

fn is_invalid_config<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::InvalidConfig(_)))
}

// Vectors and round trip

#[test]
fn vectors() {
    let vectors: Value = serde_json::from_str(include_str!("../testdata/vectors.json")).unwrap();
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    assert_eq!(text(&vectors["secret"]), SECRET);
    assert_eq!(text(&vectors["key_id"]), KEY_ID);
    assert_eq!(vectors["issued_at"], NOW);
    assert_eq!(vectors["expires_at"], NOW + 3600);

    let derivation = &vectors["derivation"];
    let day = UnixDay::from_number(derivation["day"].as_u64().unwrap() as u32);
    for (purpose, name) in [(Purpose::Token, "token_key"), (Purpose::Url, "url_key")] {
        let key = secret().derive(day, purpose).to_base64();
        let key = base64::engine::general_purpose::STANDARD
            .decode(key.as_bytes())
            .unwrap();
        let hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(hex, text(&derivation[name]));
    }

    // Another SDK may write the JSON differently, this one does not.
    let (signer, scope) = (signer(), user("123"));
    let tokens = [
        signer.read_token(&[grant(scope.clone())], HOUR, at(NOW)),
        signer.reusable_write_token(&upload(scope.clone()), HOUR, at(NOW)),
        signer.delete_token(&deletion(scope), HOUR, at(NOW)),
    ];
    for (token, vector) in tokens.iter().zip(vectors["tokens"].as_array().unwrap()) {
        assert_eq!(token.as_ref().unwrap(), &text(&vector["token"]));
    }

    // Has random bytes, so it can only be verified.
    let once = &vectors["tokens"][3];
    let access = verifier().write_token(&text(&once["token"]), at(NOW));
    let access = access.unwrap();
    assert!(access.allows(&USER, MediaType::Images));
    assert_eq!(access.max_size(), Some(1 << 20));
    let name = access.once().unwrap();
    let hash: String = name.hash.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hash, text(&once["used_name"]));
    assert_eq!(name.day, once["used_day"].as_u64().unwrap());

    // `iat` and `exp` are exactly those of the vectors.
    let signer = signer.with_url_step(secs(1)).unwrap();
    let signed_urls = vectors["signed_urls"].as_array().unwrap();
    assert_eq!(signed_urls.len(), 8);
    for vector in signed_urls {
        let object = ObjectId {
            bucket: text(&vector["bucket"]),
            tenant: vector.get("tenant").map(|name| Tenant {
                name: text(name),
                value: vector.get("value").map(text),
            }),
            media: match vector["type"].as_str().unwrap() {
                "files" => MediaType::Files,
                "images" => MediaType::Images,
                other => panic!("{other}"),
            },
            id: text(&vector["id"]).parse().unwrap(),
        };
        if vector["name"] == "?" {
            let query = signer.sign_exists(&object, HOUR, at(NOW)).unwrap();
            assert_eq!(
                query,
                format!(
                    "for=exists&key={KEY_ID}&iat={NOW}&exp={}&sig={}",
                    NOW + 3600,
                    text(&vector["sig"])
                )
            );
            let access = verifier().signed_exists(&object, &query, at(NOW));
            assert!(access.unwrap().unwrap().allowed());
            continue;
        }
        let (name, requested, form) = match vector["name"].as_str().unwrap() {
            "_orig" => (UrlName::Orig, "_orig", ""),
            "*" => (UrlName::Template, "small", "for=variants&"),
            name => (UrlName::Variant(name.into()), name, ""),
        };
        let sig = text(&vector["sig"]);
        let expected = format!("{form}key={KEY_ID}&iat={NOW}&exp={}&sig={sig}", NOW + 3600);

        let url = urls().build(&object, name).unwrap();
        let signed = signer.sign_url(&url, HOUR - secs(1), at(NOW)).unwrap();
        let (path, query) = split(&signed);
        assert_eq!(query, expected, "{vector}");
        let path = path.replace("{variant}", requested);
        assert_eq!(check_url(&path, &expected, NOW), Ok(()), "{vector}");
    }
}

#[test]
fn round_trip() {
    let (signer, verifier) = (signer(), verifier());

    for (scope, target) in [
        (Scope::NoTenant, NO_TENANT),
        (tenant("public", Param::None), PUBLIC),
        (user("123"), USER),
    ] {
        let token = signer.read_token(&[grant(scope.clone())], HOUR, at(NOW));
        let access = verifier.read_token(&token.unwrap(), at(NOW)).unwrap();
        assert!(access.allows(&target));
        assert_eq!(access.expires_at(), at(NOW) + HOUR);
        assert_eq!(access.issuer(), "app");

        for media in [MediaType::Files, MediaType::Images] {
            for max_size in [None, Some(1), Some(u64::MAX)] {
                let upload = Upload {
                    media,
                    max_size,
                    ..upload(scope.clone())
                };
                let other = match media {
                    MediaType::Files => MediaType::Images,
                    MediaType::Images => MediaType::Files,
                };
                let once = signer.write_token(&upload, HOUR, at(NOW)).unwrap();
                let many = signer.reusable_write_token(&upload, HOUR, at(NOW)).unwrap();
                for (token, is_once) in [(once, true), (many, false)] {
                    let access = verifier.write_token(&token, at(NOW)).unwrap();
                    assert!(access.allows(&target, media));
                    assert!(!access.allows(&target, other));
                    assert_eq!(access.max_size(), max_size);
                    assert_eq!(access.once().is_some(), is_once);
                }
            }
        }

        let token = signer.delete_token(&deletion(scope), secs(300), at(NOW));
        let access = verifier.delete_token(&token.unwrap(), at(NOW)).unwrap();
        assert!(access.allows(&target));
    }
}

#[test]
fn tokens_that_work_once_are_unique() {
    let (signer, verifier) = (signer(), verifier());
    let name = |token: &str| verifier.write_token(token, at(NOW)).unwrap().once();
    let token = |lifetime| {
        signer
            .write_token(&upload(user("123")), lifetime, at(NOW))
            .unwrap()
    };
    let tokens = [token(HOUR), token(HOUR)];
    assert_ne!(tokens[0], tokens[1]);
    let first = name(&tokens[0]).unwrap();
    assert_eq!(name(&tokens[0]), Some(first));
    assert_ne!(name(&tokens[1]), Some(first));
    assert_eq!(first.day, NOW / 86_400);

    // The day on which it expires, not on which it was issued.
    let late = signer.write_token(&upload(user("123")), HOUR, at(MIDNIGHT - 60));
    let late = verifier.write_token(&late.unwrap(), at(MIDNIGHT)).unwrap();
    assert_eq!(late.once().unwrap().day, MIDNIGHT / 86_400);
}

#[test]
fn asking_whether_an_object_exists() {
    let signer = signer();
    let object = object_path(&format!("/my-bucket/users/123/images/{ID}/small")).object;
    let query = signer.sign_exists(&object, HOUR, at(NOW + 7)).unwrap();
    // Not rounded.
    assert!(query.starts_with(&format!("for=exists&key={KEY_ID}&iat={}&", NOW + 7)));

    let verify = |verifier: &Verifier, object: &ObjectId, query: &str, now| {
        let access = verifier.signed_exists(object, query, at(now)).unwrap();
        access.map(|access| access.allowed())
    };
    let all = verifier();
    assert_eq!(verify(&all, &object, &query, NOW), Ok(true));
    assert!(is_expired(verify(&all, &object, &query, NOW + 3607)));
    assert!(all.signed_exists(&object, "a=1", at(NOW)).is_none());

    // Every right for this place is enough, but not one for another place.
    for (op, allowed) in [
        (Op::Read, true),
        (Op::ReadUrl, true),
        (Op::Write, true),
        (Op::WriteMany, true),
        (Op::Delete, false),
    ] {
        let here = verifier_with(vec![rule(&[Some("users")], false, &[op])]);
        assert_eq!(verify(&here, &object, &query, NOW), Ok(allowed), "{op:?}");
        let other = verifier_with(vec![rule(&[None, Some("public")], true, &[op])]);
        assert_eq!(verify(&other, &object, &query, NOW), Ok(false), "{op:?}");
    }

    let others: [fn(&mut ObjectId); 6] = [
        |o| o.bucket = "other".into(),
        |o| o.tenant = None,
        |o| o.tenant.as_mut().unwrap().name = "public".into(),
        |o| o.tenant.as_mut().unwrap().value = Some("124".into()),
        |o| o.media = MediaType::Files,
        |o| o.id = OTHER_ID.parse().unwrap(),
    ];
    for (i, change) in others.iter().enumerate() {
        let mut other = object.clone();
        change(&mut other);
        assert!(is_bad_signature(verify(&all, &other, &query, NOW)), "{i}");
    }

    // Neither gives access to the content, nor the other way round.
    for name in ["small", "_orig"] {
        let path = format!("/my-bucket/users/123/images/{ID}/{name}");
        assert!(is_malformed(check_url(&path, &query, NOW)));
        let as_url = query.replace("for=exists&", "");
        assert!(is_bad_signature(check_url(&path, &as_url, NOW)));
    }
    for name in ["small", "_orig", "{variant}"] {
        let url = url(&format!("users/123/images/{ID}/{name}"));
        let (_, query) = split(&signer.sign_url(&url, HOUR, at(NOW)).unwrap());
        assert!(is_malformed(verify(&all, &object, &query, NOW)));
        let query = query.replace("for=variants&", "");
        let query = format!("for=exists&{query}");
        assert!(is_bad_signature(verify(&all, &object, &query, NOW)));
    }

    // The limit is the one of signed URLs.
    let long = |lifetime| {
        let query = signer.sign_exists(&object, lifetime, at(NOW)).unwrap();
        verify(&all, &object, &query, NOW)
    };
    assert_eq!(long(7 * DAY), Ok(true));
    assert!(is_lifetime(long(7 * DAY + secs(1))));

    let mut bad = object.clone();
    bad.tenant.as_mut().unwrap().value = Some("1\n2".into());
    assert!(is_invalid_request(signer.sign_exists(&bad, HOUR, at(NOW))));
    assert!(is_malformed(verify(&all, &bad, &query, NOW)));
}

#[test]
fn kinds_are_not_interchangeable() {
    let (signer, verifier, now) = (signer(), verifier(), at(NOW));
    // The longest lifetime of each kind: a read token is reported as the wrong
    // kind, not as living too long for a deletion.
    let read = signer.read_token(&[grant(user("123"))], DAY, now).unwrap();
    let write = signer.write_token(&upload(user("123")), HOUR, now).unwrap();
    let delete = signer
        .delete_token(&deletion(user("123")), secs(300), now)
        .unwrap();

    assert!(verifier.read_token(&read, now).is_ok());
    assert!(is_wrong_kind(verifier.read_token(&write, now)));
    assert!(is_wrong_kind(verifier.read_token(&delete, now)));

    assert!(is_wrong_kind(verifier.write_token(&read, now)));
    assert!(verifier.write_token(&write, now).is_ok());
    assert!(is_wrong_kind(verifier.write_token(&delete, now)));

    assert!(is_wrong_kind(verifier.delete_token(&read, now)));
    assert!(is_wrong_kind(verifier.delete_token(&write, now)));
    assert!(verifier.delete_token(&delete, now).is_ok());
}

// Permissions

/// The table of section 1: covers no tenant, `public`, `users/123`.
fn scope_table() -> [(Scope, [bool; 3]); 7] {
    [
        (Scope::NoTenant, [true, false, false]),
        (tenant("public", Param::None), [false, true, false]),
        (tenant("public", Param::Any), [false, true, false]),
        (tenant("users", Param::None), [false, false, false]),
        (user("123"), [false, false, true]),
        (tenant("users", Param::Any), [false, false, true]),
        (Scope::Any, [true, true, true]),
    ]
}

#[test]
fn scopes_and_issuer_rules() {
    let targets = [NO_TENANT, PUBLIC, USER];

    // Every set of tenants except the empty one, which is invalid, with and without `any_param`, every single op.
    for set in 1..8 {
        let tenants: Vec<_> = ALL_TENANTS
            .into_iter()
            .enumerate()
            .filter_map(|(i, tenant)| (set >> i & 1 == 1).then_some(tenant))
            .collect();
        for any_param in [false, true] {
            for op in [Op::Read, Op::ReadUrl, Op::Write, Op::WriteMany, Op::Delete] {
                let verifier = verifier_with(vec![rule(&tenants, any_param, &[op])]);

                for (scope, row) in scope_table() {
                    let is_any = matches!(
                        scope,
                        Scope::Any
                            | Scope::Tenant {
                                param: Param::Any,
                                ..
                            }
                    );
                    let token = signer().read_token(&[grant(scope.clone())], HOUR, at(NOW));
                    let read = verifier.read_token(&token.unwrap(), at(NOW)).unwrap();

                    for (i, target) in targets.iter().enumerate() {
                        let ruled = set >> i & 1 == 1;
                        let expected = row[i] && ruled && op == Op::Read && (any_param || !is_any);
                        assert_eq!(
                            read.allows(target),
                            expected,
                            "{scope:?} {target:?} {tenants:?} {any_param} {op:?}"
                        );
                    }

                    if is_any {
                        continue;
                    }
                    let token = signer().write_token(&upload(scope.clone()), HOUR, at(NOW));
                    let write = verifier.write_token(&token.unwrap(), at(NOW)).unwrap();
                    let token =
                        signer().reusable_write_token(&upload(scope.clone()), HOUR, at(NOW));
                    let many = verifier.write_token(&token.unwrap(), at(NOW)).unwrap();
                    let token = signer().delete_token(&deletion(scope), secs(60), at(NOW));
                    let delete = verifier.delete_token(&token.unwrap(), at(NOW)).unwrap();
                    for (i, target) in targets.iter().enumerate() {
                        let ruled = row[i] && set >> i & 1 == 1;
                        assert_eq!(
                            write.allows(target, MediaType::Images),
                            ruled && op == Op::Write
                        );
                        assert_eq!(
                            many.allows(target, MediaType::Images),
                            ruled && op == Op::WriteMany
                        );
                        assert_eq!(delete.allows(target), ruled && op == Op::Delete);
                    }
                }

                // A signed URL is an operation of its own and never needs `any_param`.
                for (i, path) in ["", "public/", "users/123/"].iter().enumerate() {
                    let url = url(&format!("{path}images/{ID}/small"));
                    let (path, query) = split(&signer().sign_url(&url, HOUR, at(NOW)).unwrap());
                    let access = verifier.signed_url(&object_path(&path), &query, at(NOW));
                    assert_eq!(
                        access.unwrap().unwrap().allowed(),
                        set >> i & 1 == 1 && op == Op::ReadUrl
                    );
                }
            }
        }
    }
}

#[test]
fn other_buckets_and_values() {
    let token = signer().read_token(&[grant(Scope::Any)], HOUR, at(NOW));
    let any = verifier().read_token(&token.unwrap(), at(NOW)).unwrap();
    let token = signer().read_token(&[grant(user("123"))], HOUR, at(NOW));
    let one = verifier().read_token(&token.unwrap(), at(NOW)).unwrap();

    let elsewhere = Target {
        bucket: "other",
        ..USER
    };
    assert!(!any.allows(&elsewhere));
    assert!(any.allows(&OTHER_USER));
    assert!(one.allows(&USER));
    assert!(!one.allows(&OTHER_USER));
}

#[test]
fn rules_and_grants_are_not_combined() {
    // One rule has the tenant, the other one the operation.
    let verifier = verifier_with(vec![
        rule(&[Some("users")], false, &[Op::Write]),
        rule(&[Some("public")], true, &[Op::Read]),
    ]);
    let grants = [
        grant(user("123")),
        grant(Scope::Any),
        grant(tenant("public", Param::None)),
    ];
    let token = signer().read_token(&grants, HOUR, at(NOW)).unwrap();
    let access = verifier.read_token(&token, at(NOW)).unwrap();
    assert!(access.allows(&PUBLIC));
    assert!(!access.allows(&USER));

    // A grant through "any" does not spoil an exact one next to it.
    let verifier = verifier_with(vec![rule(&[Some("users")], false, &[Op::Read])]);
    let access = verifier.read_token(&token, at(NOW)).unwrap();
    assert!(access.allows(&USER));
    assert!(!access.allows(&OTHER_USER));
}

#[test]
fn objects_without_a_tenant_need_no_tenant() {
    let grants = [
        grant(Scope::NoTenant),
        grant(Scope::Any),
        grant(user("123")),
        grant(tenant("public", Param::None)),
    ];
    let token = signer().read_token(&grants, HOUR, at(NOW)).unwrap();
    // The rule, then access without a tenant, to `public` and to `users`.
    for (tenants, expected) in [
        (&[None][..], [true, false, false]),
        (&[Some("users")], [false, false, true]),
        (&[Some("public"), Some("users")], [false, true, true]),
        (&[None, Some("public")], [true, true, false]),
    ] {
        let verifier = verifier_with(vec![rule(tenants, true, &[Op::Read])]);
        let access = verifier.read_token(&token, at(NOW)).unwrap();
        let allowed = [NO_TENANT, PUBLIC, USER].map(|target| access.allows(&target));
        assert_eq!(allowed, expected, "{tenants:?}");
    }
}

// Tampering

/// Result of every `Verifier` method for one text.
fn verify_all(token: &str) -> [Result<(), Error>; 3] {
    let (verifier, now) = (verifier(), at(NOW));
    [
        verifier.read_token(token, now).map(drop),
        verifier.write_token(token, now).map(drop),
        verifier.delete_token(token, now).map(drop),
    ]
}

fn one_of_each_kind() -> [String; 3] {
    let (signer, now) = (signer(), at(NOW));
    [
        signer.read_token(&[grant(user("123"))], HOUR, now),
        signer.write_token(&upload(user("123")), HOUR, now),
        signer.delete_token(&deletion(user("123")), secs(60), now),
    ]
    .map(Result::unwrap)
}

#[test]
fn changed_tokens() {
    for token in one_of_each_kind() {
        assert!(verify_all(&token).iter().any(Result::is_ok));

        // Every bit of the text. The last character has unused bits.
        for i in 0..token.len() * 8 {
            let mut bytes = token.clone().into_bytes();
            bytes[i / 8] ^= 1 << (i % 8);
            let Ok(token) = String::from_utf8(bytes) else {
                continue;
            };
            assert!(verify_all(&token).iter().all(Result::is_err), "{token}");
        }
        for len in 0..token.len() {
            let result = verify_all(&token[..len]);
            assert!(result.iter().all(Result::is_err), "{len}");
        }
        for text in [
            format!("{token}="),
            format!("{token}\n"),
            format!(" {token}"),
            format!("{token}{}", "A".repeat(4096)),
        ] {
            assert!(verify_all(&text).into_iter().all(is_malformed), "{text}");
        }
    }
}

#[test]
fn every_part_of_a_token_is_signed() {
    let token = signer()
        .read_token(&[grant(user("123"))], HOUR, at(NOW))
        .unwrap();
    let other = signer()
        .read_token(&[grant(user("124"))], HOUR, at(NOW))
        .unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    let other: Vec<&str> = other.split('.').collect();
    let with = |i: usize, part: &str| {
        let mut parts = parts.clone();
        parts[i] = part;
        verifier().read_token(&parts.join("."), at(NOW)).map(drop)
    };

    assert_eq!(with(0, "v1"), Ok(()));
    assert!(is_bad_signature(with(2, &(NOW - 1).to_string())));
    assert!(is_bad_signature(with(3, &(NOW + 3601).to_string())));
    assert!(is_bad_signature(with(4, other[4])));
    assert!(is_bad_signature(with(5, other[5])));
    // The signature is checked before the payload is looked at.
    assert!(is_bad_signature(with(4, "")));
    assert!(is_bad_signature(with(4, "e30")));
    assert!(is_bad_signature(with(5, "")));

    // Even with the same secret, the id of the key cannot be changed.
    let mut renamed = issuer(vec![]);
    renamed.keys[0].id = "backend-2".into();
    let token = token.replacen(KEY_ID, "backend-2", 1);
    let result = Verifier::new(vec![renamed]).unwrap();
    assert!(is_bad_signature(result.read_token(&token, at(NOW))));
}

#[test]
fn token_parts() {
    let token = signer()
        .read_token(&[grant(user("123"))], HOUR, at(NOW))
        .unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 6);

    for i in 0..parts.len() {
        let mut fewer = parts.clone();
        fewer.remove(i);
        let mut more = parts.clone();
        more.insert(i, "");
        for parts in [fewer, more] {
            let text = parts.join(".");
            assert!(verify_all(&text).into_iter().all(is_malformed), "{text}");
        }
    }
    for text in [format!("{token}."), format!("{token}.AAAA")] {
        assert!(verify_all(&text).into_iter().all(is_malformed), "{text}");
    }

    for (i, bad) in [
        (1, ""),
        (1, "Backend-1"),
        (2, ""),
        (2, "-1"),
        (2, "01798189200"),
        (2, "99999999999999999999"),
        (3, "1798192800a"),
        (3, "01798192800"),
        (5, "AA"),
        (5, "A"),
    ] {
        let mut parts = parts.clone();
        parts[i] = bad;
        let result = verifier().read_token(&parts.join("."), at(NOW));
        match (i, bad) {
            // Valid base64, but no signature.
            (5, "AA") => assert!(is_bad_signature(result)),
            _ => assert!(is_malformed(result), "{i} {bad}"),
        }
    }
}

#[test]
fn token_versions() {
    let token = signer()
        .read_token(&[grant(user("123"))], HOUR, at(NOW))
        .unwrap();
    let rest = token.strip_prefix("v1").unwrap();

    // Whatever follows, because another version may change it.
    for (version, rest) in [(2, rest), (0, rest), (12, ".a.b"), (2, ""), (2, "........")] {
        let text = format!("v{version}{rest}");
        let expected = Err(Error::UnsupportedVersion { version });
        assert!(verify_all(&text).iter().all(|r| *r == expected), "{text}");
    }
    // Characters are checked before the version.
    for text in ["v2.a b", "v2.é", "v2.a+b", "v2.a="] {
        assert!(verify_all(text).into_iter().all(is_malformed), "{text}");
    }
    for bad in ["", "v", "1", "V1", "v01", "v-1", "v1a", "vv1"] {
        let text = format!("{bad}{rest}");
        assert!(verify_all(&text).into_iter().all(is_malformed), "{text}");
    }
}

#[test]
fn changed_urls() {
    for path in ["users/123/images", "images"] {
        for name in ["small", "{variant}"] {
            let signed = signer()
                .sign_url(&url(&format!("{path}/{ID}/{name}")), HOUR, at(NOW))
                .unwrap();
            let (path, query) = split(&signed);
            let path = path.replace("{variant}", "small");
            assert_eq!(check_url(&path, &query, NOW), Ok(()));

            for i in 0..query.len() * 8 {
                let mut bytes = query.clone().into_bytes();
                bytes[i / 8] ^= 1 << (i % 8);
                let Ok(query) = String::from_utf8(bytes) else {
                    continue;
                };
                // `None` if the name `sig` itself is broken: not a signed URL.
                let result = verifier().signed_url(&object_path(&path), &query, at(NOW));
                assert!(result.is_none_or(|r| r.is_err()), "{query}");
            }

            // The name does not matter for a template, everything before does.
            let end = match name {
                "small" => path.len(),
                _ => path.len() - "small".len(),
            };
            for i in 0..end * 8 {
                let mut bytes = path.clone().into_bytes();
                bytes[i / 8] ^= 1 << (i % 8);
                let Ok(path) = String::from_utf8(bytes) else {
                    continue;
                };
                assert!(check_url(&path, &query, NOW).is_err(), "{path}");
            }
        }
    }
}

#[test]
fn url_parameters() {
    let (path, query) = split(
        &signer()
            .sign_url(&url(&format!("images/{ID}/small")), HOUR, at(NOW))
            .unwrap(),
    );
    let pairs: Vec<&str> = query.split('&').collect();
    assert_eq!(pairs.len(), 4);

    let reversed: Vec<&str> = pairs.iter().rev().copied().collect();
    assert_eq!(check_url(&path, &reversed.join("&"), NOW), Ok(()));
    let extra = format!("a=1&&b&{query}&%73ig=2");
    assert_eq!(check_url(&path, &extra, NOW), Ok(()));

    for (i, pair) in pairs.iter().enumerate() {
        let repeated = format!("{query}&{pair}");
        assert!(is_malformed(check_url(&path, &repeated, NOW)), "{repeated}");

        let mut missing = pairs.clone();
        missing.remove(i);
        let missing = missing.join("&");
        match pair.starts_with("sig=") {
            true => assert!(
                verifier()
                    .signed_url(&object_path(&path), &missing, at(NOW))
                    .is_none()
            ),
            false => assert!(is_malformed(check_url(&path, &missing, NOW)), "{missing}"),
        }
    }

    for bad in ["for=", "for", "for=all", "for=variants&for=variants"] {
        let query = format!("{bad}&{query}");
        assert!(is_malformed(check_url(&path, &query, NOW)), "{bad}");
    }
    for (from, to) in [
        ("iat=", "iat=0"),
        ("iat=", "iat=%2B"),
        ("exp=", "exp=-"),
        ("key=", "key=A"),
        ("sig=", "sig=="),
    ] {
        let query = query.replace(from, to);
        assert!(is_malformed(check_url(&path, &query, NOW)), "{query}");
    }

    for query in ["", "a=1", "signature=1", "SIG=1"] {
        assert!(
            verifier()
                .signed_url(&object_path(&path), query, at(NOW))
                .is_none()
        );
    }
    assert!(is_malformed(check_url(&path, "sig", NOW)));
}

#[test]
fn invalid_request_paths() {
    let path = format!("/my-bucket/images/{ID}/small");
    assert!(ObjectPath::parse(&path).is_ok());

    for bad in [
        "",
        "/",
        &path[1..],
        &format!("{path}/"),
        &format!("/{path}"),
        &path.replace("/images", "//images"),
        &path.replace("/images", "/./images"),
        &path.replace("/images", "/../my-bucket/images"),
        &path.replace("small", "%73mall"),
        &path.replace("small", "small\n"),
        &path.replace("small", "{variant}"),
        &path.replace("small", "*"),
        &path.replace("my-bucket", "My-bucket"),
        &path.replace("/small", ""),
        "/my-bucket",
    ] {
        assert_eq!(ObjectPath::parse(bad), Err(Error::NotMoxyd), "{bad:?}");
    }
}

#[test]
fn paths_without_a_name() {
    let id: moxyd_auth::Uuid = ID.parse().unwrap();
    for (scope, tenant) in [
        ("", None),
        ("/public", Some(("public", None))),
        ("/users/123", Some(("users", Some("123")))),
        // A tenant and a value may be called like a media type.
        ("/images", Some(("images", None))),
        ("/images/files", Some(("images", Some("files")))),
    ] {
        for (name, media) in [("files", MediaType::Files), ("images", MediaType::Images)] {
            let upload = UploadPath {
                bucket: "my-bucket".into(),
                tenant: tenant.map(|(name, value)| Tenant {
                    name: name.into(),
                    value: value.map(Into::into),
                }),
                media,
            };
            let object = ObjectId {
                bucket: upload.bucket.clone(),
                tenant: upload.tenant.clone(),
                media,
                id,
            };
            let path = format!("/my-bucket{scope}/{name}");
            let unnamed = format!("{path}/{ID}");

            assert_eq!(UploadPath::parse(&path).as_ref(), Ok(&upload));
            assert_eq!(upload.target(), target(tenant));
            assert_eq!(ObjectPath::parse_unnamed(&unnamed).as_ref(), Ok(&object));

            let url = |path: &str| format!("{HOST}/moxyd{path}");
            assert_eq!(urls().build_upload(&upload), Ok(url(&path)));
            assert_eq!(urls().build_unnamed(&object), Ok(url(&unnamed)));

            // No path has two meanings.
            assert!(ObjectPath::parse(&unnamed).is_err(), "{unnamed}");
            assert!(UploadPath::parse(&unnamed).is_err(), "{unnamed}");
            assert!(ObjectPath::parse_unnamed(&path).is_err(), "{path}");
            let named = format!("{unnamed}/_orig");
            assert!(ObjectPath::parse_unnamed(&named).is_err(), "{named}");
            assert!(UploadPath::parse(&named).is_err(), "{named}");
        }
    }

    for bad in [
        "",
        "/",
        "/images",
        "/my-bucket",
        "/my-bucket/",
        "my-bucket/images",
        "/my-bucket/images/",
        "//my-bucket/images",
        "/my-bucket//images",
        "/my-bucket/videos",
        "/my-bucket/%69mages",
        "/my-bucket/_default/images",
        "/my-bucket/users/../images",
        "/my-bucket/users/1/2/images",
        "/My-bucket/images",
    ] {
        assert_eq!(UploadPath::parse(bad), Err(Error::NotMoxyd), "{bad:?}");
        let unnamed = format!("{bad}/{ID}");
        let result = ObjectPath::parse_unnamed(&unnamed);
        assert_eq!(result, Err(Error::NotMoxyd), "{unnamed:?}");
    }
    for id in ["", "1", &ID.to_uppercase(), &ID.replace("-7", "-4")] {
        let path = format!("/my-bucket/images/{id}");
        let result = ObjectPath::parse_unnamed(&path);
        assert_eq!(result, Err(Error::NotMoxyd), "{path:?}");
    }
}

#[test]
fn urls_without_a_name_are_checked() {
    let upload = |bucket: &str, value: Option<&str>| UploadPath {
        bucket: bucket.into(),
        tenant: Some(Tenant {
            name: "users".into(),
            value: value.map(Into::into),
        }),
        media: MediaType::Images,
    };
    assert!(is_invalid_request(
        urls().build_upload(&upload("other", None))
    ));
    let path = upload("my-bucket", Some("1/../2"));
    assert!(is_invalid_request(urls().build_upload(&path)));
}

#[test]
fn keys_of_the_other_purpose() {
    let day = UnixDay::at(at(NOW)).unwrap();
    // A key that claims the wrong purpose, as in a mix-up between services.
    let swapped = |from, to| {
        let key = secret().derive(day, from).to_base64();
        let key = DerivedKey::from_base64(&key, day, to).unwrap();
        Signer::from_derived(KEY_ID, key).unwrap()
    };

    let token = swapped(Purpose::Url, Purpose::Token)
        .read_token(&[grant(user("123"))], HOUR, at(NOW))
        .unwrap();
    assert!(is_bad_signature(verifier().read_token(&token, at(NOW))));

    let signed = swapped(Purpose::Token, Purpose::Url)
        .sign_url(&url(&format!("images/{ID}/small")), HOUR, at(NOW))
        .unwrap();
    let (path, query) = split(&signed);
    assert!(is_bad_signature(check_url(&path, &query, NOW)));
}

#[test]
fn unknown_and_foreign_keys() {
    let grants = [grant(user("123"))];
    let token = Signer::new("other", secret())
        .unwrap()
        .read_token(&grants, HOUR, at(NOW))
        .unwrap();
    assert_eq!(
        verifier().read_token(&token, at(NOW)).unwrap_err(),
        Error::UnknownKey {
            key_id: "other".into()
        }
    );

    let token = Signer::new(KEY_ID, Secret::generate().unwrap())
        .unwrap()
        .read_token(&grants, HOUR, at(NOW))
        .unwrap();
    assert!(is_bad_signature(verifier().read_token(&token, at(NOW))));
}

// Time

#[test]
fn first_and_last_second() {
    let token = signer()
        .read_token(&[grant(user("123"))], HOUR, at(NOW))
        .unwrap();
    let (path, query) = split(
        &signer()
            .with_url_step(secs(1))
            .unwrap()
            .sign_url(&url(&format!("images/{ID}/small")), HOUR - secs(1), at(NOW))
            .unwrap(),
    );
    let verifier = verifier();
    let verify = |now: SystemTime| {
        let signed = verifier
            .signed_url(&object_path(&path), &query, now)
            .unwrap();
        let token = verifier.read_token(&token, now);
        assert_eq!(token.as_ref().err(), signed.as_ref().err());
        token.map(drop)
    };

    // The clock of the backend may be 5 minutes ahead.
    assert!(is_lifetime(verify(at(NOW - 301))));
    assert_eq!(verify(at(NOW - 300)), Ok(()));
    assert_eq!(verify(at(NOW)), Ok(()));
    assert_eq!(verify(at(NOW + 3599) + Duration::from_millis(999)), Ok(()));
    assert!(is_expired(verify(at(NOW + 3600))));
    assert!(is_expired(verify(at(NOW + 365 * 86_400))));
    assert!(is_lifetime(verify(at(NOW - 365 * 86_400))));
    // A broken clock must not cause a panic.
    assert!(is_lifetime(verify(at(0))));
    assert!(is_lifetime(verify(UNIX_EPOCH - HOUR)));
}

#[test]
fn around_midnight() {
    let verifier = verifier();
    for issued in [MIDNIGHT - 1, MIDNIGHT, MIDNIGHT + 1] {
        let token = signer()
            .read_token(&[grant(user("123"))], DAY, at(issued))
            .unwrap();
        for now in [issued - 300, issued, issued + 2, issued + 86_399] {
            assert!(
                verifier.read_token(&token, at(now)).is_ok(),
                "{issued} {now}"
            );
        }
        assert!(is_expired(verifier.read_token(&token, at(issued + 86_400))));
    }
}

#[test]
fn url_steps() {
    let url = url(&format!("images/{ID}/small"));
    let sign = |signer: &Signer, now| signer.sign_url(&url, HOUR, at(now)).unwrap();
    let hourly = signer();

    // The same URL within a step, another one after it, also across midnight.
    let first = sign(&hourly, MIDNIGHT - 3600);
    assert!(first.contains(&format!(
        "&iat={}&exp={}&",
        MIDNIGHT - 3600,
        MIDNIGHT + 3600
    )));
    assert_eq!(sign(&hourly, MIDNIGHT - 1), first);
    let second = sign(&hourly, MIDNIGHT);
    assert_ne!(second, first);
    assert_eq!(sign(&hourly, MIDNIGHT + 3599), second);
    assert_ne!(sign(&hourly, MIDNIGHT + 3600), second);

    let (path, query) = split(&first);
    assert_eq!(check_url(&path, &query, MIDNIGHT + 3599), Ok(()));
    assert!(is_expired(check_url(&path, &query, MIDNIGHT + 3600)));

    // The longest step still stays within one day.
    let daily = signer().with_url_step(DAY).unwrap();
    let (path, query) = split(&sign(&daily, MIDNIGHT + 86_399));
    assert!(query.contains(&format!("iat={MIDNIGHT}&")));
    assert_eq!(check_url(&path, &query, MIDNIGHT + 86_399), Ok(()));

    for step in [
        Duration::ZERO,
        secs(7),
        DAY * 2,
        Duration::from_millis(500),
        Duration::from_millis(1500),
        Duration::MAX,
    ] {
        assert!(is_invalid_config(signer().with_url_step(step)), "{step:?}");
    }
}

#[test]
fn tokens_are_not_rounded() {
    let (signer, verifier, now) = (signer(), verifier(), at(NOW + 1234));
    let end = now + secs(60);

    let token = signer.read_token(&[grant(user("1"))], secs(60), now);
    let access = verifier.read_token(&token.unwrap(), now).unwrap();
    assert_eq!(access.expires_at(), end);
    let token = signer.write_token(&upload(user("1")), secs(60), now);
    let access = verifier.write_token(&token.unwrap(), now).unwrap();
    assert_eq!(access.expires_at(), end);
    let token = signer.delete_token(&deletion(user("1")), secs(60), now);
    let access = verifier.delete_token(&token.unwrap(), now).unwrap();
    assert_eq!(access.expires_at(), end);
}

#[test]
fn lifetime_limits() {
    let (signer, verifier, now) = (signer(), verifier(), at(NOW));
    let second = secs(1);

    let read = |lifetime| {
        let token = signer.read_token(&[grant(user("1"))], lifetime, now);
        verifier.read_token(&token.unwrap(), now).map(drop)
    };
    assert_eq!(read(DAY), Ok(()));
    assert!(is_lifetime(read(DAY + second)));
    let message = read(DAY + second).unwrap_err().to_string();
    for part in ["app", "86401", "86400", KEY_ID] {
        assert!(message.contains(part), "{message}");
    }

    let write = |lifetime| {
        let token = signer.write_token(&upload(user("1")), lifetime, now);
        verifier.write_token(&token.unwrap(), now).map(drop)
    };
    assert_eq!(write(HOUR), Ok(()));
    assert!(is_lifetime(write(HOUR + second)));

    let delete = |lifetime| {
        let token = signer.delete_token(&deletion(user("1")), lifetime, now);
        verifier.delete_token(&token.unwrap(), now).map(drop)
    };
    assert_eq!(delete(secs(300)), Ok(()));
    assert!(is_lifetime(delete(secs(301))));

    // The step counts towards the limit.
    let url = url(&format!("images/{ID}/small"));
    let sign = |lifetime| {
        let (path, query) = split(&signer.sign_url(&url, lifetime, now).unwrap());
        check_url(&path, &query, NOW)
    };
    assert_eq!(sign(7 * DAY - HOUR), Ok(()));
    assert!(is_lifetime(sign(7 * DAY - HOUR + second)));
}

// Signed variants

#[test]
fn one_signature_for_all_variants() {
    let template = url(&format!("users/123/images/{ID}/{{variant}}"));
    let signed = signer().sign_url(&template, HOUR, at(NOW)).unwrap();
    assert!(signed.starts_with(&format!(
        "{BASE}/users/123/images/{ID}/{{variant}}?for=variants&key="
    )));
    let (path, query) = split(&signed);
    let check = |path: &str| check_url(path, &query, NOW);

    for name in [
        "small",
        "small.webp",
        "added-later.jpeg",
        "zoom@0_0_0",
        "zoom@4_8_11.webp",
        "zoom.json",
    ] {
        assert_eq!(check(&path.replace("{variant}", name)), Ok(()), "{name}");
    }
    for name in [
        "_orig",
        "_meta",
        "*",
        "{variant}",
        "",
        "a/b",
        "..",
        "zoom@01_0_0",
        "zoom@1_0",
    ] {
        let path = path.replace("{variant}", name);
        let expected = match name {
            "_orig" => is_malformed(check(&path)),
            _ => check(&path) == Err(Error::NotMoxyd),
        };
        assert!(expected, "{name}");
    }

    let small = path.replace("{variant}", "small");
    assert!(is_bad_signature(check(&small.replace(ID, OTHER_ID))));
    assert!(is_bad_signature(check(&small.replace("123", "124"))));
    let files = small.replace("images", "files");
    assert_eq!(check(&files), Err(Error::NotMoxyd));
    assert!(is_malformed(check(&files.replace("small", "_orig"))));

    // `for` cannot be removed or added.
    let without = query.replace("for=variants&", "");
    assert!(is_bad_signature(check_url(&small, &without, NOW)));
    let exact = url(&format!("users/123/images/{ID}/small"));
    let (path, query) = split(&signer().sign_url(&exact, HOUR, at(NOW)).unwrap());
    let with = format!("for=variants&{query}");
    assert!(is_bad_signature(check_url(&path, &with, NOW)));

    // One exact URL covers no other name.
    for name in ["small.webp", "_orig", "large", "small@0_0_0"] {
        let path = path.replace("small", name);
        assert!(is_bad_signature(check_url(&path, &query, NOW)), "{name}");
    }
    let any = path.replace("small", "*");
    assert_eq!(check_url(&any, &query, NOW), Err(Error::NotMoxyd));
}

/// Their lines in the signed text are empty, not missing.
#[test]
fn a_missing_tenant_or_value_is_signed_too() {
    let scopes = ["", "/public", "/users/123", "/images", "/images/123"];
    let path = |scope: &str| format!("/my-bucket{scope}/images/{ID}/small");
    for signed_scope in scopes {
        let signed = signer()
            .sign_url(
                &url(&path(signed_scope)["/my-bucket/".len()..]),
                HOUR,
                at(NOW),
            )
            .unwrap();
        let (_, query) = split(&signed);
        for scope in scopes {
            let result = check_url(&path(scope), &query, NOW);
            match scope == signed_scope {
                true => assert_eq!(result, Ok(())),
                false => assert!(is_bad_signature(result), "{signed_scope} {scope}"),
            }
        }
    }
}

#[test]
fn a_signature_belongs_to_one_object() {
    let tenant = |name: &str, value: Option<&str>| {
        Some(Tenant {
            name: name.into(),
            value: value.map(Into::into),
        })
    };
    let exact = url(&format!("users/123/images/{ID}/small"));
    let template = url(&format!("users/123/images/{ID}/{{variant}}"));
    let path = object_path(&format!("/my-bucket/users/123/images/{ID}/small"));
    let query = |url| split(&signer().sign_url(url, HOUR, at(NOW)).unwrap()).1;
    let verify = |path: &ObjectPath, query: &str| {
        let access = verifier().signed_url(path, query, at(NOW)).unwrap();
        access.map(|access| access.allowed())
    };

    let with = |change: &dyn Fn(&mut ObjectPath)| {
        let mut path = path.clone();
        change(&mut path);
        path
    };
    let other_objects = [
        with(&|p| p.object.bucket = "other".into()),
        with(&|p| p.object.tenant = None),
        with(&|p| p.object.tenant = tenant("users", None)),
        with(&|p| p.object.tenant = tenant("public", Some("123"))),
        with(&|p| p.object.tenant = tenant("users", Some("124"))),
        with(&|p| p.object.id = OTHER_ID.parse().unwrap()),
    ];
    let original = with(&|p| p.name = UrlName::Orig);
    let file = with(&|p| {
        p.object.media = MediaType::Files;
        p.name = UrlName::Orig;
    });
    let other_name = with(&|p| p.name = UrlName::Variant("large".into()));

    for query in [query(&exact), query(&template)] {
        assert_eq!(verify(&path, &query), Ok(true));
        for other in &other_objects {
            assert!(is_bad_signature(verify(other, &query)), "{other:?}");
        }
    }
    for other in [&original, &file, &other_name] {
        assert!(is_bad_signature(verify(other, &query(&exact))), "{other:?}");
    }
    assert!(is_malformed(verify(&original, &query(&template))));
    assert!(is_malformed(verify(&file, &query(&template))));
    assert_eq!(verify(&other_name, &query(&template)), Ok(true));

    // An original, where only the type differs.
    let signed = query(&url(&format!("users/123/images/{ID}/_orig")));
    assert_eq!(verify(&original, &signed), Ok(true));
    assert!(is_bad_signature(verify(&file, &signed)));
}

#[test]
fn hand_made_paths_are_checked() {
    // Spells the same text as `users/123`, but names another tenant.
    let signed = signer()
        .sign_url(&url(&format!("users/123/images/{ID}/small")), HOUR, at(NOW))
        .unwrap();
    let (path, query) = split(&signed);
    let path = object_path(&path);

    let mut joined = path.clone();
    joined.object.tenant = Some(Tenant {
        name: "users/123".into(),
        value: None,
    });
    let mut template = path.clone();
    template.name = UrlName::Template;
    let mut file = path.clone();
    file.object.media = MediaType::Files;
    for path in [joined, template, file] {
        let result = verifier().signed_url(&path, &query, at(NOW)).unwrap();
        assert!(is_malformed(result), "{path:?}");
    }
}

#[test]
fn requests_and_urls_are_parsed_alike() {
    for (path, target) in [
        (format!("images/{ID}/small"), NO_TENANT),
        (format!("public/images/{ID}/small.webp"), PUBLIC),
        (format!("users/123/files/{ID}/_orig"), USER),
    ] {
        let url = url(&path);
        let request = object_path(&format!("/my-bucket/{path}"));
        assert_eq!(&request.object, url.object());
        assert_eq!(&request.name, url.name());
        assert_eq!(request.target(), target);
    }
}

#[test]
fn signature_ignores_the_public_url() {
    let sign = |base: &str, with_moxyd: bool, start: &str| {
        let urls = Urls::new(&[("my-bucket", &public_url(base, with_moxyd))]).unwrap();
        let url = urls.parse(&format!("{start}/files/{ID}/_orig")).unwrap();
        let signed = signer().sign_url(&url, HOUR, at(NOW)).unwrap();
        signed.split_once('?').unwrap().1.to_owned()
    };
    let query = sign(HOST, true, BASE);
    let local = "http://localhost:8080/media";
    for (with_moxyd, start) in [(true, "/moxyd/my-bucket"), (false, "/my-bucket")] {
        assert_eq!(sign(local, with_moxyd, &format!("{local}{start}")), query);
    }
    let path = format!("/my-bucket/files/{ID}/_orig");
    assert_eq!(check_url(&path, &query, NOW), Ok(()));
}

// Issuing

#[test]
fn invalid_requests() {
    let (signer, now) = (signer(), at(NOW));

    assert!(is_invalid_request(signer.read_token(&[], HOUR, now)));
    let mut bad: Vec<Scope> = ["", "_default", "Users", "a/b", "*"]
        .map(|name| tenant(name, Param::None))
        .into();
    bad.extend(["", ".", "..", "_", "a/b", "*"].map(user));
    for scope in bad {
        let grants = [grant(Scope::NoTenant), grant(scope.clone())];
        assert!(is_invalid_request(signer.read_token(&grants, HOUR, now)));
        let upload = upload(scope.clone());
        assert!(is_invalid_request(signer.write_token(&upload, HOUR, now)));
        let area = deletion(scope);
        assert!(is_invalid_request(signer.delete_token(&area, HOUR, now)));
    }

    let bucket = Grant {
        bucket: "My-bucket".into(),
        scope: Scope::NoTenant,
    };
    assert!(is_invalid_request(signer.read_token(&[bucket], HOUR, now)));

    for scope in [Scope::Any, tenant("users", Param::Any)] {
        let upload = upload(scope.clone());
        assert!(is_invalid_request(signer.write_token(&upload, HOUR, now)));
        let area = deletion(scope);
        assert!(is_invalid_request(signer.delete_token(&area, HOUR, now)));
    }

    let empty = Upload {
        max_size: Some(0),
        ..upload(user("1"))
    };
    assert!(is_invalid_request(signer.write_token(&empty, HOUR, now)));

    let grants = [grant(user("1"))];
    let url = url(&format!("images/{ID}/small"));
    for lifetime in [Duration::ZERO, Duration::from_millis(999), Duration::MAX] {
        assert!(is_invalid_request(
            signer.read_token(&grants, lifetime, now)
        ));
        assert!(is_invalid_request(signer.sign_url(&url, lifetime, now)));
    }
    let before = UNIX_EPOCH - HOUR;
    assert!(is_invalid_request(signer.read_token(&grants, HOUR, before)));
}

#[test]
fn read_token_fits_into_a_cookie() {
    let grants: Vec<Grant> = (0..100)
        .map(|i| grant(user(&format!("01a2a995-da60-7000-8000-{i:012}"))))
        .collect();
    let sign = |n: usize| signer().read_token(&grants[..n], HOUR, at(NOW));

    let largest = (1..100).take_while(|&n| sign(n).is_ok()).last().unwrap();
    assert_eq!(largest, 45);
    let token = sign(largest).unwrap();
    assert!(token.len() <= 3800);
    assert!(verifier().read_token(&token, at(NOW)).is_ok());
    assert!(matches!(
        sign(largest + 1),
        Err(Error::TooLarge { limit: 3800, .. })
    ));
}

#[test]
fn derived_keys() {
    let day = UnixDay::at(at(NOW)).unwrap();
    let derived = |purpose| {
        let key = secret().derive(day, purpose);
        assert_eq!((key.day(), key.purpose()), (day, purpose));
        // As if it was sent to another service.
        let key = DerivedKey::from_base64(&key.to_base64(), day, purpose).unwrap();
        Signer::from_derived(KEY_ID, key).unwrap()
    };
    let (tokens, links) = (derived(Purpose::Token), derived(Purpose::Url));
    let grants = [grant(user("123"))];
    let url = url(&format!("images/{ID}/small"));

    assert_eq!(
        tokens.read_token(&grants, HOUR, at(NOW)),
        signer().read_token(&grants, HOUR, at(NOW))
    );
    assert_eq!(
        links.sign_url(&url, HOUR, at(NOW)),
        signer().sign_url(&url, HOUR, at(NOW))
    );

    let wrong = Err(Error::WrongKey);
    assert_eq!(tokens.sign_url(&url, HOUR, at(NOW)), wrong);
    assert_eq!(links.read_token(&grants, HOUR, at(NOW)), wrong);
    assert!(tokens.read_token(&grants, HOUR, at(MIDNIGHT - 1)).is_ok());
    assert_eq!(tokens.read_token(&grants, HOUR, at(MIDNIGHT)), wrong);
    assert_eq!(links.sign_url(&url, HOUR, at(MIDNIGHT)), wrong);
}

// Config

#[test]
fn invalid_issuers() {
    let breakers: [fn(&mut Issuer); 11] = [
        |i| i.keys.clear(),
        |i| i.keys[0].id = "Bad id".into(),
        |i| i.keys.push(i.keys[0].clone()),
        |i| i.max_lifetime.read = Duration::ZERO,
        |i| i.max_lifetime.write = Duration::ZERO,
        |i| i.max_lifetime.delete = Duration::ZERO,
        |i| i.max_lifetime.read_url = Duration::ZERO,
        |i| i.allow[0].tenants = vec!["_default".into()],
        |i| i.allow[0].bucket = "Bad".into(),
        |i| {
            i.allow[0].no_tenant = false;
            i.allow[0].tenants.clear();
        },
        |i| i.allow[0].ops.clear(),
    ];
    for (i, break_it) in breakers.iter().enumerate() {
        let mut issuer = issuer(vec![rule(&ALL_TENANTS, false, &[Op::Read])]);
        break_it(&mut issuer);
        assert!(is_invalid_config(Verifier::new(vec![issuer])), "{i}");
    }

    // Neither of them.
    let err = Verifier::new(vec![issuer(vec![rule(&[], false, &[Op::Read])])]).unwrap_err();
    assert!(err.to_string().contains("`no_tenant: true`"), "{err}");

    // Repeated across issuers, with another secret.
    let mut other = issuer(vec![]);
    other.keys[0].secret = Secret::generate().unwrap();
    let err = Verifier::new(vec![issuer(vec![]), other]).unwrap_err();
    assert!(err.to_string().contains("is repeated"), "{err}");

    // Without rules, an issuer is turned off, but valid.
    let token = signer().read_token(&[grant(user("123"))], HOUR, at(NOW));
    let access = verifier_with(vec![]).read_token(&token.unwrap(), at(NOW));
    assert!(!access.unwrap().allows(&USER));
}

/// The key id is not signed, so a token could be moved to the other key.
#[test]
fn repeated_secrets() {
    let key = |id: &str, secret| IssuerKey {
        id: id.into(),
        secret,
    };
    let new = |first: Vec<IssuerKey>, second: Vec<IssuerKey>| {
        let issuers = [first, second].into_iter().filter(|keys| !keys.is_empty());
        Verifier::new(
            issuers
                .map(|keys| Issuer {
                    keys,
                    ..issuer(vec![])
                })
                .collect(),
        )
    };
    let other = Secret::generate().unwrap();

    for err in [
        new(vec![key("a-1", secret()), key("a-2", secret())], vec![]),
        new(vec![key("a-1", secret())], vec![key("a-2", secret())]),
        new(
            vec![key("b-1", other.clone()), key("a-1", secret())],
            vec![key("a-2", secret())],
        ),
    ] {
        let err = err.unwrap_err();
        assert!(matches!(err, Error::InvalidConfig(_)));
        let text = err.to_string();
        assert!(text.contains("a-1") && text.contains("a-2"), "{text}");
        assert!(!text.contains(SECRET), "{text}");
    }
    assert!(new(vec![key("a-1", secret())], vec![key("a-2", other)]).is_ok());
}

#[test]
fn errors_do_not_quote_misplaced_secrets() {
    let mut swapped = issuer(vec![]);
    swapped.keys.push(IssuerKey {
        id: SECRET.into(),
        secret: Secret::generate().unwrap(),
    });
    let text = Verifier::new(vec![swapped]).unwrap_err().to_string();
    assert!(!text.contains(SECRET), "{text}");
    assert!(text.contains("\"app\"") && text.contains("key 2"), "{text}");

    let text = Signer::new(SECRET, secret()).unwrap_err().to_string();
    assert!(!text.contains(SECRET), "{text}");

    let url = public_url("https://user:password@media.example.com", true);
    let text = Urls::new(&[("my-bucket", &url)]).unwrap_err().to_string();
    assert!(!text.contains("password"), "{text}");
}

#[test]
fn extreme_maximum_lifetime() {
    let mut issuer = issuer(vec![rule(&ALL_TENANTS, true, &[Op::Read])]);
    issuer.max_lifetime.read = Duration::MAX;
    let verifier = Verifier::new(vec![issuer]).unwrap();
    for lifetime in [HOUR, secs(i64::MAX as u64 - NOW)] {
        let token = signer().read_token(&[grant(user("1"))], lifetime, at(NOW));
        // Must not panic. Whether so late a time exists depends on the system.
        let _ = verifier.read_token(&token.unwrap(), at(NOW));
    }
}

#[test]
fn secrets() {
    let secret = Secret::generate().unwrap();
    let again = Secret::from_base64(&secret.to_base64()).unwrap();
    assert_eq!(*secret.to_base64(), *again.to_base64());
    assert_ne!(
        *secret.to_base64(),
        *Secret::generate().unwrap().to_base64()
    );

    for bad in ["", "visible!", "AAEC", &SECRET.repeat(2), &SECRET[1..]] {
        let err = Secret::from_base64(bad).unwrap_err();
        assert!(matches!(err, Error::InvalidConfig(_)));
        assert!(!err.to_string().contains("visible"));
    }
    assert!(is_invalid_config(Signer::new("Bad id", secret)));
}

#[test]
fn debug_hides_secrets() {
    let verifier = verifier();
    let token = signer()
        .read_token(&[grant(user("123"))], HOUR, at(NOW))
        .unwrap();
    // Fills the cache of derived keys.
    verifier.read_token(&token, at(NOW)).unwrap();
    let key = secret().derive(UnixDay::at(at(NOW)).unwrap(), Purpose::Token);

    for text in [
        format!("{:?}", secret()),
        format!("{key:?}"),
        format!("{:?}", signer()),
        format!("{:?}", Signer::from_derived(KEY_ID, key.clone())),
        format!("{verifier:?}"),
        format!("{:?}", issuer(vec![])),
    ] {
        // As a list of numbers, or as base64. 115, 69, 129 starts the token key.
        for hidden in [
            "1, 2, 3",
            "115, 69, 129",
            &SECRET[..8],
            &key.to_base64()[..8],
        ] {
            assert!(!text.contains(hidden), "{text}");
        }
    }
}

// URLs

#[test]
fn parse_and_build_are_inverse() {
    let buckets = [
        ("my-bucket", public_url(HOST, true), BASE),
        // Several can have the same one.
        (
            "same",
            public_url(HOST, true),
            "https://media.example.com/moxyd/same",
        ),
        (
            "root",
            public_url("https://root.example.com", false),
            "https://root.example.com/root",
        ),
        (
            "local",
            public_url("http://localhost:8080/a/media", true),
            "http://localhost:8080/a/media/moxyd/local",
        ),
        (
            "path",
            public_url("http://localhost:8080/a/media", false),
            "http://localhost:8080/a/media/path",
        ),
        // Only a segment of the path is refused.
        (
            "ipv6",
            public_url("http://[::1]:8080", true),
            "http://[::1]:8080/moxyd/ipv6",
        ),
        (
            "host",
            public_url("http://moxyd:8080/moxyd2", true),
            "http://moxyd:8080/moxyd2/moxyd/host",
        ),
    ];
    let pairs: Vec<_> = buckets.iter().map(|(name, url, _)| (*name, url)).collect();
    let urls = Urls::new(&pairs).unwrap();
    let tenants = [
        (None, ""),
        (Some(("public", None)), "/public"),
        (Some(("users", Some("123"))), "/users/123"),
        // Not ambiguous, because URLs are read from the end.
        (Some(("images", None)), "/images"),
        (Some(("files", Some("images"))), "/files/images"),
    ];
    let names = [
        (UrlName::Orig, "_orig"),
        (UrlName::Template, "{variant}"),
        (UrlName::Variant("small".into()), "small"),
        (UrlName::Variant("small.webp".into()), "small.webp"),
    ];

    for (bucket, _, base) in &buckets {
        for (tenant, scope) in tenants {
            for (media, media_text) in [(MediaType::Files, "files"), (MediaType::Images, "images")]
            {
                for (name, name_text) in &names {
                    let object = ObjectId {
                        bucket: (*bucket).into(),
                        tenant: tenant.map(|(name, value)| Tenant {
                            name: name.into(),
                            value: value.map(Into::into),
                        }),
                        media,
                        id: ID.parse().unwrap(),
                    };
                    let text = format!("{base}{scope}/{media_text}/{ID}/{name_text}");
                    let built = urls.build(&object, name.clone());

                    if media == MediaType::Files && *name != UrlName::Orig {
                        assert!(is_invalid_request(built));
                        assert_eq!(urls.parse(&text), Err(Error::NotMoxyd), "{text}");
                        continue;
                    }
                    let built = built.unwrap();
                    assert_eq!(built.as_str(), text);
                    assert_eq!(built.object(), &object);
                    assert_eq!(built.name(), name);
                    assert_eq!(urls.parse(&text).unwrap(), built);
                }
            }
        }
    }
}

#[test]
fn foreign_urls() {
    let rest = format!("users/123/images/{ID}/small");
    for (with_moxyd, moxyd) in [(true, "/moxyd"), (false, "")] {
        let (own, other) = (
            public_url(HOST, with_moxyd),
            public_url("https://b.com", true),
        );
        let urls = Urls::new(&[("my-bucket", &own), ("other", &other)]).unwrap();
        assert!(
            urls.parse(&format!("{HOST}{moxyd}/my-bucket/{rest}"))
                .is_ok()
        );
        assert!(
            urls.parse(&format!("https://b.com/moxyd/other/{rest}"))
                .is_ok()
        );

        for (host, bucket) in [
            ("https://media.example.org", "my-bucket"),
            ("http://media.example.com", "my-bucket"),
            ("https://media.example.com:8443", "my-bucket"),
            ("https://media.example.com:443", "my-bucket"),
            ("https://media.example.com.evil.com", "my-bucket"),
            ("https://user@media.example.com", "my-bucket"),
            ("https://media.example.com@evil.com", "my-bucket"),
            ("https://media.example.com/a", "my-bucket"),
            ("https://MEDIA.example.com", "my-bucket"),
            ("//media.example.com", "my-bucket"),
            ("", "my-bucket"),
            (" https://media.example.com", "my-bucket"),
            ("javascript:https://media.example.com", "my-bucket"),
            (HOST, "my-bucket2"),
            (HOST, "my-bucket/"),
            (HOST, "/my-bucket"),
            (HOST, "unknown"),
            // Each with the `public_url` of the other one.
            (HOST, "other"),
            ("https://b.com", "my-bucket"),
        ] {
            let url = format!("{host}{moxyd}/{bucket}/{rest}");
            assert_eq!(urls.parse(&url), Err(Error::NotMoxyd), "{url}");
        }
        // `/moxyd` is missing, there although it should not be, or longer.
        for moxyd in [
            if with_moxyd { "" } else { "/moxyd" },
            "/moxyd2",
            "/moxyd/moxyd",
        ] {
            let url = format!("{HOST}{moxyd}/my-bucket/{rest}");
            assert_eq!(urls.parse(&url), Err(Error::NotMoxyd), "{url}");
        }
    }
}

#[test]
fn invalid_object_paths() {
    let upper = ID.to_uppercase();
    let simple = ID.replace('-', "");
    for path in [
        "",
        "images",
        &format!("images/{ID}"),
        &format!("images/{ID}/"),
        &format!("images/{ID}/small/"),
        &format!("images/{ID}/small?a=1"),
        &format!("images/{ID}/small?"),
        &format!("images/{ID}/small#a"),
        &format!("images/{ID}/%73mall"),
        &format!("images/{ID}/{{other}}"),
        &format!("images/{ID}/%7Bvariant%7D"),
        &format!("images/{ID}/{{variant}}.webp"),
        &format!("images/{ID}/*"),
        &format!("images/{ID}/_meta"),
        &format!("images/{ID}/Small"),
        &format!("images/{ID}/small."),
        &format!("images/{ID}/small.a.b"),
        &format!("images/{ID}/{}", "a".repeat(201)),
        &format!("images/{ID}/small\n"),
        &format!("videos/{ID}/small"),
        &format!("images/{upper}/small"),
        &format!("images/{simple}/small"),
        &format!("images/{{{ID}}}/small"),
        // Version 4, and the wrong variant.
        "images/01a2a995-da60-4000-8000-000000000001/small",
        "images/01a2a995-da60-7000-c000-000000000001/small",
        &format!("_default/images/{ID}/small"),
        &format!("/images/{ID}/small"),
        &format!("../images/{ID}/small"),
        &format!("users//images/{ID}/small"),
        &format!("users/../images/{ID}/small"),
        &format!("users/%2e%2e/images/{ID}/small"),
        &format!("users/_/images/{ID}/small"),
        &format!("users/1/2/images/{ID}/small"),
        &format!("users/1/../images/{ID}/small"),
        &format!("users\\1/images/{ID}/small"),
    ] {
        let url = format!("{BASE}/{path}");
        assert_eq!(urls().parse(&url), Err(Error::NotMoxyd), "{url}");
    }

    // A signed URL must not be stored by mistake.
    let url = url(&format!("images/{ID}/small"));
    let signed = signer().sign_url(&url, HOUR, at(NOW)).unwrap();
    assert_eq!(urls().parse(&signed), Err(Error::NotMoxyd));
}

#[test]
fn invalid_objects_are_not_built() {
    let valid = url(&format!("users/123/images/{ID}/small"));
    let breakers: [fn(&mut ObjectId); 6] = [
        |o| o.bucket = "Bad".into(),
        |o| o.bucket = "unknown".into(),
        |o| o.tenant.as_mut().unwrap().name = "_default".into(),
        |o| o.tenant.as_mut().unwrap().value = Some("..".into()),
        |o| o.tenant.as_mut().unwrap().value = Some("1/2".into()),
        |o| o.id = moxyd_auth::Uuid::nil(),
    ];
    for (i, break_it) in breakers.iter().enumerate() {
        let mut object = valid.object().clone();
        break_it(&mut object);
        assert!(
            is_invalid_request(urls().build(&object, UrlName::Orig)),
            "{i}"
        );
    }
    for name in ["", "_orig", "{variant}", "*", "a/b", "A", "a?b"] {
        let name = UrlName::Variant(name.into());
        assert!(is_invalid_request(urls().build(valid.object(), name)));
    }
}

/// Otherwise one URL could belong to two buckets.
#[test]
fn overlapping_buckets() {
    let x = "https://x.com";
    let cases = [
        // The first is a path inside of the other one.
        (("a", x, false), ("b", "https://x.com/a", false), true),
        (("a", x, false), ("b", "https://x.com/a/users", false), true),
        (("a", x, false), ("b", "https://x.com/a", true), true),
        // The bucket is called like the segment.
        ((ROOT, x, false), ("b", x, true), true),
        ((ROOT, x, true), ("b", x, true), false),
        ((ROOT, x, false), ("b", x, false), false),
        // Only the start of a name.
        (("a", x, true), ("ab", x, true), false),
        (("a", x, false), ("ab", x, false), false),
        (("a", x, false), ("b", "https://x.com/ab", false), false),
        (("a", x, false), ("b", x, true), false),
        (("a", x, false), ("b", "https://y.com/a", false), false),
        (("a", x, false), ("b", "https://x.com:80/a", false), false),
    ];
    for (one, two, overlap) in cases {
        for (one, two) in [(one, two), (two, one)] {
            let urls = [public_url(one.1, one.2), public_url(two.1, two.2)];
            let result = Urls::new(&[(one.0, &urls[0]), (two.0, &urls[1])]);
            assert_eq!(result.is_err(), overlap, "{one:?} {two:?}");
            if let Err(err) = result {
                let expected = format!("overlap with those of bucket `{}`", one.0);
                assert!(err.to_string().contains(&expected), "{err}");
            }
        }
    }
}

#[test]
fn invalid_public_urls() {
    for base in [
        "",
        "/media",
        "/media/my-bucket",
        "https://media.example.com/moxyd",
        "https://media.example.com/moxyd/a",
        "https://media.example.com/a/moxyd",
        "/",
        "media",
        "//media.example.com",
        "ftp://media.example.com",
        "HTTPS://media.example.com",
        "https://",
        "https:///media",
        "https://media.example.com/",
        "https://media.example.com/media/",
        "https://media.example.com/media?a=1",
        "https://media.example.com?a",
        "https://media.example.com/media#a",
        "https://user:password@media.example.com",
        "https://media.example.com/a//b",
        "https://media.example.com/a/../b",
        "https://media.example.com/%61",
        "https://media.example.com/a b",
    ] {
        for with_moxyd in [true, false] {
            let urls = Urls::new(&[("my-bucket", &public_url(base, with_moxyd))]);
            assert!(is_invalid_config(urls), "{base:?}");
        }
    }
    let (url, other) = (public_url(HOST, true), public_url("https://b.com", true));
    assert!(is_invalid_config(Urls::new(&[("Bad", &url)])));
    assert!(is_invalid_config(Urls::new(&[("a", &url), ("a", &other)])));
}

#[test]
fn expectations() {
    let url = url(&format!("users/123/images/{ID}/{{variant}}"));
    let scope = user("123");
    let any_user = tenant("users", Param::Any);
    let good = Expected {
        bucket: Some("my-bucket"),
        scope: Some(&scope),
        media: Some(MediaType::Images),
        template: Some(true),
    };
    assert_eq!(url.expect(&Expected::default()), Ok(()));
    assert_eq!(url.expect(&good), Ok(()));
    for scope in [&any_user, &Scope::Any] {
        let expected = Expected {
            scope: Some(scope),
            ..good
        };
        assert_eq!(url.expect(&expected), Ok(()));
    }

    let wrong_scopes = [
        user("124"),
        tenant("users", Param::None),
        tenant("public", Param::Exact("123".into())),
        Scope::NoTenant,
    ];
    // Alone, and with all other fields correct.
    for base in [Expected::default(), good] {
        let mismatch = |expected: Expected, field| {
            assert_eq!(url.expect(&expected), Err(Error::Mismatch { field }));
        };
        let bucket = Some("other");
        mismatch(Expected { bucket, ..base }, "bucket");
        for scope in &wrong_scopes {
            let scope = Some(scope);
            mismatch(Expected { scope, ..base }, "scope");
        }
        let media = Some(MediaType::Files);
        mismatch(Expected { media, ..base }, "type");
        let template = Some(false);
        mismatch(Expected { template, ..base }, "form");
    }
}

// Random input

#[test]
fn random_input_never_panics() {
    let mut rng = SmallRng::seed_from_u64(1);
    let (verifier, urls, now) = (verifier(), urls(), at(NOW));
    let token = signer()
        .read_token(&[grant(user("123"))], HOUR, now)
        .unwrap();
    let signed = signer()
        .sign_url(
            &url(&format!("users/123/images/{ID}/{{variant}}")),
            HOUR,
            now,
        )
        .unwrap();

    let valid = object_path(&format!("/my-bucket/images/{ID}/small"));

    for _ in 0..50_000 {
        let len = rng.random_range(0..100);
        let noise: Vec<u8> = (0..len).map(|_| rng.random()).collect();
        // Random bytes, and valid input with random changes.
        let mut token = token.clone().into_bytes();
        let mut url = signed.clone().into_bytes();
        for _ in 0..rng.random_range(1..4) {
            let i = rng.random_range(0..token.len());
            token[i] = rng.random();
            let i = rng.random_range(0..url.len());
            url[i] = rng.random();
        }
        let url = String::from_utf8_lossy(&url);
        let noise_text = String::from_utf8_lossy(&noise);

        for text in [
            String::from_utf8_lossy(&token).to_string(),
            format!("v1.{noise_text}"),
            format!("v1.{KEY_ID}.{NOW}.{}.{noise_text}.AAAA", NOW + 60),
            noise_text.to_string(),
        ] {
            // A random change may leave a byte as it was, so only without panic.
            let _ = verifier.read_token(&text, now);
            let _ = verifier.write_token(&text, now);
            let _ = verifier.delete_token(&text, now);
        }
        let _ = urls.parse(&url);
        let _ = urls.parse(&format!("{BASE}/{noise_text}"));
        let (path, query) = url.split_once('?').unwrap_or((&url, "sig=1"));
        for path in [path, &noise_text] {
            if let Ok(path) = ObjectPath::parse(path) {
                let _ = verifier.signed_url(&path, query, now);
                let _ = verifier.signed_exists(&path.object, query, now);
            }
        }
        let _ = verifier.signed_url(&valid, query, now);
        let _ = verifier.signed_url(&valid, &format!("sig=1&{noise_text}"), now);
    }
}
