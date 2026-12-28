package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.MailRules
import com.whiterve.android.bridge.MailSecurity
import com.whiterve.android.bridge.Upkeep
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

private val topics = setOf(Topic.MAIL)

/** For people who do not have the app open. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun MailCard(model: AppModel, session: Session) = Card(title = stringResource(R.string.mail)) {
    var isEditing by rememberSaveable { mutableStateOf(false) }
    val mail = session.mail.value
    val rules = mail?.rules
    Trouble(session.mail.problem)
    if (mail == null) return@Card
    val test = stringResource(R.string.mail_test)
    val remove = "${stringResource(R.string.remove)}: ${stringResource(R.string.mail)}"
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (rules == null) {
            Muted(stringResource(R.string.mail_about))
        } else {
            Remark(rules.recipients.joinToString(), if (mail.problem == null) WhiteR.colors.ok else WhiteR.colors.err)
            val urgent = stringResource(R.string.mail_critical).takeIf { rules.criticalOnly }
            Muted(listOfNotNull("${rules.server}:${rules.port}", urgent).joinToString(" \u00B7 "))
            Trouble(mail.problem)
        }
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Secondary(stringResource(if (rules == null) R.string.set_up else R.string.edit), icon = R.drawable.ic_mail) { isEditing = true }
            if (rules != null) {
                Secondary(test, icon = R.drawable.ic_bell) { model.run(session, test, Action.Upkeep(Upkeep.TestMail), topics) }
                Tool(R.drawable.ic_trash_2, remove) { model.run(session, remove, Action.Upkeep(Upkeep.DeleteMail), topics) }
            }
        }
    }
    if (isEditing) MailQuestion(model, session, rules) { isEditing = false }
}

fun usualPort(security: MailSecurity): UShort = when (security) {
    MailSecurity.TLS -> 465u
    MailSecurity.START_TLS -> 587u
    MailSecurity.UNPROTECTED -> 25u
}

/** Parts of a list that someone has typed. */
fun parts(text: String) = text.split(',', ';', ' ', '\n').map { it.trim() }.filter { it.isNotEmpty() }

@Composable
private fun MailQuestion(model: AppModel, session: Session, known: MailRules?, onClose: () -> Unit) {
    var server by rememberSaveable { mutableStateOf(known?.server.orEmpty()) }
    var security by rememberSaveable { mutableStateOf(known?.security ?: MailSecurity.TLS) }
    var port by rememberSaveable { mutableStateOf(known?.port?.toString().orEmpty()) }
    var username by rememberSaveable { mutableStateOf(known?.username.orEmpty()) }
    var password by remember { mutableStateOf("") }
    var sender by rememberSaveable { mutableStateOf(known?.sender.orEmpty()) }
    var recipients by rememberSaveable { mutableStateOf(known?.recipients?.joinToString().orEmpty()) }
    var isUrgent by rememberSaveable { mutableStateOf(known?.criticalOnly ?: false) }
    val number = if (port.isBlank()) usualPort(security) else port.trim().toUShortOrNull()?.takeIf { it > 0u }
    val isSafe = security != MailSecurity.UNPROTECTED
    val isComplete = server.isNotBlank() && sender.isNotBlank() && parts(recipients).isNotEmpty() && number != null
    val job = stringResource(R.string.job_mail)
    Question(stringResource(R.string.mail), stringResource(R.string.save), onClose, canConfirm = isComplete, onConfirm = {
        if (number != null) {
            val account = username.trim().takeIf { isSafe && it.isNotEmpty() }
            val rules = MailRules(server.trim(), number, security, account, sender.trim(), parts(recipients), isUrgent)
            val secret = password.takeIf { account != null && it.isNotEmpty() }
            model.run(session, job, Action.Upkeep(Upkeep.SaveMail(rules, secret)), topics)
            onClose()
        }
    }) {
        Muted(stringResource(R.string.mail_note))
        Field(stringResource(R.string.mail_server), server, placeholder = "smtp.example.com", keyboard = KeyboardType.Uri) { server = it }
        Label(stringResource(R.string.mail_security))
        Segments(
            listOf(
                MailSecurity.TLS to "TLS",
                MailSecurity.START_TLS to "STARTTLS",
                MailSecurity.UNPROTECTED to stringResource(R.string.mail_unprotected),
            ),
            security,
        ) { security = it }
        Field(
            stringResource(R.string.port),
            port,
            hint = stringResource(R.string.mail_port_hint),
            problem = stringResource(R.string.field_number).takeIf { number == null },
            placeholder = usualPort(security).toString(),
            keyboard = KeyboardType.Number,
        ) { port = it }
        if (isSafe) {
            Field(
                stringResource(R.string.username),
                username,
                hint = stringResource(R.string.mail_user_hint),
                keyboard = KeyboardType.Email,
            ) { username = it }
            if (username.isNotBlank()) {
                val hint = if (known?.username == null) R.string.mail_password_hint else R.string.secret_keep_hint
                Field(stringResource(R.string.password), password, hint = stringResource(hint), keyboard = KeyboardType.Password) { password = it }
            }
        }
        Field(stringResource(R.string.mail_from), sender, placeholder = "whiter@example.com", keyboard = KeyboardType.Email) { sender = it }
        Field(
            stringResource(R.string.mail_to),
            recipients,
            hint = stringResource(R.string.mail_to_hint),
            placeholder = "you@example.com",
            keyboard = KeyboardType.Email,
            isLast = true,
        ) { recipients = it }
        Toggle(stringResource(R.string.mail_critical), isUrgent) { isUrgent = it }
    }
}
