//! The libraries that KinoChest builds with: where they come from, and what KinoChest relies on in
//! those that read and write its files.
use sha2::{Digest, Sha256};
use std::fs;
use toml::Table;

fn read(path: &str) -> Table {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .parse()
        .unwrap()
}

#[test]
fn cargo_downloads_every_library_in_its_locked_version() {
    let manifest = read("Cargo.toml");
    assert!(!manifest.contains_key("patch") && !manifest.contains_key("replace"));
    let lock = read("Cargo.lock");
    for package in lock["package"].as_array().unwrap() {
        let name = package["name"].as_str().unwrap();
        let source = package.get("source").and_then(|v| v.as_str());
        if name == "kinochest" {
            assert_eq!(source, None);
            continue;
        }
        assert_eq!(
            source,
            Some("registry+https://github.com/rust-lang/crates.io-index"),
            "{name}"
        );
        assert_eq!(package["checksum"].as_str().unwrap().len(), 64, "{name}");
    }
}

/// `.github/workflows/check-duplicates.ps1` checks that the program's own libraries have a text.
#[test]
fn the_notices_list_the_libraries_of_all_three_lockfiles() {
    use std::collections::BTreeMap;
    let mut wanted = BTreeMap::new();
    for lock in [
        "Cargo.lock",
        "installer/engine/Cargo.lock",
        "uninstaller/engine/Cargo.lock",
    ] {
        for package in read(lock)["package"].as_array().unwrap() {
            if package.get("source").is_some() {
                let of = |key: &str| package[key].as_str().unwrap();
                wanted.insert(format!("{} {}", of("name"), of("version")), lock);
            }
        }
    }
    let notices = fs::read_to_string("THIRD-PARTY-NOTICES.txt").unwrap();
    let (_, notices) = notices.split_once("\nPackage inventory\n").unwrap();
    let (inventory, texts) = notices.split_once("\nNotices and licence texts\n").unwrap();
    // The texts are numbered in their order.
    let mut count = 0;
    for line in texts.lines() {
        if line == format!("[{}]", count + 1) {
            count += 1;
        }
    }
    let mut listed = 0;
    for row in inventory.lines().filter(|row| !row.is_empty()) {
        let mut parts = row.split("   ");
        let library = parts.next().unwrap();
        assert!(wanted.contains_key(library), "{library} is in no lockfile");
        assert!(!parts.next().unwrap().is_empty(), "{library}");
        if let Some(numbers) = parts.next() {
            let numbers = numbers.trim_matches(['[', ']']);
            for number in numbers.split(", ") {
                let number: usize = number.parse().unwrap();
                assert!((1..=count).contains(&number), "{library}: [{number}]");
            }
        }
        listed += 1;
        assert_eq!(parts.next(), None, "{library}");
    }
    assert_eq!(listed, wanted.len(), "a library is missing or listed twice");
}

#[test]
fn axon_and_slint_are_pinned_in_the_manifest_and_the_lockfile() {
    let manifest = read("Cargo.toml");
    let lock = read("Cargo.lock");
    for (table, name, version) in [
        ("dependencies", "serde_axon", "1.2.0"),
        ("dependencies", "slint", "1.19.1"),
        ("build-dependencies", "slint-build", "1.19.1"),
    ] {
        let wanted = &manifest[table][name];
        let wanted = wanted.get("version").unwrap_or(wanted);
        assert_eq!(wanted.as_str(), Some(format!("={version}").as_str()));
        let locked: Vec<_> = lock["package"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["name"].as_str() == Some(name))
            .map(|p| p["version"].as_str().unwrap())
            .collect();
        assert_eq!(locked, [version], "{name}");
    }
}

#[test]
fn axon_content_identifiers_match_the_canonical_digest() {
    use serde_axon::{cid, parse_cid, value::Value, verify_cid, writer};
    let value = Value::String("KinoChest".into());
    let encoded = writer::to_string_canonical(&value).unwrap();
    let identifier = cid(&value).unwrap();
    assert_eq!(
        parse_cid(&identifier).unwrap().as_slice(),
        &Sha256::digest(encoded.as_bytes())[..]
    );
    assert!(verify_cid(&identifier, &value));
    assert!(!verify_cid(
        &identifier,
        &Value::String("KinoChest!".into())
    ));
}

#[test]
fn png_posters_survive_every_compression() {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};

    let pixels = image::RgbaImage::from_fn(89, 131, |x, y| {
        image::Rgba([x as u8, y as u8, (x + y) as u8, (x ^ y) as u8])
    });
    for mode in [
        CompressionType::Fast,
        CompressionType::Default,
        CompressionType::Best,
    ] {
        let mut bytes = Vec::new();
        PngEncoder::new_with_quality(&mut bytes, mode, FilterType::Adaptive)
            .write_image(
                pixels.as_raw(),
                pixels.width(),
                pixels.height(),
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(decoded.as_raw(), pixels.as_raw());
        assert!(
            image::load_from_memory_with_format(&bytes[..bytes.len() / 2], image::ImageFormat::Png)
                .is_err()
        );
    }
}

#[test]
fn colour_transforms_keep_srgb_edges_and_alpha_in_a_poster_round_trip() {
    use image::{ColorType, DynamicImage, Rgba, RgbaImage, metadata::Cicp};
    let original = RgbaImage::from_fn(37, 29, |x, y| {
        Rgba([
            (25 + x * 5) as u8,
            (40 + y * 6) as u8,
            (50 + (x + y) * 2) as u8,
            (x * 7) as u8,
        ])
    });
    let mut poster = DynamicImage::ImageRgba8(original.clone());
    poster
        .convert_color_space(Cicp::DISPLAY_P3, Default::default(), ColorType::Rgba16)
        .unwrap();
    assert_eq!(poster.color_space(), Cicp::DISPLAY_P3);
    poster
        .convert_color_space(Cicp::SRGB, Default::default(), ColorType::Rgba8)
        .unwrap();
    let output = poster.as_rgba8().unwrap();
    assert_eq!(output.dimensions(), original.dimensions());
    for (before, after) in original.pixels().zip(output.pixels()) {
        assert_eq!(before[3], after[3]);
        assert!(
            (0..3).all(|i| before[i].abs_diff(after[i]) <= 2),
            "{before:?} -> {after:?}"
        );
    }
}
