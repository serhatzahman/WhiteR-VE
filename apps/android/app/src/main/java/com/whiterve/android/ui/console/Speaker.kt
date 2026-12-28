package com.whiterve.android.ui.console

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import com.whiterve.android.bridge.ScreenConsole
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import kotlinx.coroutines.yield

private const val RATE = 48_000

/** Stereo with 16 bits. */
private const val FRAME_BYTES = 4

/** Plays what the guest plays, until it is cancelled. */
suspend fun ScreenConsole.playSound(): Unit = withContext(Dispatchers.IO) {
    val format = AudioFormat.Builder()
        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
        .setSampleRate(RATE)
        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
        .build()
    val usage = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_MEDIA)
        .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
        .build()
    val least = AudioTrack.getMinBufferSize(RATE, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT)
    val track = AudioTrack.Builder()
        .setAudioFormat(format)
        .setAudioAttributes(usage)
        // A tenth of a second.
        .setBufferSizeInBytes(maxOf(least, RATE / 10 * FRAME_BYTES))
        .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
        .build()
    listen(true)
    try {
        track.play()
        while (true) {
            val samples = takeSound()
            // Writing takes as long as playing, once the buffer is full.
            if (samples.isEmpty()) delay(10.milliseconds) else track.write(samples, 0, samples.size)
            // Someone may have turned it off.
            yield()
        }
    } finally {
        listen(false)
        track.release()
    }
}
