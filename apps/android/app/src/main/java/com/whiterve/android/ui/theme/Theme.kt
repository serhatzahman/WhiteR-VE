package com.whiterve.android.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.whiterve.android.R
import com.whiterve.android.data.Accent
import com.whiterve.android.data.ThemeMode

/** The same colors as in the desktop client. */
@Immutable
data class Tokens(
    val isDark: Boolean,
    val canvas: Color,
    val surface: Color,
    val elevated: Color,
    val border: Color,
    val platinum: Color,
    val text: Color,
    val secondary: Color,
    val muted: Color,
    val ok: Color,
    val warn: Color,
    val err: Color,
    val accent: Color,
    /** Tells a second line in a graph from one in the accent color. */
    val second: Color,
    /** Tells the networks on the map from each other. Further ones have no color. */
    val networks: List<Color>,
) {
    /** Text on the accent. */
    val onAccent get() = if (accent.luminance() > 0.35f) Color.Black else Color.White

    /** Color of a load between 0 and 1. */
    fun load(share: Float) = if (share > 0.85f) warn else accent
}

fun accentColor(accent: Accent, isDark: Boolean) = when (accent) {
    Accent.PLATINUM -> if (isDark) Color(0xFFFFFFFF) else Color(0xFF0F172A)
    Accent.SILVER -> if (isDark) Color(0xFFC0C0C0) else Color(0xFF52525B)
    Accent.ICE_BLUE -> Color(0xFF38BDF8)
    Accent.EMERALD -> Color(0xFF10B981)
    Accent.VIOLET -> Color(0xFFA78BFA)
    Accent.AMBER -> Color(0xFFF59E0B)
    Accent.CRIMSON -> Color(0xFFF43F5E)
}

private fun secondColor(accent: Accent, isDark: Boolean) = when (accent) {
    Accent.ICE_BLUE, Accent.VIOLET -> if (isDark) Color(0xFFF59E0B) else Color(0xFFB45309)
    Accent.EMERALD -> if (isDark) Color(0xFFA78BFA) else Color(0xFF7C3AED)
    else -> if (isDark) Color(0xFF38BDF8) else Color(0xFF0284C7)
}

fun tokens(isDark: Boolean, accent: Accent) = if (isDark) {
    Tokens(
        isDark = true,
        canvas = Color(0xFF000000),
        surface = Color(0xFF0A0A0A),
        elevated = Color(0xFF141414),
        border = Color(0xFF222222),
        platinum = Color(0xFF3A3A3A),
        text = Color(0xFFFAFAFA),
        secondary = Color(0xFFD4D4D4),
        muted = Color(0xFF9E9E9E),
        ok = Color(0xFF10B981),
        warn = Color(0xFFF59E0B),
        err = Color(0xFFF87171),
        accent = accentColor(accent, true),
        second = secondColor(accent, true),
        networks = listOf(0xFF38BDF8, 0xFFA78BFA, 0xFFF472B6, 0xFFFACC15, 0xFF2DD4BF).map(::Color),
    )
} else {
    Tokens(
        isDark = false,
        canvas = Color(0xFFF2F5F9),
        surface = Color(0xFFFFFFFF),
        elevated = Color(0xFFEEF2F7),
        border = Color(0xFFD6DFEB),
        platinum = Color(0xFFA8B8CC),
        text = Color(0xFF0B1220),
        secondary = Color(0xFF334155),
        muted = Color(0xFF52637A),
        ok = Color(0xFF047857),
        warn = Color(0xFFB45309),
        err = Color(0xFFB91C1C),
        accent = accentColor(accent, false),
        second = secondColor(accent, false),
        networks = listOf(0xFF0369A1, 0xFF6D28D9, 0xFFBE185D, 0xFFA16207, 0xFF0F766E).map(::Color),
    )
}

val PublicSans = FontFamily(
    Font(R.font.publicsans_regular, FontWeight.Normal),
    Font(R.font.publicsans_medium, FontWeight.Medium),
    Font(R.font.publicsans_semibold, FontWeight.SemiBold),
    Font(R.font.publicsans_bold, FontWeight.Bold),
)

/** For addresses and keys, where every character counts. */
val Mono = FontFamily(
    Font(R.font.jetbrainsmono_regular, FontWeight.Normal),
    Font(R.font.jetbrainsmono_bold, FontWeight.Bold),
)

private val LocalTokens = staticCompositionLocalOf { tokens(true, Accent.PLATINUM) }

object WhiteR {
    val colors: Tokens
        @Composable @ReadOnlyComposable
        get() = LocalTokens.current
}

@Composable
fun isDark(mode: ThemeMode) = when (mode) {
    ThemeMode.DARK -> true
    ThemeMode.LIGHT -> false
    ThemeMode.SYSTEM -> isSystemInDarkTheme()
}

private val text = TextStyle(fontFamily = PublicSans)
private val typography = Typography(
    headlineSmall = text.copy(fontSize = 22.sp, lineHeight = 28.sp, fontWeight = FontWeight.Bold),
    titleLarge = text.copy(fontSize = 18.sp, lineHeight = 24.sp, fontWeight = FontWeight.SemiBold),
    titleMedium = text.copy(fontSize = 16.sp, lineHeight = 22.sp, fontWeight = FontWeight.SemiBold),
    titleSmall = text.copy(fontSize = 14.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold),
    bodyLarge = text.copy(fontSize = 16.sp, lineHeight = 23.sp),
    bodyMedium = text.copy(fontSize = 14.sp, lineHeight = 20.sp),
    bodySmall = text.copy(fontSize = 13.sp, lineHeight = 18.sp),
    labelLarge = text.copy(fontSize = 14.sp, lineHeight = 18.sp, fontWeight = FontWeight.SemiBold),
    labelMedium = text.copy(fontSize = 13.sp, lineHeight = 17.sp, fontWeight = FontWeight.Medium),
    labelSmall = text.copy(fontSize = 12.sp, lineHeight = 15.sp, fontWeight = FontWeight.Medium),
)
private val shapes = Shapes(
    extraSmall = RoundedCornerShape(6.dp),
    small = RoundedCornerShape(8.dp),
    medium = RoundedCornerShape(10.dp),
    large = RoundedCornerShape(10.dp),
    extraLarge = RoundedCornerShape(14.dp),
)

@Composable
fun WhiteRTheme(isDark: Boolean, accent: Accent, content: @Composable () -> Unit) {
    val colors = tokens(isDark, accent)
    val base = if (isDark) darkColorScheme() else lightColorScheme()
    val scheme = base.copy(
        primary = colors.accent,
        onPrimary = colors.onAccent,
        primaryContainer = colors.elevated,
        onPrimaryContainer = colors.text,
        secondary = colors.secondary,
        onSecondary = colors.canvas,
        secondaryContainer = colors.elevated,
        onSecondaryContainer = colors.text,
        tertiary = colors.secondary,
        background = colors.canvas,
        onBackground = colors.text,
        surface = colors.surface,
        onSurface = colors.text,
        surfaceVariant = colors.elevated,
        onSurfaceVariant = colors.muted,
        surfaceTint = Color.Transparent,
        surfaceContainerLowest = colors.canvas,
        surfaceContainerLow = colors.surface,
        surfaceContainer = colors.surface,
        surfaceContainerHigh = colors.elevated,
        surfaceContainerHighest = colors.elevated,
        error = colors.err,
        onError = Color.White,
        outline = colors.platinum,
        outlineVariant = colors.border,
    )
    CompositionLocalProvider(LocalTokens provides colors) {
        MaterialTheme(colorScheme = scheme, typography = typography, shapes = shapes) {
            CompositionLocalProvider(LocalContentColor provides colors.text, content = content)
        }
    }
}
