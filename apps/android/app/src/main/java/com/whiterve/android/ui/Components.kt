package com.whiterve.android.ui

import androidx.annotation.DrawableRes
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.TextObfuscationMode
import androidx.compose.foundation.text.input.clearText
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExposedDropdownMenuAnchorType
import androidx.compose.material3.ExposedDropdownMenuBox
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedSecureTextField
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.whiterve.android.R
import com.whiterve.android.ui.theme.Mono
import com.whiterve.android.ui.theme.WhiteR

/** A part of a page. */
@Composable
fun Card(
    modifier: Modifier = Modifier,
    title: String? = null,
    border: Color = WhiteR.colors.border,
    onClick: (() -> Unit)? = null,
    padding: PaddingValues = PaddingValues(16.dp),
    right: (@Composable RowScope.() -> Unit)? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    val shape = MaterialTheme.shapes.medium
    Column(
        modifier
            .fillMaxWidth()
            .clip(shape)
            .background(WhiteR.colors.surface)
            .border(1.dp, border, shape)
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier)
            .padding(padding),
    ) {
        if (title != null) CardTitle(title, Modifier.padding(bottom = 10.dp), right ?: {})
        content()
    }
}

@Composable
fun CardTitle(text: String, modifier: Modifier = Modifier, right: @Composable RowScope.() -> Unit = {}) = Row(
    modifier.fillMaxWidth(),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(10.dp),
) {
    Text(text, Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.titleMedium)
    right()
}

/** For a button beside a title, which would otherwise push away what is below it. */
fun Modifier.slim() = height(28.dp).wrapContentHeight(unbounded = true).offset(x = 12.dp)

/** What a page is about, and what can be done there. */
@Composable
fun PageHead(title: String, about: String? = null, right: @Composable RowScope.() -> Unit = {}) = Row(
    Modifier.fillMaxWidth().padding(vertical = 6.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(10.dp),
) {
    Column(Modifier.weight(1f)) {
        Text(title, Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineSmall)
        about?.let { Text(it, color = WhiteR.colors.muted, style = MaterialTheme.typography.bodyMedium) }
    }
    right()
}

/** Head of a page that belongs to another one. */
@Composable
fun SubpageHead(title: String, about: String?, onBack: () -> Unit) = Row(verticalAlignment = Alignment.CenterVertically) {
    // In line with what is below it.
    Tool(R.drawable.ic_chevron_left, stringResource(R.string.back), Modifier.offset(x = (-12).dp), onClick = onBack)
    Column(Modifier.weight(1f).offset(x = (-8).dp)) {
        Text(title, Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineSmall)
        about?.let { Text(it, color = WhiteR.colors.muted, style = MaterialTheme.typography.bodyMedium) }
    }
}

@Composable
fun Picture(@DrawableRes icon: Int, modifier: Modifier = Modifier, tint: Color = WhiteR.colors.muted, about: String? = null) =
    Icon(painterResource(icon), about, modifier.size(18.dp), tint)

/** What kind of thing something is, in front of its name. */
@Composable
fun Symbol(@DrawableRes icon: Int, modifier: Modifier = Modifier, tint: Color = WhiteR.colors.secondary, behind: Color = WhiteR.colors.elevated) = Box(
    modifier.size(36.dp).clip(MaterialTheme.shapes.small).background(behind),
    contentAlignment = Alignment.Center,
) { Picture(icon, tint = tint) }

/** Heading of several cards. */
@Composable
fun Heading(text: String, modifier: Modifier = Modifier) = Text(
    text,
    modifier.fillMaxWidth().padding(top = 8.dp).semantics { heading() },
    style = MaterialTheme.typography.titleMedium,
)

@Composable
fun Muted(text: String, modifier: Modifier = Modifier, color: Color = WhiteR.colors.muted, lines: Int = Int.MAX_VALUE) = Text(
    text,
    modifier,
    color = color,
    style = MaterialTheme.typography.bodySmall,
    maxLines = lines,
    overflow = TextOverflow.Ellipsis,
)

/** Digits of the same width, so that nothing moves while they change. */
@Composable
fun Number(text: String, modifier: Modifier = Modifier, color: Color = WhiteR.colors.text, style: TextStyle = MaterialTheme.typography.labelLarge) =
    Text(text, modifier, color = color, maxLines = 1, style = style.copy(fontFeatureSettings = "tnum"))

/** An address or a key. */
@Composable
fun Code(text: String, modifier: Modifier = Modifier, color: Color = WhiteR.colors.text) =
    Text(text, modifier, color = color, style = MaterialTheme.typography.bodySmall.copy(fontFamily = Mono))

@Composable
fun Dot(color: Color, modifier: Modifier = Modifier) = Box(modifier.size(8.dp).clip(CircleShape).background(color))

/** How something is, never only as a color. */
@Composable
fun Condition(text: String, color: Color, modifier: Modifier = Modifier) = Row(
    modifier,
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(7.dp),
) {
    Dot(color)
    Text(text, style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
}

@Composable
fun Badge(text: String, modifier: Modifier = Modifier) = Text(
    text,
    modifier.border(1.dp, WhiteR.colors.platinum, RoundedCornerShape(5.dp)).padding(horizontal = 6.dp, vertical = 2.dp),
    color = WhiteR.colors.secondary,
    maxLines = 1,
    style = MaterialTheme.typography.labelSmall,
)

/** How much of something is used, between 0 and 1. */
@Composable
fun Meter(share: Float, modifier: Modifier = Modifier, color: Color = WhiteR.colors.load(share)) {
    Box(modifier.fillMaxWidth().height(4.dp).clip(CircleShape).background(WhiteR.colors.border)) {
        Box(Modifier.fillMaxWidth(share.coerceIn(0f, 1f)).fillMaxHeight().clip(CircleShape).background(color))
    }
}

/** A value with its name and how much that is. */
@Composable
fun Measure(name: String, value: String, share: Float, modifier: Modifier = Modifier, color: Color = WhiteR.colors.load(share)) =
    Column(modifier, Arrangement.spacedBy(6.dp)) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(name, Modifier.weight(1f), WhiteR.colors.muted, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyMedium)
            Number(value)
        }
        Meter(share, color = color)
    }

@Composable
fun Primary(
    text: String,
    modifier: Modifier = Modifier,
    @DrawableRes icon: Int? = null,
    enabled: Boolean = true,
    color: Color = WhiteR.colors.accent,
    onColor: Color = WhiteR.colors.onAccent,
    onClick: () -> Unit,
) = Button(
    onClick,
    modifier,
    enabled,
    shape = MaterialTheme.shapes.small,
    colors = ButtonDefaults.buttonColors(containerColor = color, contentColor = onColor),
    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 8.dp),
) { Labeled(text, icon) }

@Composable
fun Secondary(
    text: String,
    modifier: Modifier = Modifier,
    @DrawableRes icon: Int? = null,
    enabled: Boolean = true,
    color: Color = WhiteR.colors.text,
    onClick: () -> Unit,
) = OutlinedButton(
    onClick,
    modifier,
    enabled,
    shape = MaterialTheme.shapes.small,
    border = BorderStroke(1.dp, WhiteR.colors.platinum),
    colors = ButtonDefaults.outlinedButtonColors(contentColor = color),
    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
) { Labeled(text, icon) }

/** Shows more of what is already here. */
@Composable
fun Quiet(text: String, @DrawableRes icon: Int, modifier: Modifier = Modifier, onClick: () -> Unit) = Row(
    modifier.clip(MaterialTheme.shapes.small).clickable(role = Role.Button, onClick = onClick).heightIn(min = 48.dp).padding(horizontal = 8.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(6.dp),
) {
    Text(text, color = WhiteR.colors.secondary, style = MaterialTheme.typography.labelMedium)
    Picture(icon, Modifier.size(16.dp))
}

@Composable
private fun Labeled(text: String, @DrawableRes icon: Int?) {
    if (icon != null) {
        Icon(painterResource(icon), null, Modifier.size(16.dp))
        Spacer(Modifier.width(7.dp))
    }
    Text(text, maxLines = 1, overflow = TextOverflow.Ellipsis)
}

@Composable
fun Tool(
    @DrawableRes icon: Int,
    about: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    color: Color = WhiteR.colors.secondary,
    onClick: () -> Unit,
) =
    IconButton(onClick, modifier, enabled) {
        Icon(painterResource(icon), about, Modifier.size(20.dp), tint = if (enabled) color else WhiteR.colors.platinum)
    }

/** Something in a menu. */
class Choice(val text: String, @param:DrawableRes val icon: Int, val isDangerous: Boolean = false, val run: () -> Unit)

/** What is not needed often enough for a button. Lines are drawn between the groups. */
@Composable
fun More(about: String, groups: List<List<Choice>>, modifier: Modifier = Modifier) {
    val shown = groups.filter { it.isNotEmpty() }
    if (shown.isEmpty()) return
    var isOpen by remember { mutableStateOf(false) }
    Box(modifier) {
        Tool(R.drawable.ic_ellipsis, about) { isOpen = true }
        DropdownMenu(
            isOpen,
            { isOpen = false },
            shape = MaterialTheme.shapes.medium,
            containerColor = WhiteR.colors.elevated,
            border = BorderStroke(1.dp, WhiteR.colors.platinum),
        ) {
            shown.forEachIndexed { index, choices ->
                if (index > 0) HorizontalDivider(Modifier.padding(vertical = 4.dp), color = WhiteR.colors.platinum)
                choices.forEach { choice ->
                    val color = if (choice.isDangerous) WhiteR.colors.err else WhiteR.colors.text
                    DropdownMenuItem(
                        { Text(choice.text, color = color, style = MaterialTheme.typography.bodyMedium) },
                        {
                            isOpen = false
                            choice.run()
                        },
                        leadingIcon = { Picture(choice.icon, tint = if (choice.isDangerous) color else WhiteR.colors.muted) },
                    )
                }
            }
        }
    }
}

/** One of a few, all of which are visible. */
@Composable
fun <T> Segments(options: List<Pair<T, String>>, chosen: T?, modifier: Modifier = Modifier, onChoose: (T) -> Unit) {
    val colors = WhiteR.colors
    Row(
        modifier
            .clip(MaterialTheme.shapes.small)
            .border(1.dp, colors.border, MaterialTheme.shapes.small)
            .horizontalScroll(rememberScrollState())
            .padding(3.dp)
            .selectableGroup(),
    ) {
        options.forEach { (value, label) ->
            val isChosen = value == chosen
            val shape = MaterialTheme.shapes.extraSmall
            Box(
                Modifier
                    .heightIn(min = 42.dp)
                    .clip(shape)
                    .then(if (isChosen) Modifier.background(colors.elevated).border(1.dp, colors.platinum, shape) else Modifier)
                    .selectable(isChosen, role = Role.RadioButton) { onChoose(value) }
                    .padding(horizontal = 13.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(label, color = if (isChosen) colors.text else colors.muted, style = MaterialTheme.typography.labelMedium)
            }
        }
    }
}

/** Parts of a page, one of which is shown. */
@Composable
fun <T> Tabs(options: List<Pair<T, String>>, chosen: T, modifier: Modifier = Modifier, onChoose: (T) -> Unit) = Box(modifier) {
    val colors = WhiteR.colors
    HorizontalDivider(Modifier.align(Alignment.BottomStart), color = colors.border)
    Row(Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 8.dp).selectableGroup()) {
        options.forEach { (value, label) ->
            val isChosen = value == chosen
            Box(
                Modifier
                    .heightIn(min = 48.dp)
                    .selectable(isChosen, role = Role.Tab) { onChoose(value) }
                    .drawBehind {
                        if (isChosen) drawRect(colors.text, Offset(8.dp.toPx(), size.height - 2.dp.toPx()), Size(size.width - 16.dp.toPx(), 2.dp.toPx()))
                    }
                    .padding(horizontal = 8.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(label, color = if (isChosen) colors.text else colors.muted, style = MaterialTheme.typography.labelLarge)
            }
        }
    }
}

@Composable
fun Toggle(text: String, checked: Boolean, modifier: Modifier = Modifier, hint: String? = null, enabled: Boolean = true, onChange: (Boolean) -> Unit) {
    Row(
        modifier
            .fillMaxWidth()
            .toggleable(checked, enabled, Role.Switch, onValueChange = onChange)
            .padding(vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Column(Modifier.weight(1f)) {
            Text(text, color = if (enabled) WhiteR.colors.text else WhiteR.colors.muted, style = MaterialTheme.typography.bodyMedium)
            hint?.let { Muted(it) }
        }
        Switch(
            checked,
            onCheckedChange = null,
            enabled = enabled,
            colors = SwitchDefaults.colors(
                uncheckedTrackColor = WhiteR.colors.elevated,
                uncheckedBorderColor = WhiteR.colors.platinum,
                uncheckedThumbColor = WhiteR.colors.muted,
            ),
        )
    }
}

@Composable
fun Field(
    label: String,
    value: String,
    modifier: Modifier = Modifier,
    hint: String? = null,
    problem: String? = null,
    placeholder: String? = null,
    keyboard: KeyboardType = KeyboardType.Text,
    isLast: Boolean = false,
    lines: Int = 1,
    onChange: (String) -> Unit,
) {
    val options = KeyboardOptions(
        capitalization = KeyboardCapitalization.None,
        autoCorrectEnabled = false,
        keyboardType = keyboard,
        imeAction = if (isLast) ImeAction.Done else ImeAction.Next,
    )
    if (keyboard == KeyboardType.Password) {
        Secret(label, value, modifier, problem ?: hint, problem != null, placeholder, options, onChange)
        return
    }
    OutlinedTextField(
        value,
        onChange,
        modifier.fillMaxWidth(),
        label = { Text(label) },
        placeholder = placeholder?.let { { Text(it, color = WhiteR.colors.muted) } },
        supportingText = (problem ?: hint)?.let { { Text(it) } },
        isError = problem != null,
        singleLine = lines == 1,
        minLines = lines,
        shape = MaterialTheme.shapes.small,
        keyboardOptions = options,
    )
}

/** Looks for something in what is shown below it. */
@Composable
fun Search(text: String, onChange: (String) -> Unit) = OutlinedTextField(
    text,
    onChange,
    Modifier.fillMaxWidth(),
    placeholder = { Text(stringResource(R.string.search), color = WhiteR.colors.muted, maxLines = 1, overflow = TextOverflow.Ellipsis) },
    leadingIcon = { Picture(R.drawable.ic_search) },
    trailingIcon = if (text.isEmpty()) null else ({ Tool(R.drawable.ic_x, stringResource(R.string.clear)) { onChange("") } }),
    singleLine = true,
    shape = MaterialTheme.shapes.small,
    keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Search),
)

/** Hidden, and never part of what Android saves about the app. */
@Composable
private fun Secret(
    label: String,
    value: String,
    modifier: Modifier,
    hint: String?,
    isError: Boolean,
    placeholder: String?,
    options: KeyboardOptions,
    onChange: (String) -> Unit,
) {
    val state = remember { TextFieldState(value) }
    val change by rememberUpdatedState(onChange)
    LaunchedEffect(state) { snapshotFlow { state.text.toString() }.collect { change(it) } }
    // It is emptied after it has been used.
    LaunchedEffect(value) { if (value.isEmpty()) state.clearText() }
    var isVisible by remember { mutableStateOf(false) }
    OutlinedSecureTextField(
        state,
        modifier.fillMaxWidth(),
        label = { Text(label) },
        placeholder = placeholder?.let { { Text(it, color = WhiteR.colors.muted) } },
        supportingText = hint?.let { { Text(it) } },
        isError = isError,
        shape = MaterialTheme.shapes.small,
        textObfuscationMode = if (isVisible) TextObfuscationMode.Visible else TextObfuscationMode.RevealLastTyped,
        trailingIcon = {
            Tool(if (isVisible) R.drawable.ic_lock_open else R.drawable.ic_lock, stringResource(R.string.show_password)) {
                isVisible = !isVisible
            }
        },
        keyboardOptions = options,
    )
}

/** One of many. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun <T> Chooser(
    label: String,
    options: List<Pair<T, String>>,
    chosen: T?,
    modifier: Modifier = Modifier,
    hint: String? = null,
    problem: String? = null,
    onChoose: (T) -> Unit,
) {
    var isOpen by remember { mutableStateOf(false) }
    ExposedDropdownMenuBox(isOpen, { isOpen = it && options.isNotEmpty() }, modifier) {
        OutlinedTextField(
            options.find { it.first == chosen }?.second.orEmpty(),
            onValueChange = {},
            Modifier.fillMaxWidth().menuAnchor(ExposedDropdownMenuAnchorType.PrimaryNotEditable),
            readOnly = true,
            label = { Text(label) },
            placeholder = {
                val text = if (options.isEmpty()) R.string.nothing_to_choose else R.string.choose
                Text(stringResource(text), color = WhiteR.colors.muted)
            },
            supportingText = (problem ?: hint)?.let { { Text(it) } },
            isError = problem != null,
            singleLine = true,
            shape = MaterialTheme.shapes.small,
            trailingIcon = { Picture(R.drawable.ic_chevron_down) },
        )
        ExposedDropdownMenu(isOpen, { isOpen = false }, containerColor = WhiteR.colors.elevated) {
            options.forEach { (value, text) ->
                DropdownMenuItem({ Text(text) }, {
                    onChoose(value)
                    isOpen = false
                })
            }
        }
    }
}

/** Something that has to be decided before anything else. */
@Composable
fun Question(
    title: String,
    /** Without it, there is another way to confirm. */
    confirm: String?,
    onClose: () -> Unit,
    isDangerous: Boolean = false,
    canConfirm: Boolean = true,
    onConfirm: () -> Unit = {},
    content: @Composable ColumnScope.() -> Unit,
) = AlertDialog(
    onDismissRequest = onClose,
    title = { Text(title, style = MaterialTheme.typography.titleLarge) },
    text = { Column(Modifier.verticalScroll(rememberScrollState()), Arrangement.spacedBy(10.dp), content = content) },
    confirmButton = {
        if (confirm != null) {
            val color = if (isDangerous) WhiteR.colors.err else WhiteR.colors.accent
            val onColor = if (isDangerous) WhiteR.colors.surface else WhiteR.colors.onAccent
            Primary(confirm, enabled = canConfirm, color = color, onColor = onColor, onClick = onConfirm)
        }
    },
    dismissButton = {
        TextButton(onClose) { Text(stringResource(R.string.cancel), color = WhiteR.colors.secondary) }
    },
    shape = MaterialTheme.shapes.extraLarge,
    containerColor = WhiteR.colors.surface,
    modifier = Modifier.border(1.dp, WhiteR.colors.border, MaterialTheme.shapes.extraLarge),
)

/** A line with something on the left, and what can be done with it on the right. */
@Composable
fun Entry(
    title: String,
    modifier: Modifier = Modifier,
    detail: String? = null,
    onClick: (() -> Unit)? = null,
    left: @Composable () -> Unit = {},
    right: @Composable RowScope.() -> Unit = {},
) = Row(
    modifier
        .fillMaxWidth()
        .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier)
        .heightIn(min = 48.dp)
        .padding(vertical = 6.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(12.dp),
) {
    left()
    Column(Modifier.weight(1f)) {
        Text(title, style = MaterialTheme.typography.titleSmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
        detail?.let { Muted(it, lines = 4) }
    }
    right()
}

/** A line between entries. */
@Composable
fun Line(modifier: Modifier = Modifier) = HorizontalDivider(modifier, color = WhiteR.colors.border)

/** A name and a value. */
@Composable
fun Fact(name: String, value: String, isCode: Boolean = false, color: Color = WhiteR.colors.text) = Row(
    Modifier.fillMaxWidth().padding(vertical = 6.dp),
    horizontalArrangement = Arrangement.spacedBy(16.dp),
) {
    Text(name, Modifier.weight(0.42f), WhiteR.colors.muted, style = MaterialTheme.typography.bodyMedium)
    if (isCode) {
        Code(value, Modifier.weight(0.58f), color)
    } else {
        Text(value, Modifier.weight(0.58f), color, style = MaterialTheme.typography.bodyMedium)
    }
}

/** Why something could not be loaded, in place of it or next to what was known before. */
@Composable
fun Trouble(problem: String?) {
    if (problem == null) return
    Row(Modifier.padding(vertical = 4.dp), horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        Picture(R.drawable.ic_triangle_alert, Modifier.size(15.dp), WhiteR.colors.warn)
        Muted(problem, color = WhiteR.colors.warn)
    }
}
