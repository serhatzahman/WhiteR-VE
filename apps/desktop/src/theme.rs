//! Color tokens of the design system: pure black, pure white, and seven accents.

use iced::theme::Palette;
use iced::{Color, Font, Theme, font};
use whiter_core::{AccentColor, ThemeMode};

pub const TEXT: Font = weight(font::Weight::Normal);
pub const MEDIUM: Font = weight(font::Weight::Medium);
pub const STRONG: Font = weight(font::Weight::Semibold);
/// All digits of these fonts have the same width, so that numbers do not move while they change.
pub const BOLD: Font = weight(font::Weight::Bold);
/// For what is copied or typed: addresses, keys, and commands.
pub const MONO: Font = Font::with_name("JetBrains Mono");
/// What programs in a terminal want to stand out.
pub const MONO_BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..MONO
};

pub const FONTS: [&[u8]; 6] = [
    include_bytes!("../assets/fonts/PublicSans-Regular.ttf"),
    include_bytes!("../assets/fonts/PublicSans-Medium.ttf"),
    include_bytes!("../assets/fonts/PublicSans-SemiBold.ttf"),
    include_bytes!("../assets/fonts/PublicSans-Bold.ttf"),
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
        ..Font::with_name("Public Sans")
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tokens {
    pub is_dark: bool,
    pub canvas: Color,
    pub surface: Color,
    pub elevated: Color,
    pub border: Color,
    pub platinum: Color,
    pub text: Color,
    pub secondary: Color,
    pub muted: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    /// Networks on the map. Their names are always beside them.
    pub networks: [Color; 5],
    pub accent: Color,
    /// Tells a second line in a graph from one in the accent color.
    pub second: Color,
    /// Text on the accent.
    pub on_accent: Color,
}

/// Darker on a light page, so that thin lines and small words can still be seen.
pub fn accent_color(accent: AccentColor, is_dark: bool) -> Color {
    let rgb = match (accent, is_dark) {
        (AccentColor::Platinum, true) => 0xFF_FFFF,
        (AccentColor::Platinum, false) => 0x0F_172A,
        (AccentColor::Silver, true) => 0xC0_C0C0,
        (AccentColor::Silver, false) => 0x52_525B,
        (AccentColor::IceBlue, true) => 0x38_BDF8,
        (AccentColor::IceBlue, false) => 0x02_84C7,
        (AccentColor::Emerald, true) => 0x10_B981,
        (AccentColor::Emerald, false) => 0x05_9669,
        (AccentColor::Violet, true) => 0xA7_8BFA,
        (AccentColor::Violet, false) => 0x7C_3AED,
        (AccentColor::Amber, true) => 0xF5_9E0B,
        (AccentColor::Amber, false) => 0xB4_5309,
        (AccentColor::Crimson, true) => 0xF4_3F5E,
        (AccentColor::Crimson, false) => 0xE1_1D48,
    };
    color(rgb)
}

fn second_color(accent: AccentColor, is_dark: bool) -> Color {
    let rgb = match (accent, is_dark) {
        (AccentColor::IceBlue | AccentColor::Violet, true) => 0xF5_9E0B,
        (AccentColor::IceBlue | AccentColor::Violet, false) => 0xB4_5309,
        (AccentColor::Emerald, true) => 0xA7_8BFA,
        (AccentColor::Emerald, false) => 0x7C_3AED,
        (_, true) => 0x38_BDF8,
        (_, false) => 0x02_84C7,
    };
    color(rgb)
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
        let second = second_color(accent, is_dark);
        let accent = accent_color(accent, is_dark);
        let brightness = accent.r * 0.299 + accent.g * 0.587 + accent.b * 0.114;
        let on_accent = color(if brightness > 0.5 {
            0x00_0000
        } else {
            0xFF_FFFF
        });
        if is_dark {
            Self {
                is_dark,
                canvas: color(0x00_0000),
                surface: color(0x0A_0A0A),
                elevated: color(0x14_1414),
                border: color(0x22_2222),
                platinum: color(0x3A_3A3A),
                text: color(0xFA_FAFA),
                secondary: color(0xD4_D4D4),
                muted: color(0x9E_9E9E),
                ok: color(0x10_B981),
                warn: color(0xF5_9E0B),
                err: color(0xF8_7171),
                networks: [0x38_BDF8, 0xA7_8BFA, 0xF4_72B6, 0xFA_CC15, 0x2D_D4BF].map(color),
                accent,
                second,
                on_accent,
            }
        } else {
            Self {
                is_dark,
                canvas: color(0xF2_F5F9),
                surface: color(0xFF_FFFF),
                elevated: color(0xEE_F2F7),
                border: color(0xD6_DFEB),
                platinum: color(0xA8_B8CC),
                text: color(0x0B_1220),
                secondary: color(0x33_4155),
                muted: color(0x52_637A),
                ok: color(0x04_7857),
                warn: color(0xB4_5309),
                err: color(0xB9_1C1C),
                networks: [0x03_69A1, 0x6D_28D9, 0xBE_185D, 0xA1_6207, 0x0F_766E].map(color),
                accent,
                second,
                on_accent,
            }
        }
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

    /// Color of a load between 0 and 1.
    pub fn load(&self, share: f32) -> Color {
        match share {
            share if share >= 0.95 => self.err,
            share if share >= 0.85 => self.warn,
            _ => self.accent,
        }
    }
}
