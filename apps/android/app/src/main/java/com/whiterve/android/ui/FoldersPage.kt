package com.whiterve.android.ui

import android.content.ClipData
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.toClipEntry
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.DriveAccount
import com.whiterve.android.bridge.SharedFolder
import com.whiterve.android.bridge.Upkeep
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR
import kotlinx.coroutines.launch

private val topics = setOf(Topic.FOLDERS, Topic.DRIVE_ACCOUNTS, Topic.WORKLOADS)

/** Folders of the hosts that applications and other computers use. */
@Composable
fun FoldersPage(model: AppModel, session: Session, onBack: () -> Unit) = Refreshed(session, topics) {
    item(key = "head") { SubpageHead(stringResource(R.string.shares), null, onBack) }
    item(key = "folders") { FoldersCard(model, session) }
    if (session.isAdmin) item(key = "accounts") { AccountsCard(model, session) }
}

@Composable
private fun FoldersCard(model: AppModel, session: Session) {
    var isAdding by rememberSaveable { mutableStateOf(false) }
    val folders = session.folders.value.orEmpty().filter { session.project == null || it.project == session.project }
    Card(
        title = stringResource(R.string.shares),
        right = { if (session.isAdmin) Tool(R.drawable.ic_plus, stringResource(R.string.share_add), Modifier.slim()) { isAdding = true } },
    ) {
        Muted(stringResource(R.string.shares_note), Modifier.padding(bottom = 6.dp))
        Trouble(session.folders.problem)
        if (session.folders.value != null && folders.isEmpty()) Muted(stringResource(R.string.shares_empty), Modifier.padding(top = 4.dp))
        folders.forEachIndexed { index, folder ->
            if (index > 0) Line()
            FolderEntry(model, session, folder)
        }
    }
    if (isAdding) FolderQuestion(model, session, null) { isAdding = false }
}

/** Name or address in the address of a server. */
fun hostOf(address: String): String {
    val rest = address.substringAfter("://").substringBefore('/')
    return if (rest.startsWith('[')) rest.drop(1).substringBefore(']') else rest.substringBefore(':')
}

@Composable
private fun FolderEntry(model: AppModel, session: Session, folder: SharedFolder) {
    var isEditing by rememberSaveable("${folder.host}/${folder.name}") { mutableStateOf(false) }
    var isRemoving by rememberSaveable("${folder.host}/${folder.name}") { mutableStateOf(false) }
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    val isDrive = folder.accounts.isNotEmpty()
    val people = folder.accounts.joinToString().takeIf { isDrive }?.let {
        if (folder.readOnly) "$it (${stringResource(R.string.role_read_only)})" else it
    }
    val users = folder.usedBy.mapNotNull { session.workload(it)?.name }
    val usedBy = "${stringResource(R.string.share_used_by)}: ${users.joinToString()}".takeIf { users.isNotEmpty() }
    val host = folder.host.takeIf { session.hosts.size > 1 }
    Entry(
        folder.name,
        detail = listOfNotNull(listOfNotNull(folder.path, host).joinToString(" \u00B7 "), people, usedBy).joinToString("\n"),
        left = { Symbol(R.drawable.ic_folder_open) },
        below = {
            Condition(
                stringResource(if (isDrive) R.string.share_is_drive else R.string.share_internal),
                if (isDrive) WhiteR.colors.ok else WhiteR.colors.muted,
                Modifier.padding(top = 6.dp),
            )
        },
    ) {
        // With several hosts, each one has drives of its own.
        val address = "smb://${host ?: hostOf(session.cluster.address())}/${folder.name}"
        val copy = Choice(stringResource(R.string.share_address, address), R.drawable.ic_copy) {
            scope.launch { clipboard.setClipEntry(ClipData.newPlainText(folder.name, address).toClipEntry()) }
        }
        val change = Choice(stringResource(R.string.edit), R.drawable.ic_pencil) { isEditing = true }
        // Applications would lose their files.
        val remove = Choice(stringResource(R.string.remove), R.drawable.ic_trash_2, isDangerous = true) { isRemoving = true }
        More(
            "${stringResource(R.string.more)}: ${folder.name}",
            listOf(
                listOfNotNull(copy.takeIf { isDrive }, change.takeIf { session.isAdmin }),
                listOfNotNull(remove.takeIf { session.isAdmin && folder.usedBy.isEmpty() }),
            ),
        )
    }
    if (isEditing) FolderQuestion(model, session, folder) { isEditing = false }
    if (isRemoving) {
        val title = "${stringResource(R.string.remove)}: ${folder.name}"
        val confirm = rememberConfirmation()
        Question(title, stringResource(R.string.remove), { isRemoving = false }, isDangerous = true, onConfirm = {
            confirm(title) {
                model.run(session, title, Action.Upkeep(Upkeep.DeleteFolder(folder.host, folder.name)), topics)
                isRemoving = false
            }
        }) { Text(stringResource(R.string.share_remove_note)) }
    }
}

/** The server takes the same ones for folders and for the accounts of the network drives. */
fun isShareName(name: String) = Regex("[a-z][a-z0-9_-]{0,23}").matches(name)

@Composable
private fun FolderQuestion(model: AppModel, session: Session, known: SharedFolder?, onClose: () -> Unit) {
    val hosts = session.hosts.map { it.name }
    val projects = session.projects
    var name by rememberSaveable { mutableStateOf(known?.name.orEmpty()) }
    var project by rememberSaveable { mutableStateOf(known?.project ?: projects.singleOrNull()) }
    var host by rememberSaveable { mutableStateOf(known?.host ?: hosts.firstOrNull()) }
    var path by rememberSaveable { mutableStateOf(known?.path.orEmpty()) }
    var isOpen by rememberSaveable { mutableStateOf(false) }
    var accounts by remember { mutableStateOf(known?.accounts.orEmpty().toSet()) }
    var isReadOnly by rememberSaveable { mutableStateOf(known?.readOnly ?: false) }
    val isNamed = isShareName(name)
    val add = stringResource(R.string.share_add)
    val title = known?.let { "${stringResource(R.string.share_edit)}: ${it.name}" } ?: add
    val chosen = project
    Question(
        title,
        stringResource(if (known == null) R.string.create else R.string.save),
        onClose,
        canConfirm = isNamed && chosen != null,
        onConfirm = {
            if (chosen != null) {
                val folder = path.trim().ifEmpty { null }
                val what = Upkeep.SaveFolder(host, name, chosen, folder, isOpen && folder != null, accounts.sorted(), isReadOnly)
                model.run(session, if (known == null) "$add: $name" else title, Action.Upkeep(what), topics)
                onClose()
            }
        },
    ) {
        if (known == null) {
            Muted(stringResource(R.string.share_note))
            val hint = stringResource(R.string.share_name_hint)
            Field(stringResource(R.string.name), name, hint = hint, problem = hint.takeIf { name.isNotEmpty() && !isNamed }) { name = it.trim() }
            Chooser(stringResource(R.string.project), projects.map { it to it }, project) { project = it }
            if (hosts.size > 1) {
                Chooser(stringResource(R.string.host), hosts.map { it to it }, host) {
                    host = it
                    accounts = emptySet()
                }
            }
            Field(
                stringResource(R.string.share_path),
                path,
                hint = stringResource(R.string.share_path_hint),
                placeholder = "/mnt/films",
                isLast = true,
            ) { path = it }
            if (path.isNotBlank()) {
                Toggle(stringResource(R.string.share_open), isOpen, hint = stringResource(R.string.share_open_hint)) { isOpen = it }
            }
        }
        // Those of another host cannot open it.
        val offered = session.driveAccounts.value.orEmpty().filter { it.host == host }.map { it.name }
        if (offered.isNotEmpty()) {
            Several(stringResource(R.string.share_accounts), offered, accounts, hint = stringResource(R.string.share_accounts_hint)) {
                accounts = it
            }
        }
        if (accounts.isNotEmpty()) Toggle(stringResource(R.string.share_read_only), isReadOnly) { isReadOnly = it }
    }
}

@Composable
private fun AccountsCard(model: AppModel, session: Session) {
    var isAdding by rememberSaveable { mutableStateOf(false) }
    val accounts = session.driveAccounts.value
    Card(
        title = stringResource(R.string.share_accounts),
        right = { Tool(R.drawable.ic_plus, stringResource(R.string.share_account_add), Modifier.slim()) { isAdding = true } },
    ) {
        Muted(stringResource(R.string.share_account_note), Modifier.padding(bottom = 6.dp))
        Trouble(session.driveAccounts.problem)
        if (accounts?.isEmpty() == true) Muted(stringResource(R.string.share_accounts_empty), Modifier.padding(top = 4.dp))
        accounts.orEmpty().forEachIndexed { index, account ->
            if (index > 0) Line()
            AccountEntry(model, session, account)
        }
    }
    if (isAdding) AccountQuestion(model, session, null) { isAdding = false }
}

@Composable
private fun AccountEntry(model: AppModel, session: Session, account: DriveAccount) {
    var isChanging by rememberSaveable("${account.host}/${account.name}") { mutableStateOf(false) }
    var isRemoving by rememberSaveable("${account.host}/${account.name}") { mutableStateOf(false) }
    Entry(account.name, detail = account.host.takeIf { session.hosts.size > 1 }, left = { Symbol(R.drawable.ic_user) }) {
        Tool(R.drawable.ic_key_round, "${stringResource(R.string.change_password)}: ${account.name}") { isChanging = true }
        Tool(R.drawable.ic_trash_2, "${stringResource(R.string.remove)}: ${account.name}") { isRemoving = true }
    }
    if (isChanging) AccountQuestion(model, session, account) { isChanging = false }
    if (isRemoving) {
        val title = "${stringResource(R.string.remove)}: ${account.name}"
        Question(title, stringResource(R.string.remove), { isRemoving = false }, isDangerous = true, onConfirm = {
            model.run(session, title, Action.Upkeep(Upkeep.DeleteDriveAccount(account.host, account.name)), topics)
            isRemoving = false
        }) { Text(stringResource(R.string.share_account_remove_note)) }
    }
}

@Composable
private fun AccountQuestion(model: AppModel, session: Session, known: DriveAccount?, onClose: () -> Unit) {
    val hosts = session.hosts.map { it.name }
    var name by rememberSaveable { mutableStateOf(known?.name.orEmpty()) }
    var host by rememberSaveable { mutableStateOf(known?.host ?: hosts.firstOrNull()) }
    var password by remember { mutableStateOf("") }
    val add = stringResource(R.string.share_account_add)
    val title = known?.let { "${stringResource(R.string.change_password)}: ${it.name}" } ?: add
    val isComplete = (known != null || isShareName(name)) && password.length >= SHORTEST_PASSWORD
    Question(title, stringResource(R.string.save), onClose, canConfirm = isComplete, onConfirm = {
        val what = Upkeep.SaveDriveAccount(host, name, password)
        model.run(session, if (known == null) "$add: $name" else title, Action.Upkeep(what), topics)
        onClose()
    }) {
        if (known == null) {
            val hint = stringResource(R.string.share_name_hint)
            Field(stringResource(R.string.username), name, hint = hint, problem = hint.takeIf { name.isNotEmpty() && !isShareName(name) }) {
                name = it.trim()
            }
            if (hosts.size > 1) Chooser(stringResource(R.string.host), hosts.map { it to it }, host) { host = it }
        }
        Field(
            stringResource(R.string.password),
            password,
            hint = stringResource(R.string.password_hint),
            keyboard = KeyboardType.Password,
            isLast = true,
        ) { password = it }
    }
}
