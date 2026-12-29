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
import androidx.compose.ui.graphics.Brush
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

/** The same colors as in the desktop client: black, white, and an accent that is drawn as metal. */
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
    /** The part of a memory map that the host itself uses. */
    val metalRest: Color,
    val ok: Color,
    val warn: Color,
    val err: Color,
    /** What a graph measures. All graphs draw with the accent, and their names tell them apart. */
    val cpu: Color,
    val memory: Color,
    val disk: Color,
    /** The middle of the metal: for lines, marks and words in the accent. */
    val accent: Color,
    /** The networks on the map. Their names tell them from each other. */
    val networks: List<Color>,
    /** The metal of the accent from its bright edge to its dark one. */
    val stops: List<Color>,
) {
    /** Text on the accent. */
    val onAccent get() = if (isDark) Color(0xFF050505) else Color.White

    /** What is pressed to do the main thing of a page. */
    val metal get() = Brush.verticalGradient(0f to stops[0], 0.42f to stops[1], 1f to stops[2])

    /** A bar that is filled from the left to the right. */
    val bar get() = Brush.horizontalGradient(if (isDark) listOf(stops[2], stops[0]) else listOf(stops[0], stops[2]))

    /** Color of a load between 0 and 1. */
    fun load(share: Float) = if (isHigh(share)) warn else accent

    fun isHigh(share: Float) = share > 0.85f
}

/** Top, middle and bottom of a button. Darker on a light page, so that thin lines can still be seen. */
fun accentStops(accent: Accent, isDark: Boolean) = when (accent) {
    Accent.PLATINUM -> if (isDark) listOf(0xFFFFFFFF, 0xFFE6E9ED, 0xFFAEB4BD) else listOf(0xFF3A3D42, 0xFF17181A, 0xFF000000)
    Accent.SILVER -> if (isDark) listOf(0xFFE3E5E8, 0xFFB9BDC4, 0xFF868B94) else listOf(0xFF70757E, 0xFF565A62, 0xFF3B3E44)
    Accent.ICE_BLUE -> if (isDark) listOf(0xFF9BDFFD, 0xFF38BDF8, 0xFF1593CF) else listOf(0xFF1279B5, 0xFF0369A1, 0xFF034F7A)
    Accent.EMERALD -> if (isDark) listOf(0xFF6FE3BC, 0xFF10B981, 0xFF0B8F63) else listOf(0xFF07855F, 0xFF047857, 0xFF035A41)
    Accent.VIOLET -> if (isDark) listOf(0xFFD0C2FF, 0xFFA78BFA, 0xFF8468E0) else listOf(0xFF864FEE, 0xFF7C3AED, 0xFF5E24C4)
    Accent.AMBER -> if (isDark) listOf(0xFFFBC766, 0xFFF59E0B, 0xFFC97F05) else listOf(0xFFB8590A, 0xFFB45309, 0xFF8C3F06)
    Accent.CRIMSON -> if (isDark) listOf(0xFFFDA4B4, 0xFFFB7189, 0xFFEE4D6A) else listOf(0xFFDE2148, 0xFFD21B45, 0xFFA91037)
}.map(::Color)

fun tokens(isDark: Boolean, accent: Accent): Tokens {
    val stops = accentStops(accent, isDark)
    val middle = stops[1]
    return if (isDark) {
        Tokens(
            isDark = true,
            canvas = Color(0xFF000000),
            surface = Color(0xFF0C0C0D),
            elevated = Color(0xFF151516),
            pressed = Color(0xFF222224),
            border = Color(0xFF262627),
            hairline = Color(0xFF1A1A1B),
            platinum = Color(0xFF3C3C3E),
            track = Color(0xFF1E1E20),
            segment = Color(0xFF161617),
            button = Color.Transparent,
            buttonLine = Color(0xFF3C3C3E),
            float = Color(0xFF131314),
            floatLine = Color(0xFF303032),
            text = Color(0xFFFAFAFA),
            secondary = Color(0xFFD0D3D8),
            muted = Color(0xFF9C9FA7),
            metalRest = Color(0xFF4A4C51),
            ok = Color(0xFF34D399),
            warn = Color(0xFFFBBF24),
            err = Color(0xFFF87171),
            cpu = middle,
            memory = middle,
            disk = middle,
            accent = middle,
            networks = List(5) { middle },
            stops = stops,
        )
    } else {
        Tokens(
            isDark = false,
            canvas = Color(0xFFFFFFFF),
            surface = Color(0xFFFFFFFF),
            elevated = Color(0xFFF4F5F6),
            pressed = Color(0xFFE6E8EB),
            border = Color(0xFFD7DADF),
            hairline = Color(0xFFE9EBEE),
            platinum = Color(0xFFB4B8BF),
            track = Color(0xFFE6E8EB),
            segment = Color(0xFFF1F2F4),
            button = Color.Transparent,
            buttonLine = Color(0xFFB4B8BF),
            float = Color(0xFFFFFFFF),
            floatLine = Color(0xFFC4C8CE),
            text = Color(0xFF0A0A0A),
            secondary = Color(0xFF33363B),
            muted = Color(0xFF5F636A),
            metalRest = Color(0xFF8B9098),
            ok = Color(0xFF047857),
            warn = Color(0xFFA14A07),
            err = Color(0xFFB91C1C),
            cpu = middle,
            memory = middle,
            disk = middle,
            accent = middle,
            networks = List(5) { middle },
            stops = stops,
        )
    }
}

/** The digits of the font files are all of the same width. */
val Figtree = FontFamily(
    Font(R.font.figtree_regular, FontWeight.Normal),
    Font(R.font.figtree_medium, FontWeight.Medium),
    Font(R.font.figtree_semibold, FontWeight.SemiBold),
    Font(R.font.figtree_bold, FontWeight.Bold),
    Font(R.font.figtree_extrabold, FontWeight.ExtraBold),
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

private val text = TextStyle(fontFamily = Figtree)
private val typography = Typography(
    headlineSmall = text.copy(fontSize = 26.sp, lineHeight = 31.sp, fontWeight = FontWeight.ExtraBold, letterSpacing = (-0.3).sp),
    titleLarge = text.copy(fontSize = 20.sp, lineHeight = 26.sp, fontWeight = FontWeight.ExtraBold),
    titleMedium = text.copy(fontSize = 17.sp, lineHeight = 23.sp, fontWeight = FontWeight.ExtraBold),
    titleSmall = text.copy(fontSize = 15.sp, lineHeight = 21.sp, fontWeight = FontWeight.Bold),
    bodyLarge = text.copy(fontSize = 16.sp, lineHeight = 23.sp),
    bodyMedium = text.copy(fontSize = 15.sp, lineHeight = 21.sp),
    bodySmall = text.copy(fontSize = 13.5.sp, lineHeight = 19.sp),
    labelLarge = text.copy(fontSize = 15.sp, lineHeight = 19.sp, fontWeight = FontWeight.SemiBold),
    labelMedium = text.copy(fontSize = 13.5.sp, lineHeight = 18.sp, fontWeight = FontWeight.SemiBold),
    labelSmall = text.copy(fontSize = 12.5.sp, lineHeight = 16.sp, fontWeight = FontWeight.Medium),
)

/** Plates, what is pressed or filled in, parts of a page, menus, and questions. */
private val shapes = Shapes(
    extraSmall = RoundedCornerShape(6.dp),
    small = RoundedCornerShape(9.dp),
    medium = RoundedCornerShape(14.dp),
    large = RoundedCornerShape(10.dp),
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
