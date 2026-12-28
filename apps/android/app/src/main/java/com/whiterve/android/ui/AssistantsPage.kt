package com.whiterve.android.ui

import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.AccessToken
import com.whiterve.android.bridge.Action
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

private val topics = setOf(Topic.TOKENS, Topic.APPROVALS, Topic.WORKLOADS)

/** Who else has access, and what they may not do alone. */
@Composable
fun AssistantsPage(model: AppModel, session: Session, onBack: () -> Unit) = Refreshed(session, topics) {
    item(key = "head") { SubpageHead(stringResource(R.string.assistants), null, onBack) }
    val approvals = session.approvals.value.orEmpty()
    items(approvals.size, key = { approvals[it].id }) { ApprovalCard(model, session, approvals[it]) }
    item(key = "guard") {
        Card(title = stringResource(R.string.mcp_title)) {
            Muted(stringResource(R.string.mcp_note))
            if (approvals.isEmpty()) Condition(stringResource(R.string.mcp_nothing_open), WhiteR.colors.ok, Modifier.padding(top = 10.dp))
        }
    }
    val (assistants, others) = session.tokens.value.orEmpty().partition { it.isMcp }
    item(key = "assistants") {
        Card(title = stringResource(R.string.assistants_access)) {
            Trouble(session.tokens.problem)
            if (session.tokens.value != null && assistants.isEmpty()) Muted(stringResource(R.string.mcp_empty))
            Tokens(model, session, assistants)
        }
    }
    if (others.isNotEmpty()) {
        item(key = "others") { Card(title = stringResource(R.string.tokens_other)) { Tokens(model, session, others) } }
    }
}

@Composable
private fun Tokens(model: AppModel, session: Session, tokens: List<AccessToken>) = tokens.forEachIndexed { index, token ->
    if (index > 0) Line()
    TokenEntry(model, session, token)
}

@Composable
private fun TokenEntry(model: AppModel, session: Session, token: AccessToken) {
    var isAsking by rememberSaveable(token.id) { mutableStateOf(false) }
    Entry(
        token.name,
        detail = stringResource(R.string.token_until, "${token.username} \u00B7 ${nameOfScope(token.scope)}", formatTime(token.expiresUtc)),
        left = { Symbol(R.drawable.ic_key_round) },
    ) { Tool(R.drawable.ic_trash_2, "${stringResource(R.string.token_revoke)}: ${token.name}") { isAsking = true } }
    if (isAsking) {
        val title = stringResource(R.string.job_revoke, token.name)
        Question(title, stringResource(R.string.token_revoke), { isAsking = false }, isDangerous = true, onConfirm = {
            model.run(session, title, Action.RevokeToken(token.id), setOf(Topic.TOKENS))
            isAsking = false
        }) { Text(stringResource(R.string.token_revoke_note, token.name), style = MaterialTheme.typography.bodyMedium) }
    }
}

@Composable
private fun nameOfScope(scope: String) = when (scope) {
    "admin" -> stringResource(R.string.role_admin)
    "operator" -> stringResource(R.string.role_operator)
    "read_only" -> stringResource(R.string.role_read_only)
    else -> scope
}
