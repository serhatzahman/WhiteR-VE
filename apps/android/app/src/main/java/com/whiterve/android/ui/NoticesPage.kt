package com.whiterve.android.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.WorkState
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

private val topics = setOf(Topic.APPROVALS, Topic.STATE, Topic.TASKS, Topic.WORKLOADS)

/** What waits for someone, and what goes on by itself. */
@Composable
fun NoticesPage(model: AppModel, session: Session) = Column {
    PageBar(stringResource(R.string.notices), { model.page = null })
    val approvals = session.approvals.value.orEmpty()
    val problems = session.state.value?.problems.orEmpty()
    val tasks = session.tasks.value.orEmpty().filter { it.state == WorkState.RUNNING }
    Refreshed(session, topics) {
        items(approvals.size, key = { approvals[it].id }) { ApprovalCard(model, session, approvals[it]) }
        if (problems.isNotEmpty()) item(key = "problems") { ProblemsCard(problems) }
        if (approvals.isEmpty() && problems.isEmpty()) {
            item(key = "nothing") { Card { Condition(stringResource(R.string.notices_empty), WhiteR.colors.ok) } }
        }
        if (tasks.isNotEmpty()) {
            item(key = "tasks") {
                Card(title = stringResource(R.string.tasks)) {
                    tasks.forEachIndexed { index, task ->
                        if (index > 0) Line()
                        val target = session.workloads.value.orEmpty().find { it.id in task.target }?.label
                        Entry(task.action, detail = listOfNotNull(target, task.host).joinToString(" \u00B7 ")) {
                            task.share?.let { Number(formatPercent(it * 100)) }
                        }
                        task.share?.let { Meter(it, Modifier.padding(bottom = 8.dp), WhiteR.colors.accent) }
                    }
                }
            }
        }
    }
}
