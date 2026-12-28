package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.CreateOptions
import com.whiterve.android.bridge.QuestionKind
import com.whiterve.android.bridge.StoreApp
import com.whiterve.android.bridge.StoreQuestion
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import java.time.ZoneId

/** What someone has answered so far. */
class Answers(val app: StoreApp, options: CreateOptions, zone: String = ZoneId.systemDefault().id) {
    var name by mutableStateOf(app.id)
    var project by mutableStateOf(options.projects.singleOrNull())
    var host by mutableStateOf("")
    var pool by mutableStateOf(options.pools.singleOrNull()?.name)
    var disk by mutableStateOf(app.diskGib.toString())
    val values = mutableStateMapOf<String, String>().apply {
        app.questions.forEach { question ->
            this[question.name] = when (question.kind) {
                QuestionKind.TIMEZONE -> zone
                QuestionKind.CHOICE -> question.proposal ?: question.options.firstOrNull().orEmpty()
                else -> question.proposal.orEmpty()
            }
        }
    }

    fun isMissing(question: StoreQuestion): Boolean {
        val value = values[question.name].orEmpty()
        return when (question.kind) {
            QuestionKind.AGREEMENT -> value != "true"
            QuestionKind.PORT -> (value.toUShortOrNull() ?: 0u) == 0u.toUShort()
            // Without one, the application keeps the files itself.
            QuestionKind.FOLDER -> false
            else -> value.isBlank()
        }
    }

    val diskGib get() = disk.toUIntOrNull()?.takeIf { it > 0u }

    /** `null` if something is missing. */
    fun finish(): Action.InstallApp? {
        if (!isHostName(name) || app.questions.any(::isMissing)) return null
        return Action.InstallApp(
            app = app.id,
            name = name,
            project = project ?: return null,
            host = host.ifEmpty { null },
            pool = pool ?: return null,
            diskGib = diskGib ?: return null,
            values = values.filter { (name, value) -> value.isNotEmpty() || app.questions.none { it.name == name && it.kind == QuestionKind.FOLDER } },
        )
    }
}

@Composable
fun InstallPage(model: AppModel, session: Session, app: StoreApp) {
    var options by remember { mutableStateOf<CreateOptions?>(null) }
    var problem by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(session) { session.ask({ options = session.cluster.createOptions() }) { problem = it } }
    Column(Modifier.fillMaxSize().safeDrawingPadding().imePadding()) {
        PageBar(stringResource(R.string.job_install, app.name), { model.page = null })
        val known = options
        if (known == null) {
            if (problem == null) LinearProgressIndicator(Modifier.fillMaxWidth())
            Column(Modifier.padding(16.dp)) { Trouble(problem) }
        } else {
            Form(model, session, app, known)
        }
    }
}

@Composable
private fun Form(model: AppModel, session: Session, app: StoreApp, options: CreateOptions) {
    val answers = remember(options) {
        val answers = model.answers?.takeIf { it.app.id == app.id } ?: Answers(app, options)
        model.answers = answers
        answers
    }
    var isChecked by remember { mutableStateOf(false) }
    LaunchedEffect(session) { if (app.questions.any { it.kind == QuestionKind.FOLDER }) session.refresh(setOf(Topic.FOLDERS)) }
    val missing = stringResource(R.string.field_required)
    val noNumber = stringResource(R.string.field_number)
    val resources = LocalResources.current
    Column(
        Modifier.verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Muted(words(app.about), Modifier.weight(1f))
            Website(app)
        }
        Card {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Field(
                    stringResource(R.string.name),
                    answers.name,
                    problem = missing.takeIf { isChecked && !isHostName(answers.name) },
                ) { answers.name = it.trim() }
                Chooser(
                    stringResource(R.string.project),
                    options.projects.map { it to it },
                    answers.project,
                    problem = missing.takeIf { isChecked && answers.project == null },
                ) { answers.project = it }
                if (options.hosts.size > 1) {
                    val hosts = listOf("" to stringResource(R.string.host_automatic)) + options.hosts.map { it to it }
                    Chooser(stringResource(R.string.host), hosts, answers.host) { answers.host = it }
                }
                Chooser(
                    stringResource(R.string.pool),
                    options.pools.map { it.name to stringResource(R.string.pool_free, it.name, formatBytes(it.free.toLong())) },
                    answers.pool,
                    problem = missing.takeIf { isChecked && answers.pool == null },
                ) { answers.pool = it }
                Field(
                    stringResource(R.string.disk_gib),
                    answers.disk,
                    hint = stringResource(R.string.apps_disk_hint),
                    problem = noNumber.takeIf { isChecked && answers.diskGib == null },
                    keyboard = KeyboardType.Number,
                ) { answers.disk = it }
            }
        }
        if (app.questions.isNotEmpty()) {
            Card(title = app.name) {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    app.questions.forEach { QuestionField(session, answers, it, isChecked) }
                }
            }
        }
        app.after?.let { after ->
            Card(title = stringResource(R.string.apps_after)) { Muted(words(after)) }
        }
        Primary(stringResource(R.string.apps_install), Modifier.fillMaxWidth(), R.drawable.ic_download) {
            isChecked = true
            answers.finish()?.let { action ->
                model.install(session, resources.getString(R.string.job_install, app.name), action, answers)
                model.page = null
            }
        }
    }
}

@Composable
private fun QuestionField(session: Session, answers: Answers, question: StoreQuestion, isChecked: Boolean) {
    val label = words(question.label)
    val value = answers.values[question.name].orEmpty()
    val isMissing = isChecked && answers.isMissing(question)
    val problem = stringResource(R.string.field_required).takeIf { isMissing }
    val change = { new: String -> answers.values[question.name] = new }
    when (question.kind) {
        QuestionKind.AGREEMENT -> {
            Toggle(label, value == "true", hint = question.url) { change(it.toString()) }
            if (isMissing) Trouble(stringResource(R.string.apps_must_accept))
        }
        QuestionKind.CHOICE -> Chooser(label, question.options.map { it to it }, value, problem = problem, onChoose = change)
        QuestionKind.FOLDER -> {
            val folders = session.folders.value.orEmpty().map { it.name to "${it.name} (${it.project}, ${it.host})" }
            Chooser(label, listOf("" to stringResource(R.string.app_share_none)) + folders, value, hint = stringResource(R.string.app_share_hint), onChoose = change)
        }
        QuestionKind.PASSWORD -> Field(
            label,
            value,
            hint = stringResource(R.string.apps_password_hint),
            problem = problem,
            keyboard = KeyboardType.Password,
            onChange = change,
        )
        QuestionKind.PORT -> Field(
            label,
            value,
            problem = stringResource(R.string.field_number).takeIf { isMissing },
            keyboard = KeyboardType.Number,
            onChange = change,
        )
        else -> Field(label, value, problem = problem, onChange = change)
    }
}
