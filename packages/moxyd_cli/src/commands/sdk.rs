use std::io::{Write, stderr};

use moxyd_auth::Verifier;

use super::{check::urls, print, token::choose_key};
use crate::{
    args::ConfigArgs,
    config,
    error::{Error, Result},
};

pub fn sdk(args: &ConfigArgs, issuer: &str, key: Option<&str>, no_env: bool) -> Result<()> {
    let (config, placeholders) = config::read_without_running(&args.config, no_env)?;
    // The constructors check what `Config` does not.
    Verifier::new(config.core.issuers.clone())?;
    urls(&config.proxy)?;

    let issuers = &config.core.issuers;
    let Some(found) = issuers.iter().find(|found| found.name == issuer) else {
        let mut names: Vec<_> = issuers
            .iter()
            .map(|issuer| format!("`{}`", issuer.name))
            .collect();
        names.sort();
        return Err(Error::invalid(match names.is_empty() {
            true => "the config has no `issuers`".into(),
            false => format!("there is no issuer `{issuer}`, only {}", names.join(", ")),
        }));
    };
    if found.allow.is_empty() {
        let reason = format!("the issuer `{issuer}` has no rules in `allow`, so it may do nothing");
        return Err(Error::invalid(reason));
    }
    let (_, key) = choose_key(std::slice::from_ref(found), key)?;

    let sdk = config
        .for_sdk(issuer, &key.id)
        .ok_or_else(|| Error::Failed("the key was not found again".into()))?;
    let json = sdk.to_json();
    let missing = placeholders.find_in(&json);
    if !missing.is_empty() {
        return Err(Error::invalid(format!(
            "the result needs variables that are not set: `{}`",
            missing.join("`, `")
        )));
    }

    print(json.trim_end())?;
    // Without it, everything is there.
    let _ = writeln!(
        stderr(),
        "the SDK also needs the secret of the key `{}`",
        key.id
    );
    Ok(())
}
