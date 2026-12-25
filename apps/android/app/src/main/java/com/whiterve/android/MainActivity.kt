package com.whiterve.android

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

    override fun onStop() {
        super.onStop()
        model.saveSnapshot()
        lifecycleScope.launch { OverviewWidget.refresh(applicationContext) }
    }
}
