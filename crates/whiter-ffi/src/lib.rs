//! UniFFI bridge for the native Kotlin + Jetpack Compose Android client.
//! Phase 9 expands this crate with full UniFFI proc-macros and Kotlin bindings generation.

use whiter_core::AccentColor;

/// Returns the pure-black dark-theme hex code for the requested accent color.
pub fn accent_color_hex(color: AccentColor) -> &'static str {
    color.hex_dark()
}
