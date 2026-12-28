//! What one output needs: a list of transforms and an encoder.

use std::borrow::Cow;

use super::Output;
use crate::{
    config::{Fit, Target, check_quality},
    error::{Error, Result},
    formats::{Encoder, ImageInfo, OutputFormat, Parallel, encoder},
    image::{Image, Shape},
    transform::{Fingerprint, Flatten, Pad, Resize, Transform},
};

/// Part of every fingerprint. Raise it whenever a codec or the processing
/// changes the results.
const PIPELINE_VERSION: u32 = 1;

/// Added to every estimate, for buffers that do not depend on the size.
pub const FIXED_MEMORY: u64 = 2 << 20;
/// Added to every result: file headers, and rounding up to whole permits.
const RESULT_OVERHEAD: u64 = 2 << 10;

/// Built from an `Output` alone, without the source.
pub struct Pipeline {
    /// Do not depend on the output format, so several outputs can share the
    /// result.
    shared: Vec<Box<dyn Transform>>,
    flatten: Option<Flatten>,
    encoder: &'static dyn Encoder,
    quality: Option<u8>,
}

impl Pipeline {
    pub fn new(output: &Output) -> Result<Self> {
        output.transform.validate()?;
        match (output.format, output.quality) {
            (OutputFormat::Png, Some(_)) => {
                return Err(Error::config("PNG is lossless and has no quality"));
            }
            (_, Some(quality)) => check_quality(quality)?,
            (_, None) => {}
        }
        Ok(Self::unchecked(output))
    }

    fn unchecked(output: &Output) -> Self {
        let config = &output.transform;
        let fit = config.fit.unwrap_or_default();
        let position = config.position.unwrap_or_default();
        let target = config.target();
        let encoder = encoder(output.format);

        let mut shared: Vec<Box<dyn Transform>> = Vec::new();
        if let Some(target) = target {
            shared.push(Box::new(Resize {
                target,
                fit,
                position,
                enlarge: config.enlarge.unwrap_or(false),
            }));
        }
        if let (Some(Target::Box { width, height }), Fit::Pad) = (target, fit) {
            shared.push(Box::new(Pad {
                width,
                height,
                position,
                background: config.background,
            }));
        }

        Self {
            shared,
            flatten: (!encoder.supports_alpha()).then(|| Flatten(config.background.opaque())),
            encoder,
            quality: output.quality.or(output.format.default_quality()),
        }
    }

    pub fn format(&self) -> OutputFormat {
        self.encoder.format()
    }

    #[cfg(test)]
    pub fn push_shared(&mut self, transform: Box<dyn Transform>) {
        self.shared.push(transform);
    }

    /// Outputs with the same key have the same picture before `encode`.
    pub fn shared_key(&self) -> Fingerprint {
        let mut key = Fingerprint::default();
        for transform in &self.shared {
            transform.fingerprint(&mut key);
        }
        key
    }

    fn fingerprint(&self) -> String {
        let mut out = Fingerprint::default();
        out.number(PIPELINE_VERSION);
        for transform in self.transforms() {
            transform.fingerprint(&mut out);
        }
        out.tag(self.encoder.format().name());
        out.bytes(&[self.quality.unwrap_or(0)]);
        out.finish()
    }

    fn transforms(&self) -> impl Iterator<Item = &dyn Transform> {
        let flatten = self.flatten.iter().map(|flatten| flatten as &dyn Transform);
        self.shared.iter().map(Box::as_ref).chain(flatten)
    }

    fn output(&self, source: Shape) -> Shape {
        self.transforms()
            .fold(source, |shape, transform| transform.output(shape))
    }

    /// Size of the result.
    pub fn plan(&self, source: Shape) -> Result<(u32, u32)> {
        let shape = self.output(source);

        let limit = self.encoder.max_side();
        if shape.width.max(shape.height) > limit {
            return Err(Error::TooLarge(format!(
                "{}x{} pixels do not fit into {:?}, a side can have {limit}",
                shape.width,
                shape.height,
                self.encoder.format(),
            )));
        }
        Ok(shape.size())
    }

    /// Estimated size of the encoded result.
    pub fn result(&self, source: Shape) -> u64 {
        self.encoder.result(self.output(source), self.quality) + RESULT_OVERHEAD
    }

    /// Peak memory without the source itself.
    pub fn memory(&self, source: Shape) -> u64 {
        let mut shape = source;
        // What the last transform made. The source is not counted.
        let mut held = 0;
        let mut peak = 0;

        for transform in &self.shared {
            let output = transform.output(shape);
            if output != shape {
                peak = peak.max(held + output.bytes());
                held = output.bytes();
                shape = output;
            }
        }
        if let Some(flatten) = &self.flatten {
            let output = flatten.output(shape);
            if output != shape {
                // The shared picture stays for the next output.
                held += output.bytes();
                shape = output;
            }
        }
        peak.max(held + self.encoder.memory(shape, self.quality))
    }

    /// The part that outputs with the same key can share. `None` if
    /// `cancelled` says so.
    pub fn transform<'a>(
        &self,
        source: &'a Image,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<Cow<'a, Image>>> {
        let mut image = Cow::Borrowed(source);
        for transform in &self.shared {
            if cancelled() {
                return Ok(None);
            }
            image = transform.apply(image)?;
        }
        Ok(Some(image))
    }

    /// How `encode` can share the work on the result of `transform`.
    pub fn parallel(&self, image: &Image) -> Parallel {
        let shape = image.shape();
        let shape = match &self.flatten {
            Some(flatten) => flatten.output(shape),
            None => shape,
        };
        self.encoder.parallel(shape)
    }

    /// Encodes the result of `transform`.
    pub fn encode(&self, image: &Image, threads: usize) -> Result<Vec<u8>> {
        let mut image = Cow::Borrowed(image);
        if let Some(flatten) = &self.flatten {
            image = flatten.apply(image)?;
        }
        self.encoder.encode(&image, self.quality, threads)
    }
}

/// Peak memory of a whole job, without the source file.
pub fn estimate<'a>(
    source: &ImageInfo,
    pipelines: impl IntoIterator<Item = &'a Pipeline> + Clone,
) -> u64 {
    let shape = shape(source);
    estimate_source(source).max(estimate_decoded(shape.bytes(), shape, pipelines))
}

/// The part that does not depend on the outputs.
pub fn estimate_source(source: &ImageInfo) -> u64 {
    source.decode_memory.saturating_add(FIXED_MEMORY)
}

/// Of the decoded and turned picture.
pub fn shape(source: &ImageInfo) -> Shape {
    Shape::new(source.width, source.height, source.alpha)
}

/// Peak memory from now on, when the source is decoded and holds `held` bytes.
pub fn estimate_decoded<'a>(
    held: u64,
    source: Shape,
    pipelines: impl IntoIterator<Item = &'a Pipeline> + Clone,
) -> u64 {
    let largest = pipelines
        .clone()
        .into_iter()
        .map(|pipeline| pipeline.memory(source))
        .max()
        .unwrap_or(0);
    // They stay in memory until the caller drops them.
    let results: u64 = pipelines
        .into_iter()
        .map(|pipeline| pipeline.result(source))
        .sum();
    held + largest + results + FIXED_MEMORY
}

/// Size of the result, or `TooLarge` if the format cannot hold it. Decodes
/// nothing.
pub fn plan(source: &ImageInfo, output: &Output) -> Result<(u32, u32)> {
    Pipeline::new(output)?.plan(shape(source))
}

/// Changes when the result may change. Used in variant file names.
///
/// Covers only settings with an effect: `800x450` and `800` with `16:9` are
/// the same, and `background` counts only for `pad` and JPEG.
pub fn fingerprint(output: &Output) -> String {
    Pipeline::unchecked(output).fingerprint()
}
