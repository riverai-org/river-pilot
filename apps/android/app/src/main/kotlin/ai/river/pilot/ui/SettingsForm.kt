package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.Appearance
import ai.river.pilot.BuildConfig
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadGrouping
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle

@Composable
internal fun SettingsForm(model: AppModel, modifier: Modifier, scroll: ScrollState, onAdvanced: () -> Unit, onLicenses: () -> Unit) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    Column(
        modifier.fillMaxSize().verticalScroll(scroll).padding(horizontal = RiverPilotMetrics.pageMargin, vertical = 16.dp),
        verticalArrangement = Arrangement.spacedBy(24.dp),
    ) {
        DraftRecovery(model)
        model.pairing?.let { pairing ->
            SettingsSection("River Pilot") {
                SettingsValue("Paired with", pairing.hostName)
                SettingsDivider()
                PairAnother(model)
                SettingsDivider()
                ForgetRiverPilot(model, pairing.hostName)
            }
        }
        val sorted = remember(hosts) { hosts.sortedBy { it.id } }
        MacsSection(sorted, model.orderingHost.ifEmpty { sorted.firstOrNull()?.id.orEmpty() }, model::chooseOrderingHost)
        SettingsSection("Appearance") { AppearancePicker(model.appearance, model::chooseAppearance) }
        SettingsSection {
            SettingsRow(Modifier.clickable(role = Role.Button, onClick = onAdvanced)) {
                Text("Advanced", Modifier.weight(1f))
                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, Modifier.size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            SettingsDivider()
            SettingsValue("Version", BuildConfig.VERSION_NAME)
            SettingsDivider()
            SettingsRow(Modifier.testTag("third-party-licenses").clickable(role = Role.Button, onClick = onLicenses)) {
                Text("Third-party licenses", Modifier.weight(1f))
                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, Modifier.size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

@Composable
internal fun SettingsSection(title: String? = null, footer: String? = null, content: @Composable () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (title != null) Text(
            title, Modifier.padding(start = 16.dp).semantics { heading() },
            style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant,
        )
        Surface(
            modifier = Modifier.fillMaxWidth(), shape = RoundedCornerShape(16.dp),
            color = if (colors.surface.luminance() > 0.5f) colors.surfaceContainerLowest else colors.surfaceContainer,
            contentColor = colors.onSurface,
        ) { Column { content() } }
        if (footer != null) Text(footer, Modifier.padding(horizontal = 16.dp), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
    }
}

@Composable
internal fun SettingsRow(modifier: Modifier = Modifier, content: @Composable RowScope.() -> Unit) {
    Row(
        modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget).padding(horizontal = 16.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp), content = content,
    )
}

@Composable
internal fun SettingsValue(label: String, value: String) {
    SettingsRow(Modifier.semantics(mergeDescendants = true) {}) {
        Text(label)
        Text(value, Modifier.weight(1f), color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.End)
    }
}

@Composable
internal fun SettingsDivider() = HorizontalDivider(Modifier.padding(start = 16.dp), thickness = Dp.Hairline)

@Composable
private fun MacsSection(hosts: List<HostState>, selected: String, onSelect: (String) -> Unit) {
    SettingsSection("Computers", "Threads shows the list from the selected computer.".takeIf { hosts.size > 1 }) {
        if (hosts.isEmpty()) SettingsRow { Text("Open River Pilot on the computer this phone is paired with.", color = MaterialTheme.colorScheme.onSurfaceVariant) }
        Column(Modifier.selectableGroup()) {
            hosts.forEachIndexed { index, host ->
                if (index > 0) SettingsDivider()
                SettingsRow(Modifier.selectable(selected == host.id, role = Role.RadioButton, onClick = { onSelect(host.id) })) {
                    Spacer(Modifier.size(8.dp).background(if (host.online) StatusColors.online else MaterialTheme.colorScheme.outline, CircleShape))
                    Column(Modifier.weight(1f)) {
                        Text(host.name, style = MaterialTheme.typography.bodyLarge)
                        val count = remember(host.snapshot?.threads) { host.snapshot?.threads?.count { it.placement == Placement.Active } }
                        val detail = when {
                            !host.online && host.lastSeen > 0 -> "Last seen ${ThreadGrouping.timeAgo(host.lastSeen, System.currentTimeMillis())}"
                            !host.online -> "Offline"
                            count == null -> "Online"
                            count == 1 -> "Online · 1 thread"
                            else -> "Online · $count threads"
                        }
                        Text(detail, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                    if (selected == host.id && hosts.size > 1) Icon(Icons.Filled.Check, null, Modifier.size(18.dp))
                }
            }
        }
    }
}

private val Appearance.label: String get() = if (this == Appearance.System) "Automatic" else name

@Composable
private fun AppearancePicker(current: Appearance, onSelect: (Appearance) -> Unit) {
    var open by remember { mutableStateOf(false) }
    SettingsRow(Modifier.clickable(role = Role.DropdownList, onClick = { open = true })) {
        Text("Appearance", Modifier.weight(1f))
        Text(current.label, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Box {
            Icon(Icons.Filled.KeyboardArrowDown, null, Modifier.size(18.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
            DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
                Appearance.entries.forEach { mode ->
                    DropdownMenuItem(
                        text = { Text(mode.label) },
                        trailingIcon = { if (mode == current) Icon(Icons.Filled.Check, "Selected", Modifier.size(18.dp)) },
                        onClick = { open = false; onSelect(mode) },
                    )
                }
            }
        }
    }
}
