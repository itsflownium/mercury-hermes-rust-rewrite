//! Portable software-renderer goldens. Use regional brightness to tolerate
//! differences in system CJK fallback faces and antialiasing between platforms.
use super::*;
use crate::i18n::{Language, activate};

const WIDTH: u32 = 960;
const HEIGHT: u32 = 720;
const LIGHT: [u8; 108] = [
    122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 146, 213, 218, 222, 222, 222,
    222, 222, 221, 146, 122, 122, 153, 236, 242, 244, 244, 244, 244, 244, 240, 154, 122, 122, 153,
    241, 244, 246, 246, 246, 246, 246, 246, 154, 122, 122, 154, 250, 250, 250, 250, 250, 250, 250,
    250, 154, 122, 122, 154, 250, 250, 250, 250, 250, 250, 250, 250, 154, 122, 122, 154, 250, 250,
    250, 250, 250, 250, 250, 250, 154, 122, 122, 146, 219, 222, 222, 222, 222, 222, 221, 217, 146,
    122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122,
];
const DARK: [u8; 108] = [
    122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 102, 48, 42, 38, 38, 38, 38,
    38, 39, 102, 122, 122, 96, 27, 21, 18, 18, 18, 18, 18, 22, 95, 122, 122, 96, 21, 19, 17, 17,
    17, 17, 17, 17, 95, 122, 122, 95, 15, 15, 15, 15, 15, 15, 15, 15, 95, 122, 122, 95, 15, 15, 15,
    15, 15, 15, 15, 15, 95, 122, 122, 95, 15, 15, 15, 15, 15, 15, 15, 15, 95, 122, 122, 102, 41,
    38, 38, 38, 38, 38, 40, 44, 102, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122,
    122,
];

fn capture(app: &Mercury, renderer: &mut iced::Renderer, scale: u32) -> image::GrayImage {
    let scene = widget::container(models::picker(app))
        .center_x(iced::Fill)
        .center_y(iced::Fill)
        .style(|_| widget::container::Style {
            background: Some(iced::Color::from_rgb8(118, 122, 130).into()),
            ..Default::default()
        });
    let pixels = raster(scene.into(), app, renderer, WIDTH, HEIGHT, scale);
    let image = image::RgbaImage::from_raw(WIDTH * scale, HEIGHT * scale, pixels).unwrap();
    image::DynamicImage::ImageRgba8(image).into_luma8()
}

fn check_regions(image: &image::GrayImage, golden: &[u8; 108]) {
    let regions = image::imageops::thumbnail(image, 12, 9);
    let differences: Vec<u8> = regions
        .as_raw()
        .iter()
        .zip(golden)
        .map(|(actual, expected)| actual.abs_diff(*expected))
        .collect();
    assert!(
        differences.iter().all(|v| *v <= 14)
            && differences.iter().map(|v| u32::from(*v)).sum::<u32>() <= 216,
        "model picker regions {:?}, actual {:?}",
        differences,
        regions.as_raw()
    );
}

#[tokio::test]
async fn model_picker_light_dark_chinese_and_double_density() {
    if !crate::interaction_tests::in_isolated_profile() {
        return;
    }
    load_fonts();
    let (mut app, _) = Mercury::new();
    app.onboarding.open = false;
    app.models.query = "example-model".into();
    let mut renderer =
        <iced::Renderer as Headless>::new(appearance::UI_FONT, 16.into(), Some("tiny-skia"))
            .await
            .unwrap();
    for (dark, golden) in [(false, &LIGHT), (true, &DARK)] {
        app.dark = dark;
        activate(Some(Language::English));
        let english = capture(&app, &mut renderer, 1);
        check_regions(&english, golden);
        activate(Some(Language::Simplified));
        assert_eq!(tr("Select a model"), "选择模型");
        let chinese = capture(&app, &mut renderer, 1);
        check_regions(&chinese, golden);
        let changed = english
            .iter()
            .zip(chinese.iter())
            .filter(|(a, b)| a.abs_diff(**b) > 24)
            .count();
        assert!(
            changed > 100,
            "localized labels should change the rendered pixels"
        );
        check_regions(&capture(&app, &mut renderer, 2), golden);
    }
}
