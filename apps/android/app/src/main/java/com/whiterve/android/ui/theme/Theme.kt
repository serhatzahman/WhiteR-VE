package com.whiterve.android.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

enum class WhiteRAccent(val darkHex: Long, val lightHex: Long) {
    PLATINUM(0xFFFFFFFF, 0xFF0F172A),
    SILVER(0xFFC0C0C0, 0xFF52525B),
    ICE_BLUE(0xFF38BDF8, 0xFF0284C7),
    EMERALD(0xFF10B981, 0xFF059669),
    VIOLET(0xFFA78BFA, 0xFF7C3AED),
    AMBER(0xFFF59E0B, 0xFFD97706),
    CRIMSON(0xFFF43F5E, 0xFFE11D48),
}

@Composable
fun WhiteRTheme(
    darkTheme: Boolean = true,
    accent: WhiteRAccent = WhiteRAccent.PLATINUM,
    content: @Composable () -> Unit,
) {
    val scheme = if (darkTheme) {
        darkColorScheme(
            primary = Color(accent.darkHex),
            background = Color(0xFF000000),
            surface = Color(0xFF0A0A0A),
            surfaceVariant = Color(0xFF141414),
            onBackground = Color(0xFFFAFAFA),
            onSurface = Color(0xFFFAFAFA),
        )
    } else {
        lightColorScheme(
            primary = Color(accent.lightHex),
            background = Color(0xFFF2F5F9),
            surface = Color(0xFFFFFFFF),
            surfaceVariant = Color(0xFFEEF2F7),
            onBackground = Color(0xFF0B1220),
            onSurface = Color(0xFF0B1220),
        )
    }
    MaterialTheme(colorScheme = scheme, content = content)
}
