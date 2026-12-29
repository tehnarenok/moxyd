use std::{fmt, num::NonZeroU32, str::FromStr, thread, time::Duration};

use moxyd_types::units;
use serde::{Deserialize, Deserializer, de};

use crate::{
    error::{Error, Result},
    formats::OutputFormat,
    math::div_round,
    tiles::check_size,
};

/// Largest side that a config may ask for. Every output format can hold it.
pub const MAX_CONFIG_SIDE: u32 = 16383;

/// Limits of the whole process, `image_processing` in the config. Checked by
/// `ImageProcessor::new`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(
    default,
    deny_unknown_fields,
    expecting = "settings such as `max_memory: 1GiB`"
)]
pub struct Limits {
    /// Threads for images, so also how many are processed at once.
    pub max_jobs: usize,
    /// Threads of one image, if nobody else needs them. Half of `max_jobs` when
    /// absent, rounded up.
    #[serde(deserialize_with = "present")]
    pub max_job_threads: Option<usize>,
    /// Estimated memory of these images, in bytes.
    #[serde(deserialize_with = "units::size")]
    pub max_memory: u64,
    /// Estimated memory of one image, so that a large one does not stop all
    /// others. Half of `max_memory` when absent.
    #[serde(deserialize_with = "units::optional_size")]
    pub max_job_memory: Option<u64>,
    /// Images admitted at once, running or waiting.
    pub max_queue: usize,
    /// Longest wait for memory and a thread.
    #[serde(deserialize_with = "units::duration")]
    pub queue_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        let cores = thread::available_parallelism().map_or(1, |cores| cores.get());
        Self {
            max_jobs: (cores - 1).max(1),
            max_job_threads: None,
            max_memory: 1 << 30,
            max_job_memory: None,
            max_queue: 16,
            queue_timeout: Duration::from_secs(30),
        }
    }
}

impl Limits {
    /// The effective limit of one image.
    pub fn job_memory(&self) -> u64 {
        self.max_job_memory.unwrap_or(self.max_memory / 2)
    }

    /// The effective limit of one image, with the thread that it always has.
    pub fn job_threads(&self) -> usize {
        self.max_job_threads.unwrap_or(self.max_jobs.div_ceil(2))
    }
}

/// `null` is an error, like in [`units::optional_size`].
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<usize>, D::Error> {
    usize::deserialize(deserializer).map(Some)
}

/// How one variant is made. Validated when deserialized; one that is built in
/// code is checked by `plan` and `ImageProcessor::process`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(
    remote = "Self",
    default,
    deny_unknown_fields,
    expecting = "settings such as `width: 128`"
)]
pub struct TransformConfig {
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Gives the missing side.
    pub aspect: Option<Aspect>,
    /// `cover` when absent.
    pub fit: Option<Fit>,
    /// `center` when absent.
    pub position: Option<Position>,
    pub background: Background,
    /// `false` when absent.
    pub enlarge: Option<bool>,
    /// Overrides the bucket. The caller resolves it into `Output::quality`;
    /// this crate only validates it.
    pub quality: Quality,
}

impl<'de> Deserialize<'de> for TransformConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The inherent function that `remote = "Self"` generates.
        let config = Self::deserialize(deserializer)?;
        config.validate().map_err(de::Error::custom)?;
        Ok(config)
    }
}

/// What `width`, `height` and `aspect` ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Box { width: u32, height: u32 },
    Width(u32),
    Height(u32),
}

impl TransformConfig {
    pub fn validate(&self) -> Result<()> {
        let sized = self.width.is_some() || self.height.is_some();

        if !sized && self.aspect.is_some() {
            return Err(Error::config("`aspect` needs `width` or `height`"));
        }
        if !sized && self.enlarge.is_some() {
            return Err(Error::config("`enlarge` needs `width` or `height`"));
        }
        if self.width.is_some() && self.height.is_some() && self.aspect.is_some() {
            return Err(Error::config(
                "`width`, `height` and `aspect` cannot be used together",
            ));
        }

        let target = self.target();
        if !matches!(target, Some(Target::Box { .. })) {
            if self.fit.is_some() {
                return Err(Error::config("`fit` needs both sides, or one and `aspect`"));
            }
            if self.position.is_some() {
                return Err(Error::config(
                    "`position` needs both sides, or one and `aspect`",
                ));
            }
        }
        if self.fit == Some(Fit::Inside) && self.position.is_some() {
            return Err(Error::config("`position` has no effect with `fit: inside`"));
        }

        let sides = match target {
            None => vec![],
            Some(Target::Box { width, height }) => vec![width, height],
            Some(Target::Width(side) | Target::Height(side)) => vec![side],
        };
        if let Some(side) = sides
            .into_iter()
            .find(|side| !(1..=MAX_CONFIG_SIDE).contains(side))
        {
            return Err(Error::config(format!(
                "a side must be from 1 to {MAX_CONFIG_SIDE}, not {side}"
            )));
        }

        self.quality.validate()
    }

    /// Whether tiles with this side can be made with these settings: a viewer
    /// shows the whole image, so nothing may be cropped or added.
    pub fn validate_tiles(&self, size: u32) -> Result<()> {
        check_size(size)?;
        for (name, used) in [
            ("aspect", self.aspect.is_some()),
            ("fit", self.fit.is_some()),
            ("position", self.position.is_some()),
            ("enlarge", self.enlarge.is_some()),
        ] {
            if used {
                return Err(Error::config(format!(
                    "`{name}` cannot be used together with `tiles`"
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn target(&self) -> Option<Target> {
        let boxed = |width, height| Some(Target::Box { width, height });
        // A side of 0 stays 0, so that `validate` can report it.
        let other = |side: u32, from: NonZeroU32, to: NonZeroU32| match side {
            0 => 0,
            side => scale(side, to.get(), from.get()),
        };

        match (self.width, self.height, self.aspect) {
            (Some(width), Some(height), _) => boxed(width, height),
            (Some(width), None, Some(aspect)) => {
                boxed(width, other(width, aspect.width, aspect.height))
            }
            (None, Some(height), Some(aspect)) => {
                boxed(other(height, aspect.height, aspect.width), height)
            }
            (Some(width), None, None) => Some(Target::Width(width)),
            (None, Some(height), None) => Some(Target::Height(height)),
            (None, None, _) => None,
        }
    }
}

/// `side` × `numerator` / `denominator`, rounded to the nearest pixel, at
/// least 1.
pub fn scale(side: u32, numerator: u32, denominator: u32) -> u32 {
    let rounded = div_round(
        u64::from(side) * u64::from(numerator),
        u64::from(denominator),
    );
    u32::try_from(rounded).unwrap_or(u32::MAX).max(1)
}

/// Proportions such as `16:9`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Aspect {
    width: NonZeroU32,
    height: NonZeroU32,
}

impl Aspect {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        match (NonZeroU32::new(width), NonZeroU32::new(height)) {
            (Some(width), Some(height)) => Ok(Self { width, height }),
            _ => Err(Error::config("a side of `aspect` must not be 0")),
        }
    }
}

impl FromStr for Aspect {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let sides = text
            .split_once(':')
            .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?)));

        match sides {
            Some((width, height)) => Self::new(width, height),
            None => Err(Error::config(format!(
                "`aspect` must look like \"16:9\", not {text:?}"
            ))),
        }
    }
}

impl<'de> Deserialize<'de> for Aspect {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = Aspect;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a quoted string such as \"16:9\"")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Aspect, E> {
                value.parse().map_err(E::custom)
            }
        }

        deserializer.deserialize_str(Visitor)
    }
}

/// How the image is placed in the box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    /// Fills the box, the excess is cropped.
    #[default]
    Cover,
    /// Fits into the box, the rest is filled with the background.
    Pad,
    /// Fits into the box, the result may be smaller than the box.
    Inside,
}

/// Which part to keep, or where to place the image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Position {
    #[default]
    Center,
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Position {
    /// Share of the free space on the left and on the top, in halves.
    pub(crate) fn halves(self) -> (u8, u8) {
        match self {
            Self::TopLeft => (0, 0),
            Self::Top => (1, 0),
            Self::TopRight => (2, 0),
            Self::Left => (0, 1),
            Self::Center => (1, 1),
            Self::Right => (2, 1),
            Self::BottomLeft => (0, 2),
            Self::Bottom => (1, 2),
            Self::BottomRight => (2, 2),
        }
    }
}

/// Fills the margins of `pad` and replaces transparency in JPEG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Background {
    Color([u8; 3]),
    /// White in JPEG.
    Transparent,
}

impl Background {
    const WHITE: [u8; 3] = [255; 3];

    /// The colour in a format without transparency.
    pub(crate) fn opaque(self) -> [u8; 3] {
        match self {
            Self::Color(color) => color,
            Self::Transparent => Self::WHITE,
        }
    }
}

impl Default for Background {
    fn default() -> Self {
        Self::Color(Self::WHITE)
    }
}

impl FromStr for Background {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        if text == "transparent" {
            return Ok(Self::Transparent);
        }
        text.strip_prefix('#')
            .filter(|hex| hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .map(|color| {
                let [_, color @ ..] = color.to_be_bytes();
                Self::Color(color)
            })
            .ok_or_else(|| {
                Error::config(format!(
                    "`background` must be \"#rrggbb\" or \"transparent\", not {text:?}"
                ))
            })
    }
}

impl<'de> Deserialize<'de> for Background {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(de::Error::custom)
    }
}

/// Quality per output format, from 1 to 100. PNG is lossless and has none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(
    default,
    deny_unknown_fields,
    expecting = "settings such as `jpeg: 80`"
)]
pub struct Quality {
    pub jpeg: Option<u8>,
    pub webp: Option<u8>,
}

impl Quality {
    pub fn get(&self, format: OutputFormat) -> Option<u8> {
        match format {
            OutputFormat::Jpeg => self.jpeg,
            OutputFormat::Webp => self.webp,
            OutputFormat::Png => None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        [self.jpeg, self.webp]
            .into_iter()
            .flatten()
            .try_for_each(check_quality)
    }
}

pub fn check_quality(quality: u8) -> Result<()> {
    match quality {
        1..=100 => Ok(()),
        _ => Err(Error::config(format!(
            "quality must be from 1 to 100, not {quality}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::formats::encoder;

    fn parse(value: Value) -> Result<TransformConfig, String> {
        serde_json::from_value(value).map_err(|err| err.to_string())
    }

    #[test]
    fn deserializes_the_documented_shape() {
        let config = parse(json!({
            "width": 800, "aspect": "16:9", "fit": "cover", "position": "top_left",
            "background": "#0a0B0c", "enlarge": false, "quality": { "webp": 70 }
        }))
        .unwrap();

        assert_eq!(
            config.target(),
            Some(Target::Box {
                width: 800,
                height: 450
            })
        );
        assert_eq!(config.position, Some(Position::TopLeft));
        assert_eq!(config.background, Background::Color([10, 11, 12]));
        assert_eq!(config.quality.get(OutputFormat::Webp), Some(70));
        assert_eq!(parse(json!({})).unwrap(), TransformConfig::default());

        let limits: Limits = serde_json::from_value(json!({
            "max_jobs": 4, "max_job_threads": 3, "max_memory": "1GiB", "max_job_memory": "512MiB",
            "max_queue": 16, "queue_timeout": "30s"
        }))
        .unwrap();
        assert_eq!(
            limits,
            Limits {
                max_jobs: 4,
                max_job_threads: Some(3),
                max_job_memory: Some(512 << 20),
                ..Limits::default()
            }
        );
    }

    #[test]
    fn one_job_gets_half_of_the_memory_by_default() {
        let limits = |value| serde_json::from_value::<Limits>(value).unwrap();

        assert_eq!(Limits::default().job_memory(), 512 << 20);
        let half = limits(json!({ "max_memory": "300MiB" }));
        assert_eq!(half.job_memory(), 150 << 20);
        let own = limits(json!({ "max_memory": "300MiB", "max_job_memory": "200MiB" }));
        assert_eq!(own.job_memory(), 200 << 20);

        // Would look like no limit at all.
        let null = json!({ "max_job_memory": null });
        assert!(serde_json::from_value::<Limits>(null).is_err());
    }

    #[test]
    fn one_job_gets_half_of_the_threads_by_default() {
        let limits = |value| serde_json::from_value::<Limits>(value);

        for (jobs, threads) in [(1, 1), (2, 1), (3, 2), (7, 4), (8, 4)] {
            let limits = limits(json!({ "max_jobs": jobs })).unwrap();
            assert_eq!(limits.job_threads(), threads, "{jobs}");
        }
        let own = limits(json!({ "max_jobs": 8, "max_job_threads": 8 })).unwrap();
        assert_eq!(own.job_threads(), 8);
        assert!(limits(json!({ "max_job_threads": null })).is_err());
    }

    /// Otherwise a valid config would fail on every image. Equal, so that it
    /// also shows when the limit could be raised.
    #[test]
    fn every_format_can_hold_the_largest_side() {
        let sides = OutputFormat::ALL.map(|format| encoder(format).max_side());
        assert_eq!(sides.into_iter().min(), Some(MAX_CONFIG_SIDE));
    }

    #[test]
    fn rejects_invalid_settings() {
        for value in [
            json!({ "aspect": "16:9" }),
            json!({ "enlarge": true }),
            json!({ "enlarge": false }),
            json!({ "width": 1, "height": 1, "aspect": "1:1" }),
            json!({ "fit": "cover" }),
            json!({ "width": 1, "fit": "cover" }),
            json!({ "height": 1, "position": "top" }),
            json!({ "width": 1, "height": 1, "fit": "inside", "position": "top" }),
            json!({ "width": 0 }),
            json!({ "width": 0, "aspect": "1:1" }),
            json!({ "width": 16384 }),
            json!({ "width": 16383, "aspect": "9:16" }),
            json!({ "width": 1, "aspect": "0:1" }),
            json!({ "width": 1, "aspect": "16/9" }),
            json!({ "width": 1, "aspect": 969 }),
            json!({ "background": "white" }),
            json!({ "background": "#fff" }),
            json!({ "background": "#+fffff" }),
            json!({ "quality": { "webp": 0 } }),
            json!({ "quality": { "jpeg": 101 } }),
            json!({ "quality": { "png": 90 } }),
            json!({ "widht": 100 }),
        ] {
            assert!(parse(value.clone()).is_err(), "{value}");
        }
    }

    #[test]
    fn tiles_show_the_whole_image() {
        for value in [
            json!({}),
            json!({ "width": 4000 }),
            json!({ "width": 4000, "height": 3000, "quality": { "webp": 60 } }),
            json!({ "background": "#000000" }),
        ] {
            let config = parse(value.clone()).unwrap();
            assert!(config.validate_tiles(512).is_ok(), "{value}");
            assert!(config.validate_tiles(127).is_err(), "{value}");
        }
        for value in [
            json!({ "width": 800, "aspect": "16:9" }),
            json!({ "width": 800, "height": 800, "fit": "inside" }),
            json!({ "width": 800, "height": 800, "position": "top" }),
            json!({ "width": 800, "enlarge": false }),
        ] {
            let config = parse(value.clone()).unwrap();
            assert!(config.validate_tiles(512).is_err(), "{value}");
        }
    }

    #[test]
    fn extreme_aspects_keep_at_least_one_pixel() {
        let config = parse(json!({ "width": 10, "aspect": "1000:1" })).unwrap();
        assert_eq!(
            config.target(),
            Some(Target::Box {
                width: 10,
                height: 1
            })
        );
    }
}
