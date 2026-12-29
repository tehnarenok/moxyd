//! Like `memory`, for TIFF. A test of its own, so that they can run at the same
//! time in several processes:
//!
//! ```sh
//! cargo test -p moxyd_image --features internals --test memory_tiff
//! ```

#[path = "../benches/support/mod.rs"]
mod support;

use moxyd_image::{
    OutputFormat,
    internals::{
        FIXED_MEMORY, decoder, encoder,
        tiff::{BYTES, LONG, SHORT, Tiff},
    },
};
use support::{Counting, check, file, measure, picture, scaled, transparent};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn estimates_match_the_real_peak() {
    let mut failures = Vec::new();
    let photo = scaled(&picture(&file("detailed.jpg")), 4000, 3000);
    let size = photo.shape().size();
    let rgb = photo.data();
    let alpha = transparent(&photo);
    let gray: Vec<u8> = rgb.iter().step_by(3).copied().collect();
    let deep: Vec<u8> = rgb.iter().flat_map(|sample| [*sample; 2]).collect();
    let deep = Tiff::new(size, 2, 3, 16, &deep);
    let jpeg = encoder(OutputFormat::Jpeg)
        .encode(&photo, Some(90), 1)
        .unwrap();

    let planes = |samples: usize| {
        let mut tiff = Tiff::rgb(size, rgb).tag(284, SHORT, &[2]);
        tiff.strips = (0..samples)
            .map(|sample| rgb.iter().skip(sample).step_by(3).copied().collect())
            .collect();
        tiff
    };
    let in_jpeg = || {
        let mut tiff = Tiff::rgb(size, rgb)
            .tag(259, SHORT, &[7])
            .tag(262, SHORT, &[6]);
        tiff.strips = vec![jpeg.clone()];
        tiff
    };

    for (name, tiff) in [
        ("one strip", Tiff::rgb(size, rgb)),
        ("many strips", Tiff::rgb(size, rgb).rows_per_strip(1)),
        ("transparent", Tiff::new(size, 2, 4, 8, alpha.data())),
        ("CMYK", Tiff::new(size, 5, 4, 8, alpha.data())),
        ("gray", Tiff::new(size, 1, 1, 8, &gray)),
        ("16 bits, one strip", deep),
        ("one strip for each color", planes(3)),
        ("JPEG", in_jpeg()),
    ] {
        let data = tiff.build();
        let decoder = decoder(&data).unwrap();
        let (header, peak) = measure(|| decoder.header(&data).unwrap());
        assert!(peak < 64 << 10, "{name}: {peak}");
        let (_, peak) = measure(|| decoder.decode(&data, 1).unwrap());
        let estimate = header.memory + FIXED_MEMORY;
        check(&mut failures, name, estimate, peak, true);
    }

    let deep: Vec<u8> = rgb.iter().flat_map(|sample| [*sample; 2]).collect();
    let strips = Tiff::new(size, 2, 3, 16, &deep).rows_per_strip(16).build();
    let decoder = decoder(&strips).unwrap();
    let estimate = decoder.header(&strips).unwrap().memory + FIXED_MEMORY;
    let (_, peak) = measure(|| decoder.decode(&strips, 1).unwrap());
    check(&mut failures, "16 bits, many strips", estimate, peak, true);

    // The size of a profile comes from the file, not from the picture.
    let with_profile = |size: usize| {
        let mut tiff = Tiff::rgb((2, 2), &[9; 12]);
        tiff.tags.push((34675, BYTES, vec![7; size]));
        tiff.build()
    };
    const LIMIT: usize = 16 << 20;
    for (name, size, is_kept) in [
        ("largest profile", LIMIT, true),
        ("too large profile", LIMIT + 1, false),
        ("huge profile", 100 << 20, false),
    ] {
        let data = with_profile(size);
        let estimate = decoder.header(&data).unwrap().memory + FIXED_MEMORY;
        let (decoded, peak) = measure(|| decoder.decode(&data, 1).unwrap());
        assert_eq!(decoded.profile.is_some(), is_kept, "{name}");
        check(&mut failures, name, estimate, peak, true);
        assert!(is_kept || estimate < 2 * FIXED_MEMORY, "{name}: {estimate}");
    }

    // A picture of 1 pixel that says that it has huge tiles.
    let tiles = Tiff::rgb((1, 1), &[0; 3])
        .tag(322, LONG, &[1 << 20])
        .tag(323, LONG, &[1 << 20])
        .build();
    assert!(decoder.header(&tiles).unwrap().memory > 1 << 40);
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
