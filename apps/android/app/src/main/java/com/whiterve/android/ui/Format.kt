package com.whiterve.android.ui

import java.time.Instant
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.DateTimeParseException
import java.time.format.FormatStyle
import java.util.Locale

/** In the units that people know from disks and memory, 1024 of the next smaller one each. */
fun formatBytes(bytes: Long, locale: Locale = Locale.getDefault()): String {
    var value = bytes.toDouble()
    var unit = 0
    while (value >= 1024 && unit < UNITS.lastIndex) {
        value /= 1024
        unit += 1
    }
    val digits = if (unit == 0 || value >= 100 || value % 1.0 == 0.0) 0 else 1
    return "%.${digits}f %s".format(locale, value, UNITS[unit])
}

private val UNITS = listOf("B", "KB", "MB", "GB", "TB", "PB")

fun formatPercent(percent: Float, locale: Locale = Locale.getDefault()): String {
    val number = "%.0f".format(locale, percent)
    // The sign comes first in Turkish.
    return if (locale.language == "tr") "%$number" else "$number%"
}

/** The local time of what the server has written. */
fun formatTime(utc: String, zone: ZoneId = ZoneId.systemDefault(), locale: Locale = Locale.getDefault()): String = try {
    format(OffsetDateTime.parse(utc).toInstant(), zone, locale)
} catch (_: DateTimeParseException) {
    utc
}

fun formatTime(millis: Long): String = format(Instant.ofEpochMilli(millis), ZoneId.systemDefault(), Locale.getDefault())

private fun format(time: Instant, zone: ZoneId, locale: Locale): String {
    val format = DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT).withLocale(locale)
    return format.format(time.atZone(zone))
}
