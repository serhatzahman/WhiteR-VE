package com.whiterve.android.ui

import androidx.annotation.DrawableRes
import androidx.annotation.StringRes
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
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
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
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
    Refreshed(session, setOf(Topic.APPS, Topic.INSTALLED, Topic.APP_UPDATES, Topic.WORKLOADS)) {
        item(key = "head") { Verdict(session, installed) }
        if (installed.isNotEmpty()) {
            item(key = "installed") {
                Card(title = stringResource(R.string.apps_installed)) {
                    installed.forEachIndexed { index, known ->
                        if (index > 0) Line()
                        InstalledEntry(model, session, known, apps.find { it.id == known.app })
                    }
                }
            }
        }
        item(key = "store") {
            Card(title = stringResource(R.string.apps_store)) {
                val used = Category.entries.filter { one -> apps.any { it.kind == one } }
                val all = listOf<Pair<Category?, String>>(null to stringResource(R.string.filter_all))
                Segments(all + used.map { it to stringResource(it.label) }, category, Modifier.padding(bottom = 6.dp)) { category = it }
                Trouble(session.apps.problem)
                shown.forEachIndexed { index, app ->
                    if (index > 0) Line()
                    StoreEntry(model, session, app)
                }
            }
        }
    }
}

/** The page says what goes on in place of its name. */
@Composable
private fun Verdict(session: Session, installed: List<StoreInstallation>) {
    if (installed.isEmpty()) {
        PageHead(stringResource(if (session.installed.value == null) R.string.tab_apps else R.string.apps_verdict_none))
        return
    }
    val updates = session.appUpdates.value.orEmpty().count { update -> installed.any { it.vmid == update.vmid } }
    val about = if (updates == 0) {
        stringResource(R.string.apps_verdict_current)
    } else {
        pluralStringResource(R.plurals.apps_verdict_updates, updates, updates)
    }
    PageHead(pluralStringResource(R.plurals.apps_verdict, installed.size, installed.size), about)
}

@Composable
private fun InstalledEntry(model: AppModel, session: Session, known: StoreInstallation, app: StoreApp?) {
    val workload = session.workload(known.vmid) ?: return
    val open = rememberBrowser()
    Row(
        Modifier.fillMaxWidth().clickable { model.page = Page.Workload(known.vmid) }.padding(vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Sign((app?.kind ?: Category.OTHER).icon)
        Column(Modifier.weight(1f)) {
            Text(workload.name, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
            known.links.forEach { Muted(it.address, lines = 1) }
            Condition(name(workload.status), color(workload.status, WhiteR.colors), Modifier.padding(top = 6.dp))
            if (session.appUpdates.value.orEmpty().any { it.vmid == known.vmid }) {
                NewVersion(model, session, workload, Modifier.padding(top = 4.dp))
            }
        }
        val pages = known.links.filter { it.isPage }
        if (!workload.isRunning || pages.isEmpty()) return@Row
        val title = stringResource(R.string.apps_open)
        if (pages.size == 1) {
            Secondary(title, icon = R.drawable.ic_external_link) { open(pages.first().address) }
        } else {
            val choices = pages.map { link ->
                Choice(link.name?.let { words(it) } ?: link.address, R.drawable.ic_external_link) { open(link.address) }
            }
            More("${workload.name}: $title", listOf(choices))
        }
    }
}

@Composable
private fun StoreEntry(model: AppModel, session: Session, app: StoreApp) = Row(
    Modifier.fillMaxWidth().padding(vertical = 10.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(12.dp),
) {
    Sign(app.kind.icon)
    Column(Modifier.weight(1f)) {
        Text(app.name, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Text(words(app.about), color = WhiteR.colors.secondary, style = MaterialTheme.typography.bodySmall)
        Muted(stringResource(R.string.apps_size, formatBytes(app.memory.toLong()), app.diskGib.toInt()))
    }
    if (session.canOperate) {
        val title = stringResource(R.string.apps_install)
        val about = "$title: ${app.name}"
        Secondary(title, Modifier.semantics { contentDescription = about }) { model.page = Page.Install(app) }
    } else {
        Website(app)
    }
}

/** Where the people who make the app tell more about it. */
@Composable
fun Website(app: StoreApp) {
    val open = rememberBrowser()
    Tool(R.drawable.ic_external_link, "${app.name}: ${stringResource(R.string.apps_website)}") { open(app.website) }
}

/** Whoever may do it only has to tap it. */
@Composable
private fun NewVersion(model: AppModel, session: Session, workload: WorkloadItem, modifier: Modifier) {
    var isAsking by rememberSaveable { mutableStateOf(false) }
    if (session.canOperate && workload.isRunning) {
        Secondary(stringResource(R.string.apps_new_version), modifier, icon = R.drawable.ic_refresh_cw) { isAsking = true }
    } else {
        Muted(stringResource(R.string.apps_new_version), modifier)
    }
    if (isAsking) UpdateQuestion(model, session, workload) { isAsking = false }
}

/** The services start again with the newest images. */
@Composable
fun UpdateQuestion(model: AppModel, session: Session, workload: WorkloadItem, onClose: () -> Unit) {
    val title = stringResource(R.string.job_update, workload.name)
    var isSafe by rememberSaveable { mutableStateOf(true) }
    val update = session.appUpdates.value.orEmpty().find { it.vmid == workload.vmid }
    Question(title, stringResource(R.string.apps_update), onClose, onConfirm = {
        model.run(session, title, Action.UpdateStack(workload.vmid, isSafe), Topic.OVERVIEW + Topic.APP_UPDATES)
        onClose()
    }) {
        update?.let { Text(stringResource(R.string.apps_newer, it.services.joinToString()), style = MaterialTheme.typography.bodyMedium) }
        Muted(stringResource(R.string.apps_update_hint))
        Toggle(stringResource(R.string.apps_update_safe), isSafe, hint = stringResource(R.string.apps_update_safe_hint)) { isSafe = it }
    }
}
