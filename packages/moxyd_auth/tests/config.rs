//! The `serde` feature: issuers as in the root `SPEC.md`, section 2.

use std::time::Duration;

use moxyd_auth::{Error, Issuers, MaxLifetime, Op, Verifier};
use serde_json::{Value, json};

const SECRET: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const OTHER_SECRET: &str = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";

fn config() -> Value {
    json!({
        "backend": {
            "keys": [{ "id": "backend-1", "secret": SECRET }],
            "max_lifetime": { "read": "12h", "read_url": "2d" },
            "allow": [{
                "bucket": "my-bucket",
                "no_tenant": true,
                "tenants": ["users"],
                "any_param": true,
                "ops": ["read", "read_url", "write", "write_many", "delete"]
            }]
        },
        "other": {
            "keys": [{ "id": "other-1", "secret": OTHER_SECRET }],
            "allow": [{ "bucket": "my-bucket", "tenants": ["users"], "ops": ["read"] }]
        }
    })
}

#[test]
fn documented_shape() {
    let mut issuers = serde_json::from_value::<Issuers>(config()).unwrap().0;
    issuers.sort_by(|a, b| a.name.cmp(&b.name));
    let [backend, other] = issuers.as_slice() else {
        panic!("two issuers");
    };

    assert_eq!(backend.name, "backend");
    assert_eq!(backend.keys[0].id, "backend-1");
    assert_eq!(
        backend.max_lifetime,
        MaxLifetime {
            read: Duration::from_secs(12 * 3600),
            read_url: Duration::from_secs(2 * 86_400),
            ..Default::default()
        }
    );
    let rule = &backend.allow[0];
    assert!(rule.no_tenant);
    assert_eq!(rule.tenants, ["users"]);
    assert!(rule.any_param);
    assert_eq!(
        rule.ops,
        [Op::Read, Op::ReadUrl, Op::Write, Op::WriteMany, Op::Delete]
    );

    assert_eq!(other.max_lifetime, MaxLifetime::default());
    assert!(!other.allow[0].any_param);
    assert!(!other.allow[0].no_tenant);

    Verifier::new(issuers).unwrap();
}

/// Each of them can be left out, but not both.
#[test]
fn no_tenant_or_tenants() {
    let check = |rule: Value| {
        let mut config = config();
        config["backend"]["allow"][0] = rule;
        Verifier::new(serde_json::from_value::<Issuers>(config).unwrap().0).map(drop)
    };
    let ops = ["read"];
    assert_eq!(
        check(json!({ "bucket": "b", "no_tenant": true, "ops": ops })),
        Ok(())
    );
    assert_eq!(
        check(json!({ "bucket": "b", "tenants": ["a"], "ops": ops })),
        Ok(())
    );
    for neither in [
        json!({ "bucket": "b", "ops": ops }),
        json!({ "bucket": "b", "no_tenant": false, "tenants": [], "ops": ops }),
        // Has no special meaning.
        json!({ "bucket": "b", "tenants": ["_default"], "ops": ops }),
    ] {
        assert!(matches!(check(neither), Err(Error::InvalidConfig(_))));
    }
}

#[test]
fn unknown_fields_and_values() {
    let breakers: [fn(&mut Value); 11] = [
        |c| c["typo"] = json!(1),
        |c| c["keys"][0]["typo"] = json!(1),
        |c| c["max_lifetime"]["typo"] = json!("1h"),
        |c| c["allow"][0]["typo"] = json!(1),
        |c| c["allow"][0]["ops"] = json!(["list"]),
        |c| c["allow"][0]["ops"] = json!(["readurl"]),
        // The name before there was `read_url`.
        |c| c["max_lifetime"]["url"] = json!("1h"),
        |c| c["max_lifetime"]["read"] = json!("1 week"),
        |c| c["max_lifetime"]["read"] = json!(3600),
        |c| _ = c.as_object_mut().unwrap().remove("allow"),
        |c| c["keys"][0]["secret"] = json!("visible!"),
    ];
    for (i, break_it) in breakers.iter().enumerate() {
        let mut config = config();
        break_it(&mut config["backend"]);
        let err = serde_json::from_value::<Issuers>(config).unwrap_err();
        assert!(!err.to_string().contains("visible"), "{i}: {err}");
    }
}

#[test]
fn repeated_issuer() {
    let issuer = config()["other"].to_string();
    let text = format!(r#"{{ "a": {issuer}, "a": {issuer} }}"#);
    let err = serde_json::from_str::<Issuers>(&text).unwrap_err();
    assert!(err.to_string().contains("repeated"), "{err}");
}

#[test]
fn reserved_tenant_names() {
    let mut config = config();
    config["backend"]["allow"][0]["tenants"] = json!(["_other"]);
    let issuers = serde_json::from_value::<Issuers>(config).unwrap().0;
    assert!(matches!(
        Verifier::new(issuers),
        Err(Error::InvalidConfig(_))
    ));
}
