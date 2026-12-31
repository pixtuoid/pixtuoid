//! Render ONE deterministic frame of the live-office hero to a PNG — the site
//! backdrop's poster and the VIBING-playground poster. It renders the ACTUAL
//! wasm hero (same `Office`, same layout, same looped script).
//!
//! Determinism: a FIXED `--t0-ms` (or `--hour`, which maps onto a FIXED
//! reference calendar date rather than "now") plus a fixed `--advance-ms` give
//! the same bytes every run. Run under TZ=UTC, which `scripts/gen-media.py`
//! pins process-wide.
//!
//! Driven by the `wasm-still` job kind in `scripts/media.json`; not part of the
//! shipped wasm artifact (an example, native-only).

use std::process::ExitCode;

use pixtuoid_scene::sky::Weather;
use pixtuoid_web::Office;

const USAGE: &str = "usage: hero_still <out.png> --seed N --advance-ms MS [--width W] \
[--height H] (--t0-ms EPOCH_MS | --hour 0-23) [--weather NAME] \
(<out.png> and the flags may appear in any order)";

// Each takes one value token — skipped in pairs so the lone positional
// (<out.png>) may appear first or last interchangeably.
const FLAGS_WITH_VALUE: &[&str] = &[
    "--width",
    "--height",
    "--t0-ms",
    "--advance-ms",
    "--hour",
    "--weather",
    "--seed",
];

fn positional_out(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if FLAGS_WITH_VALUE.contains(&a) {
            i += 2;
        } else if !a.starts_with("--") {
            return Some(a);
        } else {
            i += 1;
        }
    }
    None
}

// A 16:9 office at the height the live canvas's `Office::fit` aims for; the PNG is `Office::scale` times it.
const DEFAULT_HEIGHT: u32 = pixtuoid_web::FRAMING_UNITS_H;
const DEFAULT_WIDTH: u32 = DEFAULT_HEIGHT * 16 / 9;
// Arbitrary but FIXED — never "today": only the hour-of-day drives the sky, and
// pinning the date keeps an `--hour` render byte-identical across machines.
const T0_REFERENCE_DAY: jiff::civil::Date = jiff::civil::date(2024, 6, 1);

fn arg<T: std::str::FromStr>(args: &[String], name: &str) -> Option<T> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

/// `hour` (0-23) → epoch millis on the fixed reference date, at `:00:00` UTC.
/// The office's sky decodes `t0_ms` via `TimeZone::system()`, so this only lands on
/// the same hour because the gen pipeline pins the process to `TZ=UTC`.
fn hour_to_t0_ms(hour: u32) -> Option<f64> {
    let time = jiff::civil::Time::new(i8::try_from(hour).ok()?, 0, 0, 0).ok()?;
    let ts = T0_REFERENCE_DAY
        .to_datetime(time)
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .ok()?;
    Some(ts.timestamp().as_millisecond() as f64)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(out) = positional_out(&args) else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let width: u32 = arg(&args, "--width").unwrap_or(DEFAULT_WIDTH);
    let height: u32 = arg(&args, "--height").unwrap_or(DEFAULT_HEIGHT);
    // No defaults: each poster's job names the live canvas it stands in for and
    // its capture instant, which the neon roll guard reads from the manifest.
    let (Some(seed), Some(advance_ms)) = (
        arg::<u32>(&args, "--seed"),
        arg::<u64>(&args, "--advance-ms"),
    ) else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let weather: Option<String> = arg(&args, "--weather");
    let names = Weather::ALL.map(|w| w.name());
    if let Some(name) = weather.as_deref().filter(|name| !names.contains(name)) {
        eprintln!("--weather must be one of {}, got {name}", names.join(", "));
        return ExitCode::FAILURE;
    }

    let t0_ms: f64 = match (arg::<u64>(&args, "--t0-ms"), arg::<u32>(&args, "--hour")) {
        (Some(t0), _) => t0 as f64,
        (None, Some(hour)) => match hour_to_t0_ms(hour) {
            Some(t0) => t0,
            None => {
                eprintln!("--hour must be 0-23, got {hour}");
                return ExitCode::FAILURE;
            }
        },
        (None, None) => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };

    let office = match Office::still(seed, weather, t0_ms, advance_ms as f64, width, height) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("bundled sprite pack failed to parse (build bug): {e:#}");
            return ExitCode::FAILURE;
        }
    };

    let px = office.frame().to_vec();
    let (width, height) = office.frame_size(width, height);
    let (width, height) = (u32::from(width), u32::from(height));
    let Some(img) = image::RgbaImage::from_raw(width, height, px) else {
        eprintln!("frame length didn't match {width}x{height}*4");
        return ExitCode::FAILURE;
    };
    // A poster's bytes are load time: the frame is opaque (RGB), and its flat
    // pixel-art runs deflate best unfiltered, against the Paeth that
    // https://www.w3.org/TR/png-3/#12Filter-selection expects for truecolor.
    let rgb = image::DynamicImage::ImageRgba8(img).into_rgb8();
    let written = std::fs::File::create(out)
        .map_err(image::ImageError::IoError)
        .and_then(|f| {
            rgb.write_with_encoder(image::codecs::png::PngEncoder::new_with_quality(
                std::io::BufWriter::new(f),
                image::codecs::png::CompressionType::Best,
                image::codecs::png::FilterType::NoFilter,
            ))
        });
    if let Err(e) = written {
        eprintln!("write {out}: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
