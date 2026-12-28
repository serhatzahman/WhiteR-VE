package com.whiterve.android.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import com.whiterve.android.R
import com.whiterve.android.bridge.Past
import com.whiterve.android.bridge.PastPoint
import com.whiterve.android.bridge.PastRange
import com.whiterve.android.data.Session
import com.whiterve.android.ui.theme.WhiteR
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.floor
import kotlin.math.log10
import kotlin.math.pow
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.delay

/** What a graph is about. */
enum class PastMetric { CPU, MEMORY, DISK, NETWORK, POWER }

private class Series(val name: Int?, val color: Color, val values: List<Float?>)

/** Graphs of what something has used until now, one at a time. */
@Composable
fun PastCard(session: Session, title: String, metrics: List<PastMetric>, key: Any, load: suspend (PastRange) -> Past) = Card(title = title) {
    var range by rememberSaveable(key) { mutableStateOf(PastRange.DAY) }
    var metric by rememberSaveable(key) { mutableStateOf(PastMetric.CPU) }
    var past by remember(key) { mutableStateOf<Pair<PastRange, Past>?>(null) }
    var problem by remember(key, range) { mutableStateOf<String?>(null) }
    LaunchedEffect(key, range) {
        while (true) {
            session.ask({
                past = range to load(range)
                problem = null
            }) { problem = it }
            delay(60.seconds)
        }
    }
    Segments(metrics.map { it to nameOf(it) }, metric) { metric = it }
    val shown = past?.takeIf { it.first == range }?.second
    Column(Modifier.fillMaxWidth().padding(vertical = 12.dp)) {
        when {
            shown != null -> Graph(shown, range, metric)
            problem == null -> Muted(stringResource(R.string.loading))
        }
        Trouble(problem)
    }
    val ranges = listOf(
        PastRange.HOUR to stringResource(R.string.range_hour),
        PastRange.DAY to stringResource(R.string.range_day),
        PastRange.WEEK to stringResource(R.string.range_week),
        PastRange.MONTH to stringResource(R.string.range_month),
        PastRange.YEAR to stringResource(R.string.range_year),
    )
    Segments(ranges, range) { range = it }
}

@Composable
private fun nameOf(metric: PastMetric) = stringResource(
    when (metric) {
        PastMetric.CPU -> R.string.kpi_cpu
        PastMetric.MEMORY -> R.string.memory
        PastMetric.DISK -> R.string.disk
        PastMetric.NETWORK -> R.string.network
        PastMetric.POWER -> R.string.energy
    },
)

@Composable
private fun Graph(past: Past, range: PastRange, metric: PastMetric) {
    val colors = WhiteR.colors
    val lines = remember(past, metric, colors) {
        fun line(name: Int?, color: Color, read: (PastPoint) -> Float?) = Series(name, color, spread(past, read))
        when (metric) {
            PastMetric.CPU -> listOf(
                line(R.string.past_average, colors.cpu) { it.cpuPct },
                line(R.string.past_peak, colors.muted) { it.cpuMaxPct },
            )
            PastMetric.MEMORY -> listOf(line(null, colors.memory) { it.memory })
            PastMetric.DISK -> listOf(
                line(R.string.past_read, colors.disk) { it.diskRead },
                line(R.string.past_written, colors.muted) { it.diskWritten },
            )
            PastMetric.NETWORK -> listOf(
                line(R.string.past_received, colors.networks[2]) { it.netReceived },
                line(R.string.past_sent, colors.muted) { it.netSent },
            )
            PastMetric.POWER -> listOf(line(null, colors.accent) { it.watts })
        }
    }
    val highest = lines.flatMap { it.values }.filterNotNull().maxOrNull()
    if (highest == null) {
        Muted(stringResource(if (metric == PastMetric.POWER) R.string.energy_unknown else R.string.past_empty))
        return
    }
    val count = lines.first().values.size
    val top = topOf(metric, highest)
    val locale = LocalConfiguration.current.locales[0]
    // The one under the finger. Without a finger, it is the latest one.
    var touched by remember(past, metric) { mutableIntStateOf(-1) }

    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        lines.forEach { line ->
            // Not every host has a fresh value at every moment.
            val value = if (touched >= 0) line.values[touched] else line.values.takeLast(3).lastOrNull { it != null }
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                line.name?.let {
                    Dot(line.color, Modifier.size(7.dp))
                    Muted(stringResource(it))
                }
                Number(value?.let { amount(metric, it, locale) } ?: "-", style = MaterialTheme.typography.labelMedium)
            }
        }
        Spacer(Modifier.weight(1f))
    }
    val moment = if (touched >= 0) past.since + past.stepSecs * touched.toULong() else null
    Muted(moment?.let { formatTime(it.toLong() * 1000) } ?: stringResource(R.string.past_scale, amount(metric, top, locale)))
    val about = "${nameOf(metric)}, ${amount(metric, highest, locale)}"
    Canvas(
        Modifier
            .fillMaxWidth()
            .padding(top = 8.dp)
            .height(132.dp)
            .semantics { contentDescription = about }
            .pointerInput(count) {
                fun at(x: Float) = (x / size.width * count).toInt().coerceIn(0, count - 1)
                detectTapGestures(onPress = {
                    touched = at(it.x)
                    // Also when it became a movement: one to the side goes on by itself below.
                    tryAwaitRelease()
                    touched = -1
                })
            }
            .pointerInput(count) {
                fun at(x: Float) = (x / size.width * count).toInt().coerceIn(0, count - 1)
                detectHorizontalDragGestures(
                    onDragStart = { touched = at(it.x) },
                    onDragEnd = { touched = -1 },
                    onDragCancel = { touched = -1 },
                ) { change, _ -> touched = at(change.position.x) }
            },
    ) {
        for (share in listOf(0f, 0.5f, 1f)) {
            val y = size.height * share
            drawLine(colors.border, Offset(0f, y), Offset(size.width, y), 1.dp.toPx())
        }
        // The first one lies above the second one, and its area is filled.
        lines.asReversed().forEach { draw(it, top, isFilled = it === lines.first()) }
        if (touched >= 0) {
            val x = size.width * (touched + 0.5f) / count
            drawLine(colors.muted, Offset(x, 0f), Offset(x, size.height), 1.dp.toPx())
            lines.forEach { line ->
                line.values[touched]?.let { drawCircle(line.color, 3.5.dp.toPx(), Offset(x, size.height * (1 - it / top))) }
            }
        }
    }
    Row(Modifier.fillMaxWidth().padding(top = 4.dp), Arrangement.SpaceBetween) {
        val span = (past.until - past.since).toLong()
        for (mark in 0..3) Number(formatMark(past.since.toLong() + span * mark / 3, range), color = colors.muted, style = MaterialTheme.typography.labelSmall)
    }
}

private fun DrawScope.draw(line: Series, top: Float, isFilled: Boolean) {
    val count = line.values.size
    for (part in partsOf(line.values)) {
        val points = part.map { (index, value) ->
            Offset(size.width * (index + 0.5f) / count, size.height * (1 - value / top))
        }
        if (points.size == 1) {
            drawCircle(line.color, 1.5.dp.toPx(), points.first())
            continue
        }
        val path = Path()
        points.forEachIndexed { index, at -> if (index == 0) path.moveTo(at.x, at.y) else path.lineTo(at.x, at.y) }
        if (isFilled) {
            val area = Path().apply {
                addPath(path)
                lineTo(points.last().x, size.height)
                lineTo(points.first().x, size.height)
                close()
            }
            drawPath(area, line.color.copy(alpha = 0.12f))
        }
        drawPath(path, line.color, style = Stroke(1.5.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

/** The server counts every processor of a workload on its own. */
fun perProcessor(past: Past, processors: Int): Past {
    val whole = processors.coerceAtLeast(1)
    return past.copy(points = past.points.map { it.copy(cpuPct = it.cpuPct?.div(whole), cpuMaxPct = it.cpuMaxPct?.div(whole)) })
}

/** One place for every step, also for those without a point. */
fun spread(past: Past, read: (PastPoint) -> Float?): List<Float?> {
    val step = past.stepSecs.toLong().coerceAtLeast(1)
    val count = ((past.until.toLong() - past.since.toLong()) / step).coerceIn(1, 2000).toInt()
    val values = arrayOfNulls<Float>(count)
    for (point in past.points) {
        val index = (point.at.toLong() - past.since.toLong()) / step
        if (index in 0 until count) values[index.toInt()] = read(point)
    }
    return values.toList()
}

/** What belongs together, between times without a value. */
fun partsOf(values: List<Float?>): List<List<Pair<Int, Float>>> {
    val parts = mutableListOf(mutableListOf<Pair<Int, Float>>())
    values.forEachIndexed { index, value ->
        if (value != null) parts.last() += index to value else if (parts.last().isNotEmpty()) parts += mutableListOf<Pair<Int, Float>>()
    }
    return parts.filter { it.isNotEmpty() }
}

/** Value at the top of a graph, which is round in the unit that is shown. */
fun topOf(metric: PastMetric, highest: Float): Float {
    var (unit, least) = when (metric) {
        PastMetric.CPU, PastMetric.POWER -> return roundTop(highest, 10f)
        PastMetric.MEMORY -> 1024f * 1024f to 100f
        PastMetric.DISK, PastMetric.NETWORK -> 1024f to 10f
    }
    while (highest / unit >= 1000) {
        unit *= 1024
        least = 1f
    }
    return roundTop(highest / unit, least) * unit
}

private fun roundTop(highest: Float, least: Float): Float {
    val wanted = highest.coerceAtLeast(least)
    val step = 10f.pow(floor(log10(wanted)))
    return listOf(1f, 2f, 5f, 10f).map { it * step }.firstOrNull { it >= wanted } ?: wanted
}

fun amount(metric: PastMetric, value: Float, locale: Locale): String = when (metric) {
    PastMetric.CPU -> formatPercent(value, locale)
    PastMetric.MEMORY -> formatBytes(value.toLong(), locale)
    PastMetric.DISK, PastMetric.NETWORK -> "${formatBytes(value.toLong(), locale)}/s"
    PastMetric.POWER -> "%.0f W".format(locale, value)
}

/** Below a graph, where there is little room. */
private fun formatMark(at: Long, range: PastRange): String {
    val format = when (range) {
        PastRange.HOUR, PastRange.DAY -> "HH:mm"
        PastRange.WEEK, PastRange.MONTH -> "dd.MM"
        PastRange.YEAR -> "MM.yyyy"
    }
    return DateTimeFormatter.ofPattern(format, Locale.ROOT).format(Instant.ofEpochSecond(at).atZone(ZoneId.systemDefault()))
}
