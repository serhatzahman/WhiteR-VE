//! Color tokens of the design system: pure black, pure white, and seven accents.

use iced::theme::Palette;
use iced::{Color, Font, Theme, font};
use whiter_core::{AccentColor, ThemeMode};

pub const TEXT: Font = weight(font::Weight::Normal);
pub const MEDIUM: Font = weight(font::Weight::Medium);
/// The digits of the font files have one width, so that numbers do not move while they change.
pub const STRONG: Font = weight(font::Weight::Semibold);
/// For what is copied or typed: keys and commands.
pub const MONO: Font = Font::with_name("JetBrains Mono");
/// What programs in a terminal want to stand out.
pub const MONO_BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..MONO
};

/// For what must fit: heads of tables, tags, the pages in the rail, and the blocks of a memory map.
pub const NARROW: Font = narrow(font::Weight::Medium);
pub const NARROW_STRONG: Font = narrow(font::Weight::Semibold);

pub const FONTS: [&[u8]; 7] = [
    include_bytes!("../assets/fonts/Barlow-Regular.ttf"),
    include_bytes!("../assets/fonts/Barlow-Medium.ttf"),
    include_bytes!("../assets/fonts/Barlow-SemiBold.ttf"),
    include_bytes!("../assets/fonts/BarlowSemiCondensed-Medium.ttf"),
    include_bytes!("../assets/fonts/BarlowSemiCondensed-SemiBold.ttf"),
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
        ..Font::with_name("Barlow")
    }
}

const fn narrow(weight: font::Weight) -> Font {
    Font {
        weight,
        ..Font::with_name("Barlow Semi Condensed")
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
    /// The chosen one of several choices.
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
    /// What a graph measures. The accent does not change these.
    pub cpu: Color,
    pub memory: Color,
    pub disk: Color,
    /// Networks on the map. Their names are always beside them.
    pub networks: [Color; 5],
    pub accent: Color,
    /// Text on the accent.
    pub on_accent: Color,
}

/// Darker on a light page, so that thin lines and small words can still be seen.
pub fn accent_color(accent: AccentColor, is_dark: bool) -> Color {
    let rgb = match (accent, is_dark) {
        (AccentColor::Platinum, true) => 0xFF_FFFF,
        (AccentColor::Platinum, false) => 0x0A_0A0A,
        (AccentColor::Silver, true) => 0xC0_C0C0,
        (AccentColor::Silver, false) => 0x52_525B,
        (AccentColor::IceBlue, true) => 0x38_BDF8,
        (AccentColor::IceBlue, false) => 0x03_69A1,
        (AccentColor::Emerald, true) => 0x10_B981,
        (AccentColor::Emerald, false) => 0x04_7857,
        (AccentColor::Violet, true) => 0xA7_8BFA,
        (AccentColor::Violet, false) => 0x7C_3AED,
        (AccentColor::Amber, true) => 0xF5_9E0B,
        (AccentColor::Amber, false) => 0xB4_5309,
        (AccentColor::Crimson, true) => 0xF4_3F5E,
        (AccentColor::Crimson, false) => 0xE1_1D48,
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
                pressed: color(0x23_2323),
                border: color(0x24_2424),
                hairline: color(0x18_1818),
                platinum: color(0x3D_3D3D),
                track: color(0x1C_1C1C),
                button: color(0x1F_1F1F),
                button_hot: color(0x2B_2B2B),
                button_line: Color::TRANSPARENT,
                float: color(0x14_1414),
                float_line: color(0x2E_2E2E),
                segment: color(0x23_2323),
                text: color(0xFA_FAFA),
                secondary: color(0xC9_C9C9),
                muted: color(0xA1_A1A1),
                metal: color(0xE6_E6E6),
                on_metal: color(0x00_0000),
                metal_rest: color(0x5C_5C5C),
                on_metal_rest: color(0xFF_FFFF),
                ok: color(0x10_B981),
                warn: color(0xF5_9E0B),
                err: color(0xF8_7171),
                cpu: color(0x38_BDF8),
                memory: color(0xA7_8BFA),
                disk: color(0x2D_D4BF),
                networks: [0x38_BDF8, 0xA7_8BFA, 0xF4_72B6, 0xFA_CC15, 0x2D_D4BF].map(color),
                accent,
                on_accent,
            }
        } else {
            Self {
                is_dark,
                canvas: color(0xFF_FFFF),
                surface: color(0xFF_FFFF),
                elevated: color(0xF5_F5F5),
                pressed: color(0xE8_E8E8),
                border: color(0xE0_E0E0),
                hairline: color(0xED_EDED),
                platinum: color(0xB5_B5B5),
                track: color(0xEB_EBEB),
                button: color(0xFF_FFFF),
                button_hot: color(0xF2_F2F2),
                button_line: color(0xD0_D0D0),
                float: color(0xFF_FFFF),
                float_line: color(0xC8_C8C8),
                segment: color(0xE8_E8E8),
                text: color(0x0A_0A0A),
                secondary: color(0x3A_3A3A),
                muted: color(0x63_6363),
                metal: color(0x17_1717),
                on_metal: color(0xFF_FFFF),
                metal_rest: color(0x8C_8C8C),
                on_metal_rest: color(0xFF_FFFF),
                ok: color(0x04_7857),
                warn: color(0xA1_4A07),
                err: color(0xB9_1C1C),
                cpu: color(0x02_84C7),
                memory: color(0x7C_3AED),
                disk: color(0x0F_766E),
                networks: [0x03_69A1, 0x6D_28D9, 0xBE_185D, 0x85_4D0E, 0x0F_766E].map(color),
                accent,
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
        if self.is_high(share) {
            self.warn
        } else {
            self.secondary
        }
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
