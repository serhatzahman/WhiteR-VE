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
    /** What is chosen or pressed. */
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
    /** The parts of a memory map that workloads use, and the words on them. */
    val metal: Color,
    val onMetal: Color,
    /** The part that the host itself uses. */
    val metalRest: Color,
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
    Accent.PLATINUM -> if (isDark) Color(0xFFFFFFFF) else Color(0xFF0A0A0A)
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
        pressed = Color(0xFF232323),
        border = Color(0xFF242424),
        hairline = Color(0xFF181818),
        platinum = Color(0xFF3D3D3D),
        track = Color(0xFF1C1C1C),
        segment = Color(0xFF232323),
        button = Color(0xFF1F1F1F),
        buttonLine = Color(0xFF1F1F1F),
        float = Color(0xFF141414),
        floatLine = Color(0xFF2E2E2E),
        text = Color(0xFFFAFAFA),
        secondary = Color(0xFFC9C9C9),
        muted = Color(0xFFA1A1A1),
        metal = Color(0xFFE6E6E6),
        onMetal = Color(0xFF000000),
        metalRest = Color(0xFF5C5C5C),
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
        canvas = Color(0xFFFFFFFF),
        surface = Color(0xFFFFFFFF),
        elevated = Color(0xFFF5F5F5),
        pressed = Color(0xFFE8E8E8),
        border = Color(0xFFE0E0E0),
        hairline = Color(0xFFEDEDED),
        platinum = Color(0xFFB5B5B5),
        track = Color(0xFFEBEBEB),
        segment = Color(0xFFE8E8E8),
        button = Color(0xFFFFFFFF),
        buttonLine = Color(0xFFD0D0D0),
        float = Color(0xFFFFFFFF),
        floatLine = Color(0xFFC8C8C8),
        text = Color(0xFF0A0A0A),
        secondary = Color(0xFF3A3A3A),
        muted = Color(0xFF636363),
        metal = Color(0xFF171717),
        onMetal = Color(0xFFFFFFFF),
        metalRest = Color(0xFF8C8C8C),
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

/** The digits of the font files are all of the same width. */
val Barlow = FontFamily(
    Font(R.font.barlow_regular, FontWeight.Normal),
    Font(R.font.barlow_medium, FontWeight.Medium),
    Font(R.font.barlow_semibold, FontWeight.SemiBold),
)

/** For what must fit: tags, the pages of the bar at the bottom, and the blocks of a memory map. */
val Narrow = FontFamily(
    Font(R.font.barlowsemicondensed_medium, FontWeight.Medium),
    Font(R.font.barlowsemicondensed_semibold, FontWeight.SemiBold),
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

private val text = TextStyle(fontFamily = Barlow)
private val typography = Typography(
    headlineSmall = text.copy(fontSize = 24.sp, lineHeight = 29.sp, fontWeight = FontWeight.SemiBold),
    titleLarge = text.copy(fontSize = 19.sp, lineHeight = 25.sp, fontWeight = FontWeight.SemiBold),
    titleMedium = text.copy(fontSize = 17.sp, lineHeight = 23.sp, fontWeight = FontWeight.SemiBold),
    titleSmall = text.copy(fontSize = 15.sp, lineHeight = 21.sp, fontWeight = FontWeight.Medium),
    bodyLarge = text.copy(fontSize = 16.sp, lineHeight = 23.sp),
    bodyMedium = text.copy(fontSize = 15.sp, lineHeight = 21.sp),
    bodySmall = text.copy(fontSize = 13.5.sp, lineHeight = 19.sp),
    labelLarge = text.copy(fontSize = 15.sp, lineHeight = 19.sp, fontWeight = FontWeight.Medium),
    labelMedium = text.copy(fontSize = 13.5.sp, lineHeight = 18.sp, fontWeight = FontWeight.Medium),
    labelSmall = TextStyle(fontFamily = Narrow, fontSize = 13.sp, lineHeight = 16.sp, fontWeight = FontWeight.Medium),
)

/** Tags and plates, what is pressed or filled in, menus, parts of a page, and questions. */
private val shapes = Shapes(
    extraSmall = RoundedCornerShape(4.dp),
    small = RoundedCornerShape(6.dp),
    medium = RoundedCornerShape(10.dp),
    large = RoundedCornerShape(8.dp),
    extraLarge = RoundedCornerShape(12.dp),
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
