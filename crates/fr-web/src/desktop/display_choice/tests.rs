//! Dimension-policy units; compressed HEVC validation and native decoder
//! admission are exercised independently by the desktop/WASM integration.
use super::*;
use fr_core::{ids::DisplayGeometryGeneration, limits::ProtocolLimits};

fn display(width: u32, height: u32) -> Display {
    Display {
        handle: 21,
        geometry: DisplayGeometryGeneration::INITIAL,
        x: -1920,
        y: 0,
        pixel_width: width,
        pixel_height: height,
        logical_width: width,
        logical_height: height,
        scale_numerator: 1,
        scale_denominator: 1,
        rotation: 0,
    }
}
fn config(width: u32, height: u32) -> decoder::Configuration<'static> {
    decoder::Configuration {
        coded_width: width,
        coded_height: height,
        crop_width: width,
        crop_height: height,
        fps: 30,
        primaries: 1,
        transfer: 1,
        matrix: 1,
        full_range: false,
        decoded_pictures: 4,
        codec: "hev1.1.6.L60.B0",
        hvcc: &[],
    }
}
fn choice(width: u32, height: u32) -> DisplayChoice {
    DisplayChoice {
        catalog: None,
        selected: Some(display(width, height)),
        queued: true,
    }
}
#[test]
fn limited_picture_requires_the_exact_canonical_full_display_size() {
    let choice = choice(5120, 2880);
    assert!(choice.accepts_picture(config(1920, 1080), Some((1920, 1080))));
    assert!(!choice.accepts_picture(config(1280, 720), Some((1920, 1080))));
    assert!(!choice.accepts_picture(config(5120, 2880), Some((1920, 1080))));
    assert!(!choice.accepts_picture(config(1920, 1082), Some((1920, 1080))));
    assert!(!choice.accepts_picture(config(1920, 1080), None));
    assert!(choice.accepts_picture(config(5120, 2880), None));
}
#[test]
fn native_small_portrait_odd_and_even_rounded_pictures_preserve_the_full_display() {
    for (source, within, expected) in [
        ((320, 240), (1280, 720), (320, 240)),
        ((1365, 767), (1920, 1080), (1365, 767)),
        ((1080, 1920), (1280, 720), (406, 720)),
        ((5120, 2880), (1582, 888), (1582, 888)),
    ] {
        let choice = choice(source.0, source.1);
        assert_eq!(
            choice.selected().unwrap().picture(Some(within)).unwrap(),
            expected
        );
        assert!(choice.accepts_picture(config(expected.0, expected.1), Some(within)));
        assert_eq!(
            (
                choice.selected().unwrap().pixel_width,
                choice.selected().unwrap().pixel_height
            ),
            source
        );
    }
}
#[test]
fn picture_metadata_retains_original_display_geometry_and_queued_selection() {
    let offer = browser::with_scaled_picture(browser::offer(ProtocolLimits::ABSOLUTE)).unwrap();
    let mut desktop = DesktopSession::new(offer.clone(), Some((320, 240)));
    desktop.selected = Some(browser::select_picture(&offer, Some((320, 240))).unwrap());
    desktop.display_choice = choice(640, 480);
    let metadata = desktop.checked_picture(config(320, 240)).unwrap();
    assert_eq!(
        metadata,
        PictureSnapshot {
            display_width: 640,
            display_height: 480,
            width: 320,
            height: 240
        }
    );
    desktop.display_choice.queued = false;
    assert_eq!(
        desktop.checked_picture(config(320, 240)),
        Err(Error::InvalidPicture)
    );
}
