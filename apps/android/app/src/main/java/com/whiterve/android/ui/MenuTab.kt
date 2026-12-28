package com.whiterve.android.ui

import androidx.annotation.DrawableRes
import androidx.annotation.StringRes
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Role
import com.whiterve.android.data.Session
import com.whiterve.android.ui.theme.WhiteR
import com.whiterve.android.ui.topology.TopologyPage

/** What is not needed often enough for a place of its own at the bottom. */
enum class MenuPage(@param:StringRes val label: Int, @param:StringRes val about: Int, @param:DrawableRes val icon: Int) {
    TOPOLOGY(R.string.topology, R.string.menu_topology, R.drawable.ic_waypoints),
    HOSTS(R.string.hosts, R.string.menu_hosts, R.drawable.ic_server),
    FOLDERS(R.string.shares, R.string.menu_shares, R.drawable.ic_folder_open),
    USERS(R.string.users, R.string.menu_users, R.drawable.ic_users),
    ASSISTANTS(R.string.assistants, R.string.menu_assistants, R.drawable.ic_bot),
    SETTINGS(R.string.tab_settings, R.string.menu_settings, R.drawable.ic_settings),
}

val Role.label
    get() = when (this) {
        Role.ADMIN -> R.string.role_admin
        Role.OPERATOR -> R.string.role_operator
        Role.READ_ONLY -> R.string.role_read_only
    }

@Composable
fun MenuTab(model: AppModel, session: Session, page: MenuPage?) {
    val back = { model.menu = null }
    when (page) {
        MenuPage.TOPOLOGY -> TopologyPage(model, session, back)
        MenuPage.HOSTS -> HostsPage(model, session, back)
        MenuPage.FOLDERS -> FoldersPage(model, session, back)
        MenuPage.USERS -> UsersPage(model, session, back)
        MenuPage.ASSISTANTS -> AssistantsPage(model, session, back)
        MenuPage.SETTINGS -> SettingsPage(model, session, back)
        null -> Menu(model, session)
    }
}

@Composable
private fun Menu(model: AppModel, session: Session) = Refreshed(session, emptySet()) {
    item(key = "head") {
        PageHead(session.saved.username, "${stringResource(session.saved.role.label)} \u00B7 ${session.state.value?.name ?: session.saved.name}")
    }
    item(key = "pages") {
        Card(padding = PaddingValues(0.dp)) {
            MenuPage.entries.filter { it != MenuPage.USERS || session.isAdmin }.forEachIndexed { index, page ->
                if (index > 0) Line()
                Way(page.icon, stringResource(page.label), stringResource(page.about)) { model.menu = page }
            }
        }
    }
    item(key = "leave") {
        Card(padding = PaddingValues(0.dp)) { Way(R.drawable.ic_log_out, stringResource(R.string.log_out), null, model::logOut) }
    }
    item(key = "more") { Muted(stringResource(R.string.menu_more)) }
}

@Composable
private fun Way(icon: Int, title: String, about: String?, onClick: () -> Unit) = Row(
    Modifier.fillMaxWidth().clickable(onClick = onClick).heightIn(min = 64.dp).padding(horizontal = 16.dp, vertical = 12.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(14.dp),
) {
    Symbol(icon)
    Column(Modifier.weight(1f)) {
        Text(title, style = MaterialTheme.typography.titleSmall)
        about?.let { Muted(it) }
    }
    if (about != null) Picture(R.drawable.ic_chevron_right, tint = WhiteR.colors.muted)
}
