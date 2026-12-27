package com.whiterve.android.ui

import androidx.annotation.DrawableRes
import androidx.annotation.StringRes
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.Page
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.StoreApp
import com.whiterve.android.bridge.StoreInstallation
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.bridge.Wording
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

/** Icons of what they are about, because the logos belong to others. */
enum class Category(@param:StringRes val label: Int, @param:DrawableRes val icon: Int) {
    FILES(R.string.apps_files, R.drawable.ic_cloud),
    PHOTOS(R.string.apps_photos, R.drawable.ic_images),
    MEDIA(R.string.apps_media, R.drawable.ic_clapperboard),
    HOME(R.string.apps_home, R.drawable.ic_house),
    SECURITY(R.string.apps_security, R.drawable.ic_key_round),
    DOCUMENTS(R.string.apps_documents, R.drawable.ic_file_text),
    NEWS(R.string.apps_news, R.drawable.ic_newspaper),
    WEBSITES(R.string.apps_websites, R.drawable.ic_globe),
    DEVELOPMENT(R.string.apps_development, R.drawable.ic_git_branch),
    MONITORING(R.string.apps_monitoring, R.drawable.ic_chart_line),
    AUTOMATION(R.string.apps_automation, R.drawable.ic_workflow),
    GAMES(R.string.apps_games, R.drawable.ic_gamepad_2),
    OTHER(R.string.apps_other, R.drawable.ic_boxes);

    companion object {
        /** The server may know more of them than this app. */
        fun of(name: String) = entries.find { it.name.equals(name, ignoreCase = true) } ?: OTHER
    }
}

val StoreApp.kind get() = Category.of(category)

/** In the language of the phone. */
@Composable
fun words(wording: Wording): String =
    if (LocalConfiguration.current.locales[0].language == "tr") wording.tr else wording.en

/** Without a browser, nothing happens. */
@Composable
fun rememberBrowser(): (String) -> Unit {
    val handler = LocalUriHandler.current
    return remember(handler) {
        { address ->
            try {
                handler.openUri(address)
            } catch (_: IllegalArgumentException) {
            }
        }
    }
}

@Composable
fun AppsTab(model: AppModel, session: Session) {
    var category by rememberSaveable { mutableStateOf<Category?>(null) }
    val apps = session.apps.value.orEmpty()
    val installed = session.installed.value.orEmpty()
    val shown = apps.filter { category == null || it.kind == category }
    Refreshed(session, setOf(Topic.APPS, Topic.INSTALLED, Topic.WORKLOADS)) {
        if (installed.isNotEmpty()) {
            item(key = "installed") { Heading(stringResource(R.string.apps_installed), R.drawable.ic_circle_check) }
            items(installed.size, key = { "vm-${installed[it].vmid}" }) { index ->
                val known = installed[index]
                InstalledCard(model, session, known, apps.find { it.id == known.app })
            }
        }
        item(key = "store") {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Heading(stringResource(R.string.apps_store), R.drawable.ic_store)
                val used = Category.entries.filter { one -> apps.any { it.kind == one } }
                val all = listOf<Pair<Category?, String>>(null to stringResource(R.string.filter_all))
                Pills(all + used.map { it to stringResource(it.label) }, category) { category = it }
                Trouble(session.apps.problem)
            }
        }
        items(shown.size, key = { shown[it].id }) { StoreCard(model, session, shown[it]) }
    }
}

@Composable
private fun InstalledCard(model: AppModel, session: Session, known: StoreInstallation, app: StoreApp?) {
    val workload = session.workload(known.vmid) ?: return
    val open = rememberBrowser()
    Card(onClick = { model.page = Page.Workload(known.vmid) }) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Picture((app?.kind ?: Category.OTHER).icon, Modifier.size(20.dp), WhiteR.colors.secondary)
            Column(Modifier.weight(1f)) {
                Text(workload.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                known.links.forEach { Muted(it.address, lines = 1) }
            }
            Badge(name(workload.status), color(workload.status, WhiteR.colors))
        }
        val pages = known.links.filter { it.isPage }
        if (pages.isNotEmpty()) {
            Row(Modifier.fillMaxWidth().padding(top = 10.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                pages.forEach { link ->
                    val label = link.name?.let { words(it) } ?: stringResource(R.string.apps_open)
                    Secondary(label, Modifier.weight(1f), R.drawable.ic_external_link, enabled = workload.isRunning) {
                        open(link.address)
                    }
                }
            }
        }
    }
}

@Composable
private fun StoreCard(model: AppModel, session: Session, app: StoreApp) = Card {
    val open = rememberBrowser()
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Picture(app.kind.icon, Modifier.size(24.dp), WhiteR.colors.accent)
        Column(Modifier.weight(1f)) {
            Text(app.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Muted(stringResource(app.kind.label))
        }
        Tool(R.drawable.ic_external_link, "${app.name}: ${stringResource(R.string.apps_website)}") { open(app.website) }
    }
    Muted(words(app.about), Modifier.padding(top = 6.dp, bottom = 8.dp), WhiteR.colors.secondary)
    Row(verticalAlignment = Alignment.CenterVertically) {
        Muted(stringResource(R.string.apps_size, formatBytes(app.memory.toLong()), app.diskGib.toInt()), Modifier.weight(1f))
        if (session.canOperate) {
            Primary(stringResource(R.string.apps_install), icon = R.drawable.ic_download) { model.page = Page.Install(app) }
        }
    }
}

/** The services start again with the newest images. */
@Composable
fun UpdateQuestion(model: AppModel, session: Session, workload: WorkloadItem, onClose: () -> Unit) {
    val title = stringResource(R.string.job_update, workload.name)
    Question(title, stringResource(R.string.apps_update), onClose, onConfirm = {
        model.run(session, title, Action.UpdateStack(workload.vmid))
        onClose()
    }) {
        Muted(stringResource(R.string.apps_update_hint))
    }
}
