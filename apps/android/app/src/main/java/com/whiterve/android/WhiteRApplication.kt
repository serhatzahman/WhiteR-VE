package com.whiterve.android

import android.app.Application
import com.whiterve.android.data.PreferenceStore
import com.whiterve.android.data.TokenVault
import com.whiterve.android.notices.Listening

class WhiteRApplication : Application() {
    val preferences by lazy { PreferenceStore(this) }
    val vault by lazy { TokenVault(this) }
    val listening by lazy { Listening(this) }
}
