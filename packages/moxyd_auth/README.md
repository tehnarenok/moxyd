# moxyd_auth

Tokens and signed URLs. A backend makes them, moxyd checks them, and neither has to ask the other: both know the same secret.

It does no I/O. Backends use it through [`moxyd_sdk`](../moxyd_sdk/).

```rust
use std::time::{Duration, SystemTime};
use moxyd_auth::*;

fn main() -> Result<()> {
    let secret = Secret::generate()?;
    let now = SystemTime::now();

    // The backend: this user may read their own files for an hour.
    let user = Scope::Tenant { name: "users".into(), param: Param::Exact("123".into()) };
    let grant = Grant { bucket: "app".into(), scope: user };
    let signer = Signer::new("backend-1", secret.clone())?;
    let token = signer.read_token(&[grant], Duration::from_secs(3600), now)?;

    // moxyd: what this backend may give out at all.
    let rule = Rule {
        bucket: "app".into(),
        no_tenant: false,
        tenants: vec!["users".into()],
        any_param: false,
        ops: vec![Op::Read],
    };
    let verifier = Verifier::new(vec![Issuer {
        name: "backend".into(),
        keys: vec![IssuerKey { id: "backend-1".into(), secret }],
        max_lifetime: MaxLifetime::default(),
        allow: vec![rule],
    }])?;

    let access = verifier.read_token(&token, now)?;
    let files_of = |id| Target {
        bucket: "app",
        tenant: Some(TargetTenant { name: "users", value: Some(id) }),
    };
    assert!(access.allows(&files_of("123")));
    assert!(!access.allows(&files_of("456")));
    Ok(())
}
```

For SDKs in other languages, `testdata/vectors.json` has examples of everything that is signed. The format is in the [root specification](../../SPEC.md#6-authorization).

More: [specification](SPEC.md).
