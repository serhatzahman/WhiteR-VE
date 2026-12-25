package com.whiterve.android

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import com.whiterve.android.ui.WhiteRApp
import com.whiterve.android.ui.theme.WhiteRTheme

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            WhiteRTheme {
                WhiteRApp()
            }
        }
    }
}
