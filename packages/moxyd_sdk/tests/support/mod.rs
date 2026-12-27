use moxyd_sdk::{Config, Moxyd, Secret, Settings};

pub const SECRET: &str = "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=";

/// The example of the spec, section 2.
pub fn config() -> Config {
    let spec = include_str!("../../SPEC.md");
    let json = spec.split_once("```json\n").unwrap().1;
    Config::from_json(json.split_once("```").unwrap().0).unwrap()
}

pub fn settings(config: Config) -> Settings {
    Settings {
        config,
        secret: Secret::from_base64(SECRET).unwrap(),
        cookie_domain: None,
        endpoint: None,
    }
}

pub fn moxyd(change: impl FnOnce(&mut Settings)) -> Moxyd {
    let mut settings = settings(config());
    change(&mut settings);
    Moxyd::new(settings).unwrap()
}
