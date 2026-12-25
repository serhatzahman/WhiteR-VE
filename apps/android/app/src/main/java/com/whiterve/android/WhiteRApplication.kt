package com.whiterve.android

import android.app.Application
import com.whiterve.android.data.PreferenceStore
import com.whiterve.android.data.TokenVault

class WhiteRApplication : Application() {
    val preferences by lazy { PreferenceStore(this) }
    val vault by lazy { TokenVault(this) }
}
