//! Color tokens of the design system: black, white, and seven accents that are drawn as metal.

use std::f32::consts::{FRAC_PI_2, PI};

use iced::gradient::Linear;
use iced::theme::Palette;
use iced::{Background, Color, Font, Theme, font};
use whiter_core::{AccentColor, ThemeMode};

pub const TEXT: Font = weight(font::Weight::Normal);
/// Names of controls and of the things in a list.
pub const MEDIUM: Font = weight(font::Weight::Semibold);
/// The digits of the font files have one width, so that numbers do not move while they change.
pub const STRONG: Font = weight(font::Weight::Bold);
/// What a page says first, and the numbers that it is about.
pub const HEAVY: Font = weight(font::Weight::ExtraBold);
/// For what is copied or typed: keys and commands.
pub const MONO: Font = Font::with_name("JetBrains Mono");
/// What programs in a terminal want to stand out.
pub const MONO_BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..MONO
};

/// For what stands back: heads of tables, tags, and the blocks of a memory map.
pub const NARROW: Font = weight(font::Weight::Medium);
pub const NARROW_STRONG: Font = weight(font::Weight::Bold);

pub const FONTS: [&[u8]; 7] = [
    include_bytes!("../assets/fonts/Figtree-Regular.ttf"),
    include_bytes!("../assets/fonts/Figtree-Medium.ttf"),
    include_bytes!("../assets/fonts/Figtree-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Figtree-Bold.ttf"),
    include_bytes!("../assets/fonts/Figtree-ExtraBold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf"),
];

pub const ACCENTS: [AccentColor; 7] = [
    AccentColor::Platinum,
    AccentColor::Silver,
    AccentColor::IceBlue,
    AccentColor::Emerald,
    AccentColor::Violet,
    AccentColor::Amber,
    AccentColor::Crimson,
];

const fn weight(weight: font::Weight) -> Font {
    Font {
        weight,
        ..Font::with_name("Figtree")
    }
}

/// From here on, a load is shown as a warning.
const HIGH: f32 = 0.85;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tokens {
    pub is_dark: bool,
    pub canvas: Color,
    /// Cards.
    pub surface: Color,
    /// What is below the pointer.
    pub elevated: Color,
    /// What is selected or pressed.
    pub pressed: Color,
    pub border: Color,
    /// Between the lines of one list.
    pub hairline: Color,
    /// Around what can be filled in.
    pub platinum: Color,
    /// Behind a bar.
    pub track: Color,
    pub button: Color,
    pub button_hot: Color,
    pub button_line: Color,
    /// Menus and everything else that lies on top.
    pub float: Color,
    pub float_line: Color,
    /// The chosen one of several choices, and the square behind a symbol.
    pub segment: Color,
    pub text: Color,
    pub secondary: Color,
    pub muted: Color,
    /// The parts of a memory map that workloads use, and the words on them.
    pub metal: Color,
    pub on_metal: Color,
    /// The part that the host itself uses.
    pub metal_rest: Color,
    pub on_metal_rest: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    /// What a graph measures. All graphs draw with the accent, and their names tell them apart.
    pub cpu: Color,
    pub memory: Color,
    pub disk: Color,
    /// Networks on the map. Their names are always beside them.
    pub networks: [Color; 5],
    /// The middle of the metal: for lines, marks and words in the accent.
    pub accent: Color,
    /// Text on the accent.
    pub on_accent: Color,
    /// The metal from its bright edge to its dark one.
    pub stops: [Color; 3],
}

/// The three colors of an accent, from the top of a button to its bottom. They are darker on a
/// light page, so that thin lines and small words can still be seen.
pub fn accent_stops(accent: AccentColor, is_dark: bool) -> [Color; 3] {
    let stops = match (accent, is_dark) {
        (AccentColor::Platinum, true) => [0xFF_FFFF, 0xE6_E9ED, 0xAE_B4BD],
        (AccentColor::Platinum, false) => [0x3A_3D42, 0x17_181A, 0x00_0000],
        (AccentColor::Silver, true) => [0xE3_E5E8, 0xB9_BDC4, 0x86_8B94],
        (AccentColor::Silver, false) => [0x70_757E, 0x56_5A62, 0x3B_3E44],
        (AccentColor::IceBlue, true) => [0x9B_DFFD, 0x38_BDF8, 0x15_93CF],
        (AccentColor::IceBlue, false) => [0x12_79B5, 0x03_69A1, 0x03_4F7A],
        (AccentColor::Emerald, true) => [0x6F_E3BC, 0x10_B981, 0x0B_8F63],
        (AccentColor::Emerald, false) => [0x07_855F, 0x04_7857, 0x03_5A41],
        (AccentColor::Violet, true) => [0xD0_C2FF, 0xA7_8BFA, 0x84_68E0],
        (AccentColor::Violet, false) => [0x86_4FEE, 0x7C_3AED, 0x5E_24C4],
        (AccentColor::Amber, true) => [0xFB_C766, 0xF5_9E0B, 0xC9_7F05],
        (AccentColor::Amber, false) => [0xB8_590A, 0xB4_5309, 0x8C_3F06],
        (AccentColor::Crimson, true) => [0xFD_A4B4, 0xFB_7189, 0xEE_4D6A],
        (AccentColor::Crimson, false) => [0xDE_2148, 0xD2_1B45, 0xA9_1037],
    };
    stops.map(color)
}

/// Metal from its bright edge at the top to its dark one at the bottom.
pub fn metal_of([top, middle, bottom]: [Color; 3], alpha: f32) -> Background {
    let metal = Linear::new(PI)
        .add_stop(0.0, faded(top, alpha))
        .add_stop(0.42, faded(middle, alpha))
        .add_stop(1.0, faded(bottom, alpha));
    Background::Gradient(metal.into())
}

fn color(rgb: u32) -> Color {
    let [_, r, g, b] = rgb.to_be_bytes();
    Color::from_rgb8(r, g, b)
}

pub fn faded(color: Color, alpha: f32) -> Color {
    Color { a: alpha, ..color }
}

impl Tokens {
    pub fn new(mode: ThemeMode, system_is_dark: bool, accent: AccentColor) -> Self {
        let is_dark = match mode {
            ThemeMode::DarkPureBlack => true,
            ThemeMode::LightPureWhite => false,
            ThemeMode::System => system_is_dark,
        };
        let stops = accent_stops(accent, is_dark);
        let [_, accent, _] = stops;
        let on_accent = color(if is_dark { 0x05_0505 } else { 0xFF_FFFF });
        if is_dark {
            Self {
                is_dark,
                canvas: color(0x00_0000),
                surface: color(0x0C_0C0D),
                elevated: color(0x15_1516),
                pressed: color(0x22_2224),
                border: color(0x26_2627),
                hairline: color(0x1A_1A1B),
                platinum: color(0x3C_3C3E),
                track: color(0x1E_1E20),
                button: Color::TRANSPARENT,
                button_hot: color(0x15_1516),
                button_line: color(0x3C_3C3E),
                float: color(0x13_1314),
                float_line: color(0x30_3032),
                segment: color(0x16_1617),
                text: color(0xFA_FAFA),
                secondary: color(0xD0_D3D8),
                muted: color(0x9C_9FA7),
                metal: accent,
                on_metal: on_accent,
                metal_rest: color(0x4A_4C51),
                on_metal_rest: color(0xFF_FFFF),
                ok: color(0x34_D399),
                warn: color(0xFB_BF24),
                err: color(0xF8_7171),
                cpu: accent,
                memory: accent,
                disk: accent,
                networks: [accent; 5],
                accent,
                on_accent,
                stops,
            }
        } else {
            Self {
                is_dark,
                canvas: color(0xFF_FFFF),
                surface: color(0xFF_FFFF),
                elevated: color(0xF4_F5F6),
                pressed: color(0xE6_E8EB),
                border: color(0xD7_DADF),
                hairline: color(0xE9_EBEE),
                platinum: color(0xB4_B8BF),
                track: color(0xE6_E8EB),
                button: Color::TRANSPARENT,
                button_hot: color(0xF4_F5F6),
                button_line: color(0xB4_B8BF),
                float: color(0xFF_FFFF),
                float_line: color(0xC4_C8CE),
                segment: color(0xF1_F2F4),
                text: color(0x0A_0A0A),
                secondary: color(0x33_363B),
                muted: color(0x5F_636A),
                metal: accent,
                on_metal: on_accent,
                metal_rest: color(0x8B_9098),
                on_metal_rest: color(0xFF_FFFF),
                ok: color(0x04_7857),
                warn: color(0xA1_4A07),
                err: color(0xB9_1C1C),
                cpu: accent,
                memory: accent,
                disk: accent,
                networks: [accent; 5],
                accent,
                on_accent,
                stops,
            }
        }
    }

    /// The bar at the top is black on a light page too, as the logo is made for black.
    pub fn dark(accent: AccentColor) -> Self {
        Self::new(ThemeMode::DarkPureBlack, true, accent)
    }

    /// What is pressed to do the main thing of a page.
    pub fn metal_fill(&self, alpha: f32) -> Background {
        metal_of(self.stops, alpha)
    }

    /// The same metal while the pointer is on it (brighter) or while it is pressed (darker).
    pub fn metal_shifted(&self, amount: f32) -> Background {
        let to = if amount > 0.0 {
            Color::WHITE
        } else {
            Color::BLACK
        };
        let share = amount.abs();
        let mix = |from: f32, to: f32| from + (to - from) * share;
        let stops = self.stops.map(|stop| Color {
            r: mix(stop.r, to.r),
            g: mix(stop.g, to.g),
            b: mix(stop.b, to.b),
            a: stop.a,
        });
        metal_of(stops, 1.0)
    }

    /// A bar that is filled from the left to the right.
    pub fn bar_fill(&self) -> Background {
        let [top, _, bottom] = self.stops;
        let (from, to) = if self.is_dark {
            (bottom, top)
        } else {
            (top, bottom)
        };
        let metal = Linear::new(FRAC_PI_2).add_stop(0.0, from).add_stop(1.0, to);
        Background::Gradient(metal.into())
    }

    pub fn theme(&self) -> Theme {
        let palette = Palette {
            background: self.canvas,
            text: self.text,
            primary: self.accent,
            success: self.ok,
            warning: self.warn,
            danger: self.err,
        };
        Theme::custom("WhiteR", palette)
    }

    pub fn is_high(&self, share: f32) -> bool {
        share > HIGH
    }

    /// Words about a load.
    pub fn load_words(&self, share: f32) -> Color {
        if self.is_high(share) {
            self.warn
        } else {
            self.secondary
        }
    }
}
