package com.whiterve.android.ui

import androidx.compose.foundation.layout.offset
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.Rights
import com.whiterve.android.bridge.Role
import com.whiterve.android.bridge.Upkeep
import com.whiterve.android.bridge.User
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

const val EVERY_PROJECT = "*"

/** The server does not take shorter ones. */
const val SHORTEST_PASSWORD = 8

private val topics = setOf(Topic.USERS, Topic.WORKLOADS)

/** Who may log in, and what they may do. */
@Composable
fun UsersPage(model: AppModel, session: Session, onBack: () -> Unit) = Refreshed(session, topics) {
    item(key = "head") { SubpageHead(stringResource(R.string.users), null, onBack) }
    item(key = "users") {
        var isAdding by rememberSaveable { mutableStateOf(false) }
        Card(
            title = stringResource(R.string.users),
            right = { Tool(R.drawable.ic_plus, stringResource(R.string.user_add), Modifier.slim()) { isAdding = true } },
        ) {
            Trouble(session.users.problem)
            if (session.users.value == null && session.users.problem == null) Muted(stringResource(R.string.loading))
            session.users.value.orEmpty().forEachIndexed { index, user ->
                if (index > 0) Line()
                UserEntry(model, session, user)
            }
        }
        if (isAdding) AddQuestion(model, session) { isAdding = false }
    }
}

private enum class About { ACCESS, PASSWORD, DISABLE }

@Composable
private fun UserEntry(model: AppModel, session: Session, user: User) {
    var asked by rememberSaveable(user.username) { mutableStateOf<About?>(null) }
    val isSelf = user.username == session.saved.username
    val places = when {
        user.role == Role.ADMIN -> null
        EVERY_PROJECT in user.projects -> stringResource(R.string.all_projects)
        else -> user.projects.joinToString().ifEmpty { null }
    }
    val factor = stringResource(R.string.user_has_factor).takeIf { user.hasSecondFactor }
    val enable = "${stringResource(R.string.user_enable)}: ${user.username}"
    Entry(
        user.username,
        detail = listOfNotNull(stringResource(user.role.label), places, factor).joinToString(" \u00B7 "),
        left = { Symbol(R.drawable.ic_user) },
    ) {
        if (user.disabled) Condition(stringResource(R.string.user_disabled), WhiteR.colors.muted)
        if (isSelf) {
            // Nobody can lock themselves out.
            Badge(stringResource(R.string.user_you))
        } else {
            val change = listOf(
                Choice(stringResource(R.string.user_access), R.drawable.ic_pencil) { asked = About.ACCESS },
                Choice(stringResource(R.string.user_reset), R.drawable.ic_key_round) { asked = About.PASSWORD },
            )
            val access = if (user.disabled) {
                Choice(stringResource(R.string.user_enable), R.drawable.ic_circle_check) {
                    val what = Upkeep.ChangeUser(user.username, Rights(user.role, user.projects), false)
                    model.run(session, enable, Action.Upkeep(what), setOf(Topic.USERS))
                }
            } else {
                Choice(stringResource(R.string.user_disable), R.drawable.ic_ban, isDangerous = true) { asked = About.DISABLE }
            }
            More("${stringResource(R.string.more)}: ${user.username}", listOf(change, listOf(access)), Modifier.offset(x = 12.dp))
        }
    }
    val close = { asked = null }
    when (asked) {
        About.ACCESS -> AccessQuestion(model, session, user, close)
        About.PASSWORD -> ResetQuestion(model, session, user, close)
        About.DISABLE -> DisableQuestion(model, session, user, close)
        null -> {}
    }
}

/** What someone has chosen so far. */
private class Chosen(rights: Rights) {
    var role by mutableStateOf(rights.role)
    var isEverywhere by mutableStateOf(EVERY_PROJECT in rights.projects)
    var projects by mutableStateOf(rights.projects.filter { it != EVERY_PROJECT }.toSet())

    val isComplete get() = role == Role.ADMIN || isEverywhere || projects.isNotEmpty()

    fun rights() = Rights(role, if (isEverywhere) listOf(EVERY_PROJECT) else projects.sorted())
}

@Composable
private fun RightsFields(session: Session, chosen: Chosen) {
    val roles = listOf(Role.OPERATOR, Role.READ_ONLY, Role.ADMIN)
    Chooser(stringResource(R.string.role), roles.map { it to stringResource(it.label) }, chosen.role) { chosen.role = it }
    if (chosen.role == Role.ADMIN) return
    Toggle(stringResource(R.string.all_projects), chosen.isEverywhere) { chosen.isEverywhere = it }
    if (!chosen.isEverywhere) {
        val projects = (session.projects + chosen.projects).distinct().sorted()
        Several(stringResource(R.string.project), projects, chosen.projects) { chosen.projects = it }
    }
}

@Composable
private fun AddQuestion(model: AppModel, session: Session, onClose: () -> Unit) {
    var name by rememberSaveable { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    val chosen = remember { Chosen(Rights(Role.OPERATOR, emptyList())) }
    val confirm = rememberConfirmation()
    val title = stringResource(R.string.user_add)
    val isComplete = name.isNotBlank() && password.length >= SHORTEST_PASSWORD && chosen.isComplete
    Question(title, stringResource(R.string.create), onClose, canConfirm = isComplete, onConfirm = {
        confirm(title) {
            val what = Upkeep.AddUser(name.trim(), password, chosen.rights())
            model.run(session, "$title: ${name.trim()}", Action.Upkeep(what), setOf(Topic.USERS))
            onClose()
        }
    }) {
        Field(stringResource(R.string.username), name) { name = it }
        Field(
            stringResource(R.string.password),
            password,
            hint = stringResource(R.string.user_password_hint),
            keyboard = KeyboardType.Password,
            isLast = true,
        ) { password = it }
        RightsFields(session, chosen)
    }
}

@Composable
private fun AccessQuestion(model: AppModel, session: Session, user: User, onClose: () -> Unit) {
    val chosen = remember { Chosen(Rights(user.role, user.projects)) }
    val confirm = rememberConfirmation()
    val title = "${stringResource(R.string.user_access)}: ${user.username}"
    Question(title, stringResource(R.string.save), onClose, canConfirm = chosen.isComplete, onConfirm = {
        confirm(title) {
            val what = Upkeep.ChangeUser(user.username, chosen.rights(), user.disabled)
            model.run(session, title, Action.Upkeep(what), setOf(Topic.USERS))
            onClose()
        }
    }) {
        Muted(stringResource(R.string.user_change_note))
        RightsFields(session, chosen)
    }
}

@Composable
private fun ResetQuestion(model: AppModel, session: Session, user: User, onClose: () -> Unit) {
    var password by remember { mutableStateOf("") }
    var isForgotten by rememberSaveable { mutableStateOf(false) }
    val confirm = rememberConfirmation()
    val title = "${stringResource(R.string.user_reset)}: ${user.username}"
    Question(title, stringResource(R.string.user_reset), onClose, canConfirm = password.length >= SHORTEST_PASSWORD, onConfirm = {
        confirm(title) {
            val what = Upkeep.ResetPassword(user.username, password, isForgotten)
            model.run(session, title, Action.Upkeep(what), setOf(Topic.USERS))
            onClose()
        }
    }) {
        Muted(stringResource(R.string.user_reset_note))
        Field(
            stringResource(R.string.password_new),
            password,
            hint = stringResource(R.string.user_password_hint),
            keyboard = KeyboardType.Password,
            isLast = true,
        ) { password = it }
        if (user.hasSecondFactor) {
            Toggle(stringResource(R.string.user_forget_factor), isForgotten, hint = stringResource(R.string.user_forget_factor_hint)) {
                isForgotten = it
            }
        }
    }
}

@Composable
private fun DisableQuestion(model: AppModel, session: Session, user: User, onClose: () -> Unit) {
    val confirm = rememberConfirmation()
    val title = "${stringResource(R.string.user_disable)}: ${user.username}"
    Question(title, stringResource(R.string.user_disable), onClose, isDangerous = true, onConfirm = {
        confirm(title) {
            val what = Upkeep.ChangeUser(user.username, Rights(user.role, user.projects), true)
            model.run(session, title, Action.Upkeep(what), setOf(Topic.USERS))
            onClose()
        }
    }) { Text(stringResource(R.string.user_disable_note)) }
}
