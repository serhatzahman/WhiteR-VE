package com.whiterve.android.ui

import android.content.ClipData
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.toClipEntry
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.whiterve.android.R
import com.whiterve.android.ui.theme.Mono
import com.whiterve.android.ui.theme.WhiteR
import kotlinx.coroutines.launch

/** A sign-in that goes on in the browser, which asks for the code at its end. */
@Composable
fun BrowserQuestion(url: String, code: String, onClose: () -> Unit) {
    var isOpen by remember { mutableStateOf(false) }
    val open = rememberBrowser()
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    Question(stringResource(R.string.sso), stringResource(R.string.sso_open), onClose, onConfirm = {
        isOpen = true
        scope.launch {
            clipboard.setClipEntry(ClipData.newPlainText("", code).toClipEntry())
            open(url)
        }
    }) {
        Text(
            code,
            Modifier.fillMaxWidth().padding(vertical = 8.dp),
            style = TextStyle(WhiteR.colors.text, fontFamily = Mono, fontSize = 28.sp, letterSpacing = 3.sp, textAlign = TextAlign.Center),
        )
        Text(stringResource(R.string.sso_code_note))
        Muted(stringResource(R.string.sso_copied))
        if (isOpen) Remark(stringResource(R.string.sso_waiting), WhiteR.colors.warn)
    }
}
