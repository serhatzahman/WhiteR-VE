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
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.CreateOptions
import com.whiterve.android.bridge.NewWorkload
import com.whiterve.android.bridge.SourceFile
import com.whiterve.android.bridge.VaultEntry
import com.whiterve.android.bridge.WorkloadSource
import com.whiterve.android.data.Session

enum class Origin { IMAGE, ISO, EMPTY }

/** Processors, MiB of memory, and GiB of disk. */
enum class Size(val cpus: Int, val memory: Long, val disk: Long, val label: Int) {
    SMALL(1, 2048, 20, R.string.size_small),
    MEDIUM(2, 4096, 40, R.string.size_medium),
    LARGE(4, 8192, 80, R.string.size_large),
    CUSTOM(0, 0, 0, R.string.size_custom),
}

/** `web`, but not `Web 1`: it becomes the name of the host in the guest. */
fun isHostName(name: String) = Regex("[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?", RegexOption.IGNORE_CASE).matches(name)

/** What someone has filled in so far. */
class Draft(options: CreateOptions) {
    var isContainer by mutableStateOf(false)
    var name by mutableStateOf("")
    var number by mutableStateOf(options.freeVmid.toString())
    var project by mutableStateOf(options.projects.singleOrNull())
    var host by mutableStateOf("")
    var origin by mutableStateOf(Origin.IMAGE)
    var image by mutableStateOf<SourceFile?>(null)
    var iso by mutableStateOf<SourceFile?>(null)
    var template by mutableStateOf<SourceFile?>(null)
    var isWindows by mutableStateOf(false)
    var size by mutableStateOf(Size.MEDIUM)
    var cpus by mutableStateOf("2")
    var memory by mutableStateOf("4")
    var disk by mutableStateOf("40")
    var pool by mutableStateOf(options.pools.singleOrNull()?.name)
    var hasVtpm by mutableStateOf(false)
    var bridge by mutableStateOf(options.bridges.firstOrNull().orEmpty())
    var vlan by mutableStateOf("")
    var user by mutableStateOf("whiter")
    var keys by mutableStateOf(emptySet<String>())
    var password by mutableStateOf("")
    var tailscale by mutableStateOf("")
    var starts by mutableStateOf(true)

    /** Only images and the setup of Windows look for it. */
    val hasSetup get() = isContainer || origin == Origin.IMAGE || (origin == Origin.ISO && isWindows)

    val isUnreachable
        get() = hasSetup && keys.isEmpty() && password.isEmpty() && (isContainer || (!isWindows && user.isNotBlank()))

    val vlanNumber get() = vlan.toIntOrNull()?.takeIf { it in 1..4094 }

    private fun source(): WorkloadSource? = when {
        isContainer -> template?.let(WorkloadSource::Container)
        origin == Origin.IMAGE -> image?.let(WorkloadSource::Image)
        origin == Origin.ISO -> iso?.let(WorkloadSource::Iso)
        else -> WorkloadSource.Empty
    }

    /** `null` if something is missing. */
    fun finish(): NewWorkload? {
        val isCustom = size == Size.CUSTOM
        if (!isHostName(name) || isUnreachable || (vlan.isNotBlank() && vlanNumber == null)) return null
        return NewWorkload(
            source = source() ?: return null,
            vmid = number.toUIntOrNull() ?: return null,
            name = name,
            project = project ?: return null,
            host = host.ifEmpty { null },
            vcpus = (if (isCustom) cpus.toUShortOrNull() else size.cpus.toUShort())?.takeIf { it > 0u } ?: return null,
            memoryMib = (if (isCustom) memory.toULongOrNull()?.times(1024u) else size.memory.toULong())
                ?.takeIf { it > 0u } ?: return null,
            diskGib = (if (isCustom) disk.toULongOrNull() else size.disk.toULong())?.takeIf { it > 0u } ?: return null,
            pool = pool ?: return null,
            bridge = bridge.ifEmpty { null },
            vlan = vlanNumber?.toUShort()?.takeIf { bridge.isNotEmpty() },
            isWindows = isWindows && !isContainer,
            hasVtpm = hasVtpm && !isContainer,
            user = user.trim().ifEmpty { null }.takeIf { hasSetup && !isContainer },
            sshKeys = keys.toList(),
            password = password.ifEmpty { null },
            tailscaleKey = tailscale.ifEmpty { null },
            start = starts,
        )
    }
}

@Composable
fun CreatePage(model: AppModel, session: Session) {
    var options by remember { mutableStateOf<CreateOptions?>(null) }
    var problem by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(session) { session.ask({ options = session.cluster.createOptions() }) { problem = it } }
    Column(Modifier.fillMaxSize().safeDrawingPadding().imePadding()) {
        PageBar(stringResource(R.string.create_title)) { model.page = null }
        val known = options
        if (known == null) {
            if (problem == null) LinearProgressIndicator(Modifier.fillMaxWidth())
            Column(Modifier.padding(14.dp)) { Trouble(problem) }
        } else {
            Form(model, session, known)
        }
    }
}

@Composable
private fun Form(model: AppModel, session: Session, options: CreateOptions) {
    val draft = remember(options) {
        val draft = model.draft ?: Draft(options)
        // Someone else may have taken the number in the meantime.
        if (session.workloads.value.orEmpty().any { it.vmid.toString() == draft.number }) draft.number = options.freeVmid.toString()
        model.draft = draft
        draft
    }
    var isChecked by remember { mutableStateOf(false) }
    val missing = stringResource(R.string.field_required)
    val noNumber = stringResource(R.string.field_number)
    val resources = LocalResources.current
    fun <T> missing(value: T?) = missing.takeIf { isChecked && value == null }
    Column(
        Modifier.verticalScroll(rememberScrollState()).padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Heading(stringResource(R.string.section_source), R.drawable.ic_disc_3)
        Card {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Pills(
                    listOf(false to stringResource(R.string.create_vm), true to stringResource(R.string.create_ct)),
                    draft.isContainer,
                ) { draft.isContainer = it }
                Field(
                    stringResource(R.string.name),
                    draft.name,
                    problem = missing.takeIf { isChecked && !isHostName(draft.name) },
                    placeholder = "web-01",
                ) { draft.name = it.trim() }
                if (draft.isContainer) {
                    Files(stringResource(R.string.source_system), options.templates, draft.template, missing(draft.template)) {
                        draft.template = it
                    }
                } else {
                    Pills(
                        listOf(
                            Origin.IMAGE to stringResource(R.string.source_image),
                            Origin.ISO to stringResource(R.string.source_iso),
                            Origin.EMPTY to stringResource(R.string.source_empty),
                        ),
                        draft.origin,
                    ) { draft.origin = it }
                    val file = stringResource(R.string.source_file)
                    when (draft.origin) {
                        Origin.IMAGE -> Files(file, options.images, draft.image, missing(draft.image)) { draft.image = it }
                        Origin.ISO -> Files(file, options.isos, draft.iso, missing(draft.iso)) { draft.iso = it }
                        Origin.EMPTY -> {}
                    }
                    Muted(stringResource(R.string.guest_system))
                    Pills(listOf(false to "Linux", true to "Windows"), draft.isWindows) { draft.isWindows = it }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Field(
                        stringResource(R.string.number),
                        draft.number,
                        Modifier.weight(0.4f),
                        problem = noNumber.takeIf { isChecked && draft.number.toUIntOrNull() == null },
                        keyboard = KeyboardType.Number,
                    ) { draft.number = it }
                    Chooser(
                        stringResource(R.string.project),
                        options.projects.map { it to it },
                        draft.project,
                        Modifier.weight(0.6f),
                        problem = missing(draft.project),
                    ) { draft.project = it }
                }
                if (options.hosts.size > 1) {
                    val hosts = listOf("" to stringResource(R.string.host_automatic)) + options.hosts.map { it to it }
                    Chooser(stringResource(R.string.host), hosts, draft.host) { draft.host = it }
                }
            }
        }
        Heading(stringResource(R.string.section_size), R.drawable.ic_cpu)
        Card { SizeFields(draft, options, isChecked) }
        Heading(stringResource(R.string.section_access), R.drawable.ic_network)
        Card { AccessFields(draft, options) }
        if (isChecked && draft.isUnreachable) {
            val reasons = listOfNotNull(R.string.access_missing, R.string.access_missing_vm.takeIf { !draft.isContainer })
            Trouble(reasons.map { stringResource(it) }.joinToString(". "))
        }
        Primary(stringResource(R.string.create), Modifier.fillMaxWidth(), R.drawable.ic_plus) {
            isChecked = true
            draft.finish()?.let { new ->
                model.create(session, resources.getString(R.string.job_create, new.name), new, draft)
                model.page = null
            }
        }
    }
}

@Composable
private fun Files(label: String, files: List<SourceFile>, chosen: SourceFile?, problem: String?, onChoose: (SourceFile) -> Unit) =
    Chooser(label, files.map { it to describe(it) }, chosen, hint = stringResource(R.string.source_hint), problem = problem, onChoose = onChoose)

@Composable
private fun SizeFields(draft: Draft, options: CreateOptions, isChecked: Boolean) = Column(
    verticalArrangement = Arrangement.spacedBy(8.dp),
) {
    val noNumber = stringResource(R.string.field_number)
    Pills(Size.entries.map { it to stringResource(it.label) }, draft.size) { draft.size = it }
    if (draft.size == Size.CUSTOM) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            @Composable
            fun number(label: Int, value: String, onChange: (String) -> Unit) = Field(
                stringResource(label),
                value,
                Modifier.weight(1f),
                problem = noNumber.takeIf { isChecked && (value.toUIntOrNull() ?: 0u) == 0u },
                keyboard = KeyboardType.Number,
                onChange = onChange,
            )
            number(R.string.processors, draft.cpus) { draft.cpus = it }
            number(R.string.memory_gib, draft.memory) { draft.memory = it }
            number(R.string.disk_gib, draft.disk) { draft.disk = it }
        }
    } else {
        val size = draft.size
        Number("${size.cpus} vCPU, ${formatBytes(size.memory * 1024 * 1024)}, ${size.disk} GB")
    }
    Chooser(
        stringResource(R.string.pool),
        options.pools.map { it.name to stringResource(R.string.pool_free, it.name, formatBytes(it.free.toLong())) },
        draft.pool,
        problem = stringResource(R.string.field_required).takeIf { isChecked && draft.pool == null },
    ) { draft.pool = it }
    if (!draft.isContainer) Toggle(stringResource(R.string.vtpm), draft.hasVtpm) { draft.hasVtpm = it }
}

@Composable
private fun AccessFields(draft: Draft, options: CreateOptions) = Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
    val none = "" to stringResource(R.string.none)
    fun entries(all: List<VaultEntry>) = all.filter { it.project == draft.project || it.project == "*" }.map { it.id to it.name }
    val networks = options.bridges.map { it to it } + ("" to stringResource(R.string.network_none))
    Chooser(stringResource(R.string.network), networks, draft.bridge) { draft.bridge = it }
    if (draft.bridge.isNotEmpty()) {
        Field(
            stringResource(R.string.vlan),
            draft.vlan,
            hint = stringResource(R.string.vlan_hint),
            problem = stringResource(R.string.field_number).takeIf { draft.vlan.isNotBlank() && draft.vlanNumber == null },
            keyboard = KeyboardType.Number,
        ) { draft.vlan = it }
    }
    if (draft.hasSetup) {
        if (!draft.isContainer) {
            Field(stringResource(R.string.guest_user), draft.user, hint = stringResource(R.string.guest_user_hint)) { draft.user = it }
        }
        val keys = entries(options.sshKeys)
        if (keys.isNotEmpty()) Muted(stringResource(R.string.ssh_keys))
        keys.forEach { (id, name) ->
            Toggle(name, id in draft.keys) { draft.keys = if (it) draft.keys + id else draft.keys - id }
        }
        val vault = stringResource(R.string.from_vault)
        Chooser(stringResource(R.string.password), listOf(none) + entries(options.passwords), draft.password, hint = vault) {
            draft.password = it
        }
        Chooser(
            stringResource(R.string.tailscale_key),
            listOf(none) + entries(options.tailscaleKeys),
            draft.tailscale,
            hint = stringResource(R.string.tailscale_key_hint),
        ) { draft.tailscale = it }
    }
    Toggle(stringResource(R.string.start_afterwards), draft.starts) { draft.starts = it }
}
