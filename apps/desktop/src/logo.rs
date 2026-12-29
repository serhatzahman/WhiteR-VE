//! The emblem and the name of WhiteR VE.
//!
//! The graphics card only mixes four neighbouring pixels, which tears a large picture that is
//! drawn small. So each picture is reduced here, to exactly the pixels that it covers.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use ::image::imageops::{self, FilterType};
use ::image::{Rgba32FImage, RgbaImage};
use iced::widget::{column, image, row, text};
use iced::{Alignment, window};

use crate::app::App;
use crate::theme::{self, Tokens};
use crate::ui::View;

const ICON_SIZE: u32 = 256;

static EMBLEM: LazyLock<Picture> =
    LazyLock::new(|| Picture::new(include_bytes!("../assets/brand/emblem.webp")));
static WORDMARK: LazyLock<Picture> =
    LazyLock::new(|| Picture::new(include_bytes!("../assets/brand/wordmark.webp")));

struct Picture {
    /// Colors are multiplied by their opacity, so that invisible ones do not leak into the edges.
    original: Rgba32FImage,
    /// By height in pixels, and whether it is for a dark page. A display only ever needs a few of
    /// them.
    reduced: Mutex<BTreeMap<(u32, bool), image::Handle>>,
}

impl Picture {
    /// The pictures are part of the program, so that a broken one is only seen while it is made.
    fn new(content: &[u8]) -> Self {
        let mut original = ::image::load_from_memory(content)
            .unwrap_or_default()
            .into_rgba32f();
        for pixel in original.pixels_mut() {
            let [red, green, blue, alpha] = pixel.0;
            pixel.0 = [red * alpha, green * alpha, blue * alpha, alpha];
        }
        Self {
            original,
            reduced: Mutex::default(),
        }
    }

    /// Even, because a centered picture with an odd size lies between two pixels.
    fn width(&self, height: u32) -> u32 {
        let (width, full) = self.original.dimensions();
        let half = f64::from(width) * f64::from(height) / f64::from(full.max(1)) / 2.0;
        (half.round() as u32).max(1) * 2
    }

    fn reduce(&self, height: u32) -> RgbaImage {
        let width = self.width(height);
        let small = imageops::resize(&self.original, width, height, FilterType::Lanczos3);
        let mut result = RgbaImage::new(width, height);
        for (to, from) in result.pixels_mut().zip(small.pixels()) {
            let [red, green, blue, alpha] = from.0;
            let color = |value: f32| (value / alpha.max(f32::EPSILON)).clamp(0.0, 1.0);
            let color = [color(red), color(green), color(blue), alpha.clamp(0.0, 1.0)];
            to.0 = color.map(|value| (value * 255.0).round() as u8);
        }
        result
    }

    /// Draws it with about this height. `density` is the number of pixels per unit of length.
    fn view(&self, height: f32, density: f32, is_dark: bool) -> image::Image {
        let height = ((height * density / 2.0).round() as u32).max(1) * 2;
        let width = self.width(height);
        let mut reduced = self.reduced.lock().unwrap_or_else(PoisonError::into_inner);
        let handle = reduced.entry((height, is_dark)).or_insert_with(|| {
            let mut picture = self.reduce(height);
            if !is_dark {
                darken(&mut picture);
            }
            image::Handle::from_rgba(width, height, picture.into_raw())
        });
        image(handle.clone())
            .width(width as f32 / density)
            .height(height as f32 / density)
    }
}

/// The metal of the logo is made for a dark page.
fn darken(picture: &mut RgbaImage) {
    for pixel in picture.pixels_mut() {
        let [red, green, blue, alpha] = pixel.0;
        let dark = |value: u8| {
            let value = (f32::from(value) * 0.62 - 127.5) * 1.15 + 127.5;
            value.round().clamp(0.0, 255.0) as u8
        };
        pixel.0 = [dark(red), dark(green), dark(blue), alpha];
    }
}

/// Emblem, name, and what it is. `size` is the height of the emblem.
pub fn view(app: &App, size: f32) -> View<'_> {
    view_on(app, app.ui().tokens, size)
}

/// The same on a ground that has other colors than the page.
pub fn view_on(app: &App, tokens: Tokens, size: f32) -> View<'_> {
    let density = app.density();
    // As wide as the name above it.
    let what = text("Virtual Environment")
        .size(size * 0.26)
        .line_height(1.1)
        .font(theme::TEXT)
        .color(tokens.muted);
    let name = WORDMARK.view(size * 0.55, density, tokens.is_dark);
    row![
        EMBLEM.view(size, density, tokens.is_dark),
        column![name, what].spacing(size * 0.05),
    ]
    .spacing(size * 0.2)
    .align_y(Alignment::Center)
    .into()
}

/// How wide it is, for an emblem of this height.
pub fn width(size: f32) -> f32 {
    let of = |picture: &Picture, height: f32| picture.width(1000) as f32 / 1000.0 * height;
    of(&EMBLEM, size) + size * 0.2 + of(&WORDMARK, size * 0.55)
}

/// The emblem in the middle of a square.
pub fn window_icon() -> Option<window::Icon> {
    let emblem = EMBLEM.reduce(ICON_SIZE);
    let mut icon = RgbaImage::new(ICON_SIZE, ICON_SIZE);
    let left = ICON_SIZE.saturating_sub(emblem.width()) / 2;
    imageops::replace(&mut icon, &emblem, i64::from(left), 0);
    window::icon::from_rgba(icon.into_raw(), ICON_SIZE, ICON_SIZE).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_cover_whole_pixels() {
        for picture in [&*EMBLEM, &*WORDMARK] {
            assert!(picture.original.width() > 400);
            for height in [24, 44, 66, 88] {
                let small = picture.reduce(height);
                assert_eq!(small.dimensions(), (picture.width(height), height));
                assert_eq!(small.width() % 2, 0);
                assert!(small.pixels().any(|pixel| pixel.0[3] == 255));
                assert!(small.pixels().any(|pixel| pixel.0[3] == 0));
            }
        }
        assert!(window_icon().is_some());
    }
}
