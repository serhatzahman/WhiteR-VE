package com.whiterve.android.widget

import android.content.Context
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.glance.ColorFilter
import androidx.glance.GlanceId
import androidx.glance.GlanceModifier
import androidx.glance.Image
import androidx.glance.ImageProvider
import androidx.glance.LocalContext
import androidx.glance.action.ActionParameters
import androidx.glance.action.actionStartActivity
import androidx.glance.action.clickable
import androidx.glance.appwidget.GlanceAppWidget
import androidx.glance.appwidget.GlanceAppWidgetReceiver
import androidx.glance.appwidget.action.ActionCallback
import androidx.glance.appwidget.action.actionRunCallback
import androidx.glance.appwidget.cornerRadius
import androidx.glance.appwidget.provideContent
import androidx.glance.appwidget.updateAll
import androidx.glance.background
import androidx.glance.color.ColorProvider
import androidx.glance.layout.Alignment
import androidx.glance.layout.Column
import androidx.glance.layout.Row
import androidx.glance.layout.Spacer
import androidx.glance.layout.fillMaxSize
import androidx.glance.layout.fillMaxWidth
import androidx.glance.layout.height
import androidx.glance.layout.padding
import androidx.glance.layout.size
import androidx.glance.layout.width
import androidx.glance.text.FontWeight
import androidx.glance.text.Text
import androidx.glance.text.TextStyle
import com.whiterve.android.MainActivity
import com.whiterve.android.R
import com.whiterve.android.WhiteRApplication
import com.whiterve.android.data.ThemeMode
import com.whiterve.android.ui.formatPercent
import com.whiterve.android.ui.formatTime
import com.whiterve.android.ui.theme.Tokens
import com.whiterve.android.ui.theme.tokens

/** The same four numbers as in the overview, without opening the app. */
class OverviewWidget : GlanceAppWidget() {
    override suspend fun provideGlance(context: Context, id: GlanceId) {
        val preferences = (context.applicationContext as WhiteRApplication).preferences.state.value
        val snapshot = SnapshotStore(context).load()
        // The widget follows the phone only if the app does.
        val (day, night) = when (preferences.theme) {
            ThemeMode.DARK -> true to true
            ThemeMode.LIGHT -> false to false
            ThemeMode.SYSTEM -> false to true
        }
        val colors = Colors(tokens(day, preferences.accent), tokens(night, preferences.accent))
        provideContent { Content(snapshot, colors) }
    }

    companion object {
        suspend fun refresh(context: Context) = OverviewWidget().updateAll(context)
    }
}

private class Colors(private val day: Tokens, private val night: Tokens) {
    fun of(choose: Tokens.() -> Color) = ColorProvider(day.choose(), night.choose())
}

@Composable
private fun Content(snapshot: Snapshot?, colors: Colors) {
    val context = LocalContext.current
    Column(
        GlanceModifier
            .fillMaxSize()
            .background(colors.of { canvas })
            .cornerRadius(16.dp)
            .clickable(actionStartActivity<MainActivity>())
            .padding(12.dp),
    ) {
        Row(GlanceModifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text(
                snapshot?.cluster ?: context.getString(R.string.app_name),
                GlanceModifier.defaultWeight(),
                TextStyle(colors.of { text }, 14.sp, FontWeight.Bold),
                maxLines = 1,
            )
            Image(
                ImageProvider(R.drawable.ic_refresh_cw),
                context.getString(R.string.retry),
                GlanceModifier.size(32.dp).padding(8.dp).clickable(actionRunCallback<RefreshAction>()),
                colorFilter = ColorFilter.tint(colors.of { muted }),
            )
        }
        if (snapshot == null) {
            Text(context.getString(R.string.widget_empty), style = TextStyle(colors.of { muted }, 12.sp))
            return@Column
        }
        Spacer(GlanceModifier.height(4.dp))
        Row(GlanceModifier.fillMaxWidth().defaultWeight(), verticalAlignment = Alignment.CenterVertically) {
            Kpi(context.getString(R.string.kpi_workloads), "${snapshot.running}/${snapshot.total}", colors, GlanceModifier.defaultWeight())
            Spacer(GlanceModifier.width(8.dp))
            Kpi(context.getString(R.string.kpi_cpu), percent(snapshot.cpuPct), colors, GlanceModifier.defaultWeight())
            Spacer(GlanceModifier.width(8.dp))
            Kpi(context.getString(R.string.kpi_memory), percent(snapshot.memoryPct), colors, GlanceModifier.defaultWeight())
        }
        Row(GlanceModifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text(
                context.getString(R.string.widget_time, formatTime(snapshot.millis)),
                GlanceModifier.defaultWeight(),
                TextStyle(colors.of { muted }, 11.sp),
                maxLines = 1,
            )
            if (snapshot.isolated > 0) {
                Text(context.getString(R.string.kpi_isolated, snapshot.isolated), style = TextStyle(colors.of { err }, 11.sp))
                Spacer(GlanceModifier.width(8.dp))
            }
            if (snapshot.openApprovals > 0) {
                Text(
                    context.getString(R.string.widget_approvals, snapshot.openApprovals),
                    style = TextStyle(colors.of { warn }, 11.sp, FontWeight.Bold),
                )
            }
        }
    }
}

private fun percent(value: Float?) = value?.let { formatPercent(it) } ?: "-"

@Composable
private fun Kpi(name: String, value: String, colors: Colors, modifier: GlanceModifier) = Column(modifier) {
    Text(name, style = TextStyle(colors.of { muted }, 11.sp), maxLines = 1)
    Text(value, style = TextStyle(colors.of { text }, 20.sp, FontWeight.Bold), maxLines = 1)
}

class RefreshAction : ActionCallback {
    override suspend fun onAction(context: Context, glanceId: GlanceId, parameters: ActionParameters) =
        SummaryWorker.runNow(context)
}

class OverviewWidgetReceiver : GlanceAppWidgetReceiver() {
    override val glanceAppWidget = OverviewWidget()

    override fun onEnabled(context: Context) {
        super.onEnabled(context)
        SummaryWorker.schedule(context)
    }

    /** Nobody asks the cluster for a widget that is not there. */
    override fun onDisabled(context: Context) {
        super.onDisabled(context)
        SummaryWorker.cancel(context)
    }
}
