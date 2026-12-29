//! Which format of a variant a request gets.

use std::{collections::HashMap, sync::Arc};

use moxyd_image::{
    ImageInfo, ImageProcessor, Output, OutputFormat, SourceFormat, fingerprint, plan,
};

use moxyd_types::{Tile, UrlVariant};

use crate::{
    config::{Mode, TILES_INFO, Variant},
    error::{Error, Result},
};

/// One output of a variant and the name of its file.
#[derive(Debug, PartialEq, Eq)]
pub struct Candidate {
    pub output: Output,
    /// `<variant>_<fingerprint>.<format>`, or `.tiles` for a file with tiles.
    pub file: String,
}

/// A variant of the config, ready to choose from.
#[derive(Debug)]
pub struct Choices {
    /// Of the variant.
    pub name: String,
    mode: Mode,
    /// Whether it can only be read tile by tile.
    has_tiles: bool,
    /// Has every source format, and no list is empty.
    outputs: HashMap<SourceFormat, Vec<Arc<Candidate>>>,
}

impl Choices {
    pub fn new(name: &str, variant: &Variant) -> Result<Self> {
        let fail = |reason: &str| Error::InvalidConfig(format!("variant {name:?}: {reason}"));

        let mut outputs = HashMap::new();
        for source in SourceFormat::ALL {
            let list = variant
                .outputs
                .get(&source)
                .filter(|list| !list.is_empty())
                .ok_or_else(|| fail("a source format has no outputs"))?;
            let list = list
                .iter()
                .map(|output| {
                    // Checks the settings. Every format can hold one pixel.
                    let pixel = ImageInfo {
                        format: source,
                        width: 1,
                        height: 1,
                        alpha: false,
                        decode_memory: 0,
                    };
                    plan(&pixel, output).map_err(|err| match err {
                        moxyd_image::Error::InvalidConfig(reason) => fail(&reason),
                        err => fail(&err.to_string()),
                    })?;
                    let extension = match output.tiles {
                        Some(_) => "tiles",
                        None => output.format.name(),
                    };
                    Ok(Arc::new(Candidate {
                        file: format!("{name}_{}.{extension}", fingerprint(output)),
                        output: output.clone(),
                    }))
                })
                .collect::<Result<_>>()?;
            outputs.insert(source, list);
        }
        let mut tiles = variant
            .outputs
            .values()
            .flatten()
            .map(|output| output.tiles);
        let first = tiles.next().flatten();
        if tiles.any(|tiles| tiles != first) {
            return Err(fail("`tiles` must be the same for all formats"));
        }
        Ok(Self {
            name: name.into(),
            mode: variant.mode,
            has_tiles: first.is_some(),
            outputs,
        })
    }

    /// The variant whose tiles `zoom.json` describes.
    pub fn described_by(name: &str, variants: &HashMap<String, Arc<Self>>) -> Option<Arc<Self>> {
        let UrlVariant { name, tile, format } = UrlVariant::parse(name)?;
        let choices = variants.get(name)?;
        let is_info = choices.has_tiles && tile.is_none() && format == Some(TILES_INFO);
        is_info.then(|| choices.clone())
    }

    fn of(&self, source: SourceFormat) -> &[Arc<Candidate>] {
        self.outputs.get(&source).map_or(&[], Vec::as_slice)
    }

    /// What this image can become, in order of preference. A format that does not
    /// fit is left out, so nobody is promised one that can never be made.
    pub fn for_image(&self, source: &ImageInfo, processor: &ImageProcessor) -> Vec<Arc<Candidate>> {
        self.of(source.format)
            .iter()
            .filter(|candidate| processor.fits(source, &candidate.output))
            .cloned()
            .collect()
    }

    /// What is made at the upload.
    pub fn at_upload(&self, source: &ImageInfo, processor: &ImageProcessor) -> Vec<Arc<Candidate>> {
        let mut candidates = self.for_image(source, processor);
        candidates.truncate(match self.mode {
            Mode::Sync => usize::MAX,
            Mode::DefaultSync => 1,
            Mode::Lazy => 0,
        });
        candidates
    }
}

/// What a request asks for.
#[derive(Clone, Debug)]
pub struct Wanted {
    pub choices: Arc<Choices>,
    /// Exactly if the variant has tiles.
    pub tile: Option<Tile>,
    explicit: Option<OutputFormat>,
    accepted: Vec<OutputFormat>,
}

impl Wanted {
    /// `name` is `small`, `small.webp` or `zoom@0_0_0.webp`. `None` if the config
    /// has no such variant, or never makes this format of it. A file with tiles
    /// is never read as a whole.
    pub fn new(
        name: &str,
        variants: &HashMap<String, Arc<Choices>>,
        accepted: &[OutputFormat],
    ) -> Option<Self> {
        let UrlVariant { name, tile, format } = UrlVariant::parse(name)?;
        let explicit = match format {
            Some(format) => Some(parse_format(format)?),
            None => None,
        };
        let choices = variants.get(name)?;
        if choices.has_tiles != tile.is_some() {
            return None;
        }
        let wanted = Self {
            choices: choices.clone(),
            tile,
            explicit,
            accepted: accepted.into(),
        };
        let exists = |source| wanted.pick(wanted.choices.of(source)).is_some();
        SourceFormat::ALL.into_iter().any(exists).then_some(wanted)
    }

    /// The result, if it is the same for every source format.
    pub fn known(&self) -> Option<Arc<Candidate>> {
        // A source that never becomes an explicit format does not matter: there
        // is only one thing that could be returned.
        let mut picks = SourceFormat::ALL
            .into_iter()
            .filter_map(|source| self.pick(self.choices.of(source)));
        let first = picks.next()?;
        picks.all(|pick| pick == first).then_some(first)
    }

    pub fn choose(&self, source: &ImageInfo, processor: &ImageProcessor) -> Option<Arc<Candidate>> {
        self.pick(&self.choices.for_image(source, processor))
    }

    /// The first one that the client accepts, otherwise the last one.
    fn pick(&self, candidates: &[Arc<Candidate>]) -> Option<Arc<Candidate>> {
        let find = |formats: &[OutputFormat]| {
            candidates
                .iter()
                .find(|candidate| formats.contains(&candidate.output.format))
        };
        match self.explicit {
            Some(format) => find(&[format]),
            None => find(&self.accepted).or(candidates.last()),
        }
        .cloned()
    }
}

fn parse_format(name: &str) -> Option<OutputFormat> {
    OutputFormat::ALL
        .into_iter()
        .find(|format| format.name() == name)
}

#[cfg(test)]
mod tests {
    use OutputFormat::{Jpeg, Png, Webp};
    use moxyd_image::{Limits, TransformConfig};

    use super::*;

    fn variants(
        mode: Mode,
        png: &[OutputFormat],
        others: &[OutputFormat],
    ) -> HashMap<String, Arc<Choices>> {
        let output = |&format| Output {
            transform: TransformConfig::default(),
            format,
            quality: None,
            tiles: None,
        };
        let outputs = SourceFormat::ALL.map(|source| {
            let list = match source {
                SourceFormat::Png => png,
                _ => others,
            };
            (source, list.iter().map(output).collect())
        });
        let variant = Variant {
            mode,
            outputs: outputs.into(),
        };
        let choices = Choices::new("small", &variant).unwrap();
        HashMap::from([("small".into(), Arc::new(choices))])
    }

    fn image(format: SourceFormat, width: u32) -> ImageInfo {
        ImageInfo {
            format,
            width,
            height: 10,
            alpha: false,
            decode_memory: 0,
        }
    }

    fn processor() -> ImageProcessor {
        ImageProcessor::new(Limits::default()).unwrap()
    }

    #[test]
    fn formats_by_source_and_accept() {
        use SourceFormat as Source;
        let variants = variants(Mode::Lazy, &[Webp, Png], &[Webp, Jpeg]);
        let processor = processor();

        // Name, accepted, for PNG, for JPEG, for a PNG and a JPEG that are too
        // wide for WebP.
        for (name, accepted, png, jpeg, wide_png, wide_jpeg) in [
            (
                "small",
                &[][..],
                Some(Png),
                Some(Jpeg),
                Some(Png),
                Some(Jpeg),
            ),
            (
                "small",
                &[Webp],
                Some(Webp),
                Some(Webp),
                Some(Png),
                Some(Jpeg),
            ),
            (
                "small",
                &[Jpeg, Png, Webp],
                Some(Webp),
                Some(Webp),
                Some(Png),
                Some(Jpeg),
            ),
            (
                "small",
                &[Jpeg],
                Some(Png),
                Some(Jpeg),
                Some(Png),
                Some(Jpeg),
            ),
            ("small.webp", &[], Some(Webp), Some(Webp), None, None),
            ("small.webp", &[Jpeg], Some(Webp), Some(Webp), None, None),
            ("small.png", &[Webp], Some(Png), None, Some(Png), None),
            ("small.jpeg", &[], None, Some(Jpeg), None, Some(Jpeg)),
        ] {
            let wanted = Wanted::new(name, &variants, accepted).unwrap();
            let choose = |format, width| {
                let chosen = wanted.choose(&image(format, width), &processor);
                chosen.map(|candidate| candidate.output.format)
            };
            let context = format!("{name} {accepted:?}");
            assert_eq!(choose(Source::Png, 16383), png, "{context}");
            assert_eq!(choose(Source::Jpeg, 16383), jpeg, "{context}");
            assert_eq!(choose(Source::Heic, 16383), jpeg, "{context}");
            assert_eq!(choose(Source::Png, 16384), wide_png, "{context}");
            assert_eq!(choose(Source::Jpeg, 16384), wide_jpeg, "{context}");

            // Unknown exactly when both sources have a result, but another one.
            let known = wanted.known().map(|candidate| candidate.output.format);
            let expected = match (png, jpeg) {
                (Some(png), Some(jpeg)) => (png == jpeg).then_some(png),
                (one, other) => one.or(other),
            };
            assert_eq!(known, expected, "{context}");
        }

        for name in ["other", "small.gif", "small.jpg", "small.", "Small"] {
            assert!(Wanted::new(name, &variants, &[]).is_none(), "{name}");
        }
    }

    #[test]
    fn a_format_that_is_never_made() {
        let variants = variants(Mode::Lazy, &[Webp], &[Webp]);
        assert!(Wanted::new("small.png", &variants, &[]).is_none());
        let wanted = Wanted::new("small", &variants, &[]).unwrap();
        assert!(wanted.known().is_some());
        // Nothing else to fall back to.
        let wide = image(SourceFormat::Png, 16384);
        assert_eq!(wanted.choose(&wide, &processor()), None);
    }

    #[test]
    fn made_at_the_upload() {
        let processor = processor();
        for (mode, small, wide) in [
            (Mode::Sync, &[Webp, Png][..], &[Png][..]),
            (Mode::DefaultSync, &[Webp], &[Png]),
            (Mode::Lazy, &[], &[]),
        ] {
            let choices = &variants(mode, &[Webp, Png], &[Jpeg])["small"];
            for (width, expected) in [(100, small), (16384, wide)] {
                let made = choices.at_upload(&image(SourceFormat::Png, width), &processor);
                let formats: Vec<_> = made.iter().map(|made| made.output.format).collect();
                assert_eq!(formats, expected, "{mode:?} {width}");
            }
        }
    }

    #[test]
    fn invalid_variants() {
        let valid = Output {
            transform: TransformConfig::default(),
            format: Png,
            quality: None,
            tiles: None,
        };
        let all = |outputs: Vec<Output>| Variant {
            mode: Mode::Lazy,
            outputs: SourceFormat::ALL
                .map(|format| (format, outputs.clone()))
                .into(),
        };
        assert!(Choices::new("a", &all(vec![valid.clone()])).is_ok());

        let mut missing = all(vec![valid.clone()]);
        missing.outputs.remove(&SourceFormat::Gif);
        let quality = Output {
            quality: Some(80),
            ..valid.clone()
        };
        for variant in [all(vec![]), missing, all(vec![quality])] {
            let result = Choices::new("a", &variant);
            assert!(matches!(result, Err(Error::InvalidConfig(_))));
        }

        let tiled = Output {
            tiles: Some(512),
            ..valid.clone()
        };
        assert!(Choices::new("a", &all(vec![tiled.clone()])).is_ok());
        let too_small = Output {
            tiles: Some(100),
            ..valid.clone()
        };
        for outputs in [vec![valid, tiled], vec![too_small]] {
            let result = Choices::new("a", &all(outputs));
            assert!(matches!(result, Err(Error::InvalidConfig(_))));
        }
    }

    #[test]
    fn names_of_tiles() {
        let mut variants = variants(Mode::Lazy, &[Webp, Png], &[Webp]);
        let output = |format| Output {
            transform: TransformConfig::default(),
            format,
            quality: None,
            tiles: Some(512),
        };
        let zoom = Variant {
            mode: Mode::Lazy,
            outputs: SourceFormat::ALL
                .map(|source| (source, vec![output(Webp), output(Png)]))
                .into(),
        };
        let zoom = Choices::new("zoom", &zoom).unwrap();
        variants.insert("zoom".into(), Arc::new(zoom));

        for name in ["zoom@0_0_0", "zoom@3_1_2.png", "small", "small.png"] {
            assert!(Wanted::new(name, &variants, &[]).is_some(), "{name}");
        }
        for name in [
            "zoom",
            "zoom.webp",
            "zoom.json",
            "zoom.tiles",
            "zoom@0_0_0.jpeg",
            "zoom@0_0_0.json",
            "zoom@01_0_0",
            "small@0_0_0",
            "small.json",
        ] {
            assert!(Wanted::new(name, &variants, &[]).is_none(), "{name}");
        }
        for (name, expected) in [
            ("zoom.json", true),
            ("zoom", false),
            ("zoom.webp", false),
            ("zoom@0_0_0.json", false),
            ("small.json", false),
            ("other.json", false),
        ] {
            let choices = Choices::described_by(name, &variants);
            assert_eq!(choices.is_some(), expected, "{name}");
        }
        let file = &Wanted::new("zoom@0_0_0", &variants, &[]).unwrap().known();
        let file = &file.as_ref().unwrap().file;
        assert!(
            file.starts_with("zoom_") && file.ends_with(".tiles"),
            "{file}"
        );
    }
}
