package com.whiterve.android.ui

import android.content.res.Resources
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import androidx.annotation.RawRes
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.ColorMatrix
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.painter.BitmapPainter
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.dp
import androidx.core.graphics.scale
import com.whiterve.android.R
import com.whiterve.android.ui.theme.Figtree
import com.whiterve.android.ui.theme.WhiteR
import kotlin.math.roundToInt

/**
 * Exactly as large as it is drawn. A picture that becomes much smaller in a single step loses
 * its fine lines, so that it is halved as often as possible first.
 */
private fun load(resources: Resources, @RawRes id: Int, height: Int): Bitmap {
    val options = BitmapFactory.Options().apply { inScaled = false }
    var picture = BitmapFactory.decodeResource(resources, id, options)
    while (picture.height >= height * 2) picture = picture.scale(picture.width / 2, picture.height / 2)
    return picture.scale((picture.width * height / picture.height.toFloat()).roundToInt(), height)
}

/** The metal of the logo is made for a dark page. */
private val darker = ColorFilter.colorMatrix(
    ColorMatrix().apply {
        val (scale, offset) = 0.713f to -19f
        for (channel in 0..2) {
            this[channel, channel] = scale
            this[channel, 4] = offset
        }
    },
)

@Composable
private fun Logo(@RawRes id: Int, height: Dp, about: String?) {
    val density = LocalDensity.current
    val resources = LocalResources.current
    val pixels = with(density) { height.roundToPx() }
    val picture = remember(id, pixels, resources) { load(resources, id, pixels).asImageBitmap() }
    val size = with(density) { DpSize(picture.width.toDp(), picture.height.toDp()) }
    val filter = if (WhiteR.colors.isDark) null else darker
    Image(BitmapPainter(picture, filterQuality = FilterQuality.None), about, Modifier.size(size), colorFilter = filter)
}

@Composable
fun Emblem(height: Dp) = Logo(R.raw.emblem, height, null)

/** The emblem, the name, and what it stands for, which is never wider than the name. */
@Composable
fun Lockup(emblem: Dp = 34.dp, name: Dp = 17.dp) = Row(
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(8.dp),
) {
    Emblem(emblem)
    Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(1.dp)) {
        Logo(R.raw.wordmark, name, stringResource(R.string.app_name))
        // Part of the logo, so that it does not follow the size of other texts.
        val size = with(LocalDensity.current) { (name * 0.47f).toSp() }
        Text(
            stringResource(R.string.app_subtitle),
            maxLines = 1,
            style = TextStyle(
                color = WhiteR.colors.muted,
                fontFamily = Figtree,
                fontSize = size,
                lineHeight = size * 1.2f,
            ),
        )
    }
}
