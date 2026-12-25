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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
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
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExposedDropdownMenuAnchorType
import androidx.compose.material3.ExposedDropdownMenuBox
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.whiterve.android.R
import com.whiterve.android.ui.theme.Mono
import com.whiterve.android.ui.theme.WhiteR

/** One box of the bento grid. */
@Composable
fun Card(
    modifier: Modifier = Modifier,
    border: Color = WhiteR.colors.border,
    onClick: (() -> Unit)? = null,
    padding: PaddingValues = PaddingValues(14.dp),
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
        content = content,
    )
}

@Composable
fun Picture(@DrawableRes icon: Int, modifier: Modifier = Modifier, tint: Color = WhiteR.colors.muted, about: String? = null) =
    Icon(painterResource(icon), about, modifier.size(18.dp), tint)

/** Heading of a part of a page. */
@Composable
fun Heading(text: String, @DrawableRes icon: Int, modifier: Modifier = Modifier, right: @Composable RowScope.() -> Unit = {}) {
    Row(
        modifier.fillMaxWidth().heightIn(min = 32.dp).padding(top = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Picture(icon, Modifier.size(16.dp))
        Text(
            text,
            Modifier.weight(1f).semantics { heading() },
            style = MaterialTheme.typography.titleSmall,
            color = WhiteR.colors.secondary,
        )
        right()
    }
}

@Composable
fun Muted(text: String, modifier: Modifier = Modifier, color: Color = WhiteR.colors.muted, lines: Int = Int.MAX_VALUE) = Text(
    text,
    modifier,
    color = color,
    style = MaterialTheme.typography.bodySmall,
    maxLines = lines,
    overflow = TextOverflow.Ellipsis,
)

@Composable
fun Number(text: String, modifier: Modifier = Modifier, color: Color = WhiteR.colors.text, size: Int = 13, bold: Boolean = false) =
    Text(
        text,
        modifier,
        color = color,
        maxLines = 1,
        style = TextStyle(
            fontFamily = Mono,
            fontSize = size.sp,
            fontWeight = if (bold) FontWeight.Bold else FontWeight.Normal,
        ),
    )

@Composable
fun Dot(color: Color, modifier: Modifier = Modifier) = Box(modifier.size(8.dp).clip(CircleShape).background(color))

@Composable
fun Badge(text: String, color: Color, modifier: Modifier = Modifier) = Row(
    modifier
        .clip(RoundedCornerShape(6.dp))
        .background(color.copy(alpha = 0.12f))
        .padding(horizontal = 7.dp, vertical = 3.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(5.dp),
) {
    Dot(color, Modifier.size(6.dp))
    Text(text, color = color, style = MaterialTheme.typography.labelSmall, maxLines = 1)
}

/** How much of something is used, between 0 and 1. */
@Composable
fun Meter(share: Float, modifier: Modifier = Modifier, color: Color = WhiteR.colors.load(share)) {
    Box(modifier.fillMaxWidth().height(4.dp).clip(CircleShape).background(WhiteR.colors.border)) {
        Box(Modifier.fillMaxWidth(share.coerceIn(0f, 1f)).fillMaxHeight().clip(CircleShape).background(color))
    }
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

@Composable
private fun Labeled(text: String, @DrawableRes icon: Int?) {
    if (icon != null) {
        Icon(painterResource(icon), null, Modifier.size(16.dp))
        Spacer(Modifier.width(7.dp))
    }
    Text(text, maxLines = 1, overflow = TextOverflow.Ellipsis)
}

@Composable
fun Tool(@DrawableRes icon: Int, about: String, enabled: Boolean = true, color: Color = WhiteR.colors.secondary, onClick: () -> Unit) =
    IconButton(onClick, enabled = enabled) {
        Icon(painterResource(icon), about, Modifier.size(20.dp), tint = if (enabled) color else WhiteR.colors.platinum)
    }

/** One of a few, all of which are visible. */
@Composable
fun <T> Pills(options: List<Pair<T, String>>, chosen: T?, modifier: Modifier = Modifier, onChoose: (T) -> Unit) {
    val colors = WhiteR.colors
    Row(
        modifier.horizontalScroll(rememberScrollState()).selectableGroup(),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        options.forEach { (value, label) ->
            val isChosen = value == chosen
            Box(
                Modifier
                    .heightIn(min = 36.dp)
                    .clip(CircleShape)
                    .background(if (isChosen) colors.accent else colors.surface)
                    .border(1.dp, if (isChosen) colors.accent else colors.border, CircleShape)
                    .selectable(isChosen, role = Role.RadioButton) { onChoose(value) }
                    .padding(horizontal = 14.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    label,
                    color = if (isChosen) colors.onAccent else colors.secondary,
                    style = MaterialTheme.typography.labelLarge,
                )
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
    confirm: String,
    onClose: () -> Unit,
    isDangerous: Boolean = false,
    canConfirm: Boolean = true,
    onConfirm: () -> Unit,
    content: @Composable ColumnScope.() -> Unit,
) = AlertDialog(
    onDismissRequest = onClose,
    title = { Text(title, style = MaterialTheme.typography.titleLarge) },
    text = { Column(Modifier.verticalScroll(rememberScrollState()), Arrangement.spacedBy(10.dp), content = content) },
    confirmButton = {
        val color = if (isDangerous) WhiteR.colors.err else WhiteR.colors.accent
        val onColor = if (isDangerous) Color.White else WhiteR.colors.onAccent
        Primary(confirm, enabled = canConfirm, color = color, onColor = onColor, onClick = onConfirm)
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
    left: @Composable () -> Unit = {},
    right: @Composable RowScope.() -> Unit = {},
) = Row(
    modifier.fillMaxWidth().heightIn(min = 44.dp).padding(vertical = 4.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(10.dp),
) {
    left()
    Column(Modifier.weight(1f)) {
        Text(title, style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
        detail?.let { Muted(it, lines = 3) }
    }
    right()
}

/** A name and a value. */
@Composable
fun Fact(name: String, value: String) = Row(
    Modifier.fillMaxWidth().padding(vertical = 5.dp),
    horizontalArrangement = Arrangement.spacedBy(16.dp),
) {
    Muted(name, Modifier.weight(0.42f))
    Number(value, Modifier.weight(0.58f), WhiteR.colors.secondary)
}

/** Why something could not be loaded, in place of it or next to what was known before. */
@Composable
fun Trouble(problem: String?) {
    if (problem == null) return
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        Picture(R.drawable.ic_triangle_alert, Modifier.size(15.dp), WhiteR.colors.warn)
        Muted(problem, color = WhiteR.colors.warn)
    }
}
