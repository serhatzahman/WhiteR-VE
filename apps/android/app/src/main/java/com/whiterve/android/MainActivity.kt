package com.whiterve.android

import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.appcompat.app.AppCompatActivity
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import com.whiterve.android.ui.App
import com.whiterve.android.ui.Guard
import com.whiterve.android.ui.LocalGuard
import com.whiterve.android.ui.theme.WhiteRTheme
import com.whiterve.android.ui.theme.isDark
import com.whiterve.android.widget.OverviewWidget
import kotlinx.coroutines.launch

class MainActivity : AppCompatActivity() {
    private val model: AppModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        follow(intent)
        setContent {
            val preferences by model.preferences.collectAsStateWithLifecycle()
            val isDark = isDark(preferences.theme)
            // Consoles are black in both themes.
            val areBarsDark = isDark || model.console != null
            LaunchedEffect(areBarsDark) {
                val style = SystemBarStyle.auto(Color.TRANSPARENT, Color.TRANSPARENT) { areBarsDark }
                enableEdgeToEdge(style, style)
            }
            WhiteRTheme(isDark, preferences.accent) {
                CompositionLocalProvider(LocalGuard provides remember { Guard(this) }) { App(model) }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        follow(intent)
    }

    /** Someone has tapped on a notification, which may be about another cluster. */
    private fun follow(intent: Intent) {
        intent.getStringExtra(CLUSTER)?.let(model::show)
        intent.removeExtra(CLUSTER)
    }

    override fun onStart() {
        super.onStart()
        (application as WhiteRApplication).listening.apply()
    }

    override fun onStop() {
        super.onStop()
        model.saveSnapshot()
        lifecycleScope.launch { OverviewWidget.refresh(applicationContext) }
    }

    companion object {
        const val CLUSTER = "cluster"
    }
}
