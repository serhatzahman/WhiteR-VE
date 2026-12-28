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
    /** What lies on a card. */
    val elevated: Color,
    /** What is chosen, and what holds the parts of a choice. */
    val pressed: Color,
    val border: Color,
    /** Between the lines of a list. */
    val hairline: Color,
    /** Around what can be filled in. */
    val platinum: Color,
    val track: Color,
    /** The chosen one of a few. */
    val segment: Color,
    val button: Color,
    val buttonLine: Color,
    /** What lies above a page, such as a menu. */
    val float: Color,
    val floatLine: Color,
    val text: Color,
    val secondary: Color,
    val muted: Color,
    val ok: Color,
    val warn: Color,
    val err: Color,
    /** Each measurement has the same color everywhere. */
    val cpu: Color,
    val memory: Color,
    val disk: Color,
    val accent: Color,
    /** Tells the networks on the map from each other. Further ones have no color. */
    val networks: List<Color>,
) {
    /** Text on the accent. */
    val onAccent get() = if (isDark) Color.Black else Color.White

    /** Color of a load between 0 and 1. */
    fun load(share: Float) = if (isHigh(share)) warn else accent

    fun isHigh(share: Float) = share > 0.85f
}

fun accentColor(accent: Accent, isDark: Boolean) = when (accent) {
    Accent.PLATINUM -> if (isDark) Color(0xFFFFFFFF) else Color(0xFF0F172A)
    Accent.SILVER -> if (isDark) Color(0xFFC0C0C0) else Color(0xFF52525B)
    Accent.ICE_BLUE -> if (isDark) Color(0xFF38BDF8) else Color(0xFF0369A1)
    Accent.EMERALD -> if (isDark) Color(0xFF10B981) else Color(0xFF047857)
    Accent.VIOLET -> if (isDark) Color(0xFFA78BFA) else Color(0xFF7C3AED)
    Accent.AMBER -> if (isDark) Color(0xFFF59E0B) else Color(0xFFB45309)
    Accent.CRIMSON -> if (isDark) Color(0xFFF43F5E) else Color(0xFFE11D48)
}

fun tokens(isDark: Boolean, accent: Accent) = if (isDark) {
    Tokens(
        isDark = true,
        canvas = Color(0xFF000000),
        surface = Color(0xFF0A0A0A),
        elevated = Color(0xFF141414),
        pressed = Color(0xFF1F1F1F),
        border = Color(0xFF1F1F1F),
        hairline = Color(0xFF1A1A1A),
        platinum = Color(0xFF3D3D3D),
        track = Color(0xFF262626),
        segment = Color(0xFF383838),
        button = Color(0xFF1F1F1F),
        buttonLine = Color(0xFF1F1F1F),
        float = Color(0xFF141414),
        floatLine = Color(0xFF2E2E2E),
        text = Color(0xFFFAFAFA),
        secondary = Color(0xFFC9C9C9),
        muted = Color(0xFFA1A1A1),
        ok = Color(0xFF10B981),
        warn = Color(0xFFF59E0B),
        err = Color(0xFFF87171),
        cpu = Color(0xFF38BDF8),
        memory = Color(0xFFA78BFA),
        disk = Color(0xFF2DD4BF),
        accent = accentColor(accent, true),
        networks = listOf(0xFF38BDF8, 0xFFA78BFA, 0xFFF472B6, 0xFFFACC15, 0xFF2DD4BF).map(::Color),
    )
} else {
    Tokens(
        isDark = false,
        canvas = Color(0xFFF2F5F9),
        surface = Color(0xFFFFFFFF),
        elevated = Color(0xFFF6F8FB),
        pressed = Color(0xFFE8EDF4),
        border = Color(0xFFDDE4ED),
        hairline = Color(0xFFE8EDF4),
        platinum = Color(0xFFB4C0D0),
        track = Color(0xFFDDE4ED),
        segment = Color(0xFFFFFFFF),
        button = Color(0xFFFFFFFF),
        buttonLine = Color(0xFFCBD5E1),
        float = Color(0xFFFFFFFF),
        floatLine = Color(0xFFCBD5E1),
        text = Color(0xFF0F172A),
        secondary = Color(0xFF334155),
        muted = Color(0xFF526072),
        ok = Color(0xFF047857),
        warn = Color(0xFFA14A07),
        err = Color(0xFFB91C1C),
        cpu = Color(0xFF0284C7),
        memory = Color(0xFF7C3AED),
        disk = Color(0xFF0F766E),
        accent = accentColor(accent, false),
        networks = listOf(0xFF0369A1, 0xFF6D28D9, 0xFFBE185D, 0xFF854D0E, 0xFF0F766E).map(::Color),
    )
}

/** Its digits are all of the same width. */
val Geist = FontFamily(
    Font(R.font.geist_regular, FontWeight.Normal),
    Font(R.font.geist_medium, FontWeight.Medium),
    Font(R.font.geist_semibold, FontWeight.SemiBold),
)

/** For keys and what is typed, where every character counts. */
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

private val text = TextStyle(fontFamily = Geist)
private val typography = Typography(
    headlineSmall = text.copy(fontSize = 22.sp, lineHeight = 28.sp, fontWeight = FontWeight.SemiBold, letterSpacing = (-0.3).sp),
    titleLarge = text.copy(fontSize = 18.sp, lineHeight = 24.sp, fontWeight = FontWeight.SemiBold, letterSpacing = (-0.2).sp),
    titleMedium = text.copy(fontSize = 16.sp, lineHeight = 22.sp, fontWeight = FontWeight.SemiBold),
    titleSmall = text.copy(fontSize = 14.sp, lineHeight = 20.sp, fontWeight = FontWeight.Medium),
    bodyLarge = text.copy(fontSize = 16.sp, lineHeight = 23.sp),
    bodyMedium = text.copy(fontSize = 14.sp, lineHeight = 20.sp),
    bodySmall = text.copy(fontSize = 13.sp, lineHeight = 18.sp),
    labelLarge = text.copy(fontSize = 14.sp, lineHeight = 18.sp, fontWeight = FontWeight.Medium),
    labelMedium = text.copy(fontSize = 13.sp, lineHeight = 17.sp, fontWeight = FontWeight.Medium),
    labelSmall = text.copy(fontSize = 12.sp, lineHeight = 15.sp, fontWeight = FontWeight.Medium),
)
private val shapes = Shapes(
    extraSmall = RoundedCornerShape(6.dp),
    small = RoundedCornerShape(8.dp),
    medium = RoundedCornerShape(14.dp),
    large = RoundedCornerShape(12.dp),
    extraLarge = RoundedCornerShape(16.dp),
)

@Composable
fun WhiteRTheme(isDark: Boolean, accent: Accent, content: @Composable () -> Unit) {
    val colors = tokens(isDark, accent)
    val base = if (isDark) darkColorScheme() else lightColorScheme()
    val scheme = base.copy(
        primary = colors.accent,
        onPrimary = colors.onAccent,
        primaryContainer = colors.pressed,
        onPrimaryContainer = colors.text,
        secondary = colors.secondary,
        onSecondary = colors.canvas,
        secondaryContainer = colors.pressed,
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
        surfaceContainerHigh = colors.float,
        surfaceContainerHighest = colors.track,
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
