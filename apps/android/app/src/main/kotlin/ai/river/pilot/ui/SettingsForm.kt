package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.Appearance
import ai.river.pilot.BuildConfig
import ai.river.pilot.PaletteChoice
import ai.river.pilot.R
import ai.river.pilot.readingPercentRange
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.rememberSliderState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlin.math.roundToInt

@Composable
internal fun SettingsForm(
    model: AppModel,
    modifier: Modifier,
    scroll: ScrollState,
    page: SettingsPage,
    onOpen: (SettingsPage) -> Unit,
    onComputer: (String) -> Unit,
    onAddComputer: () -> Unit,
    onLicenses: () -> Unit,
) {
    val pending by model.store.pending.collectAsStateWithLifecycle()
    val records by model.recoveredDrafts.collectAsStateWithLifecycle()
    val failed by model.messageDrafts.recoveryScanFailed.collectAsStateWithLifecycle()
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val entries = remember(hosts, model.pairings) { model.knownComputerEntries(hosts) }
    SettingsFormContent(
        modifier = modifier,
        scroll = scroll,
        page = page,
        onOpen = onOpen,
        draftCount = records.size,
        scanFailed = failed,
        alertSummary = { notificationSummary(model) },
        onLicenses = onLicenses,
        notice = model.notice,
        waiting = pending.values.sumOf { it.size },
        drafts = { DraftRecovery(model) },
        computers = { ComputersSection(model, entries, onComputer, onAddComputer) },
        alerts = { ThreadNotificationSettings(model) },
        updates = { UpdatesSettingsRows(model.updates) },
        storage = { open -> StorageSettings(model, entries, open) },
        connectionDetails = { ConnectionDetails(model) },
        appearance = model.appearance,
        palette = model.palette,
        display = {
            AppearanceSection(
                model.appearance,
                model::chooseAppearance,
                model.pureBlack,
                model::choosePureBlack,
                model.palette,
                model::choosePalette,
                model.readingPercent,
                model::chooseReadingPercent,
            )
        },
        threads = {
            ThreadSettingsSection(
                model.showRequestPill,
                model::chooseRequestPill,
                model.foldIdleThreads,
                model::chooseFoldIdleThreads,
            )
        },
    )
}

@Composable
internal fun SettingsFormContent(
    modifier: Modifier,
    scroll: ScrollState,
    page: SettingsPage,
    onOpen: (SettingsPage) -> Unit,
    draftCount: Int,
    scanFailed: Boolean,
    alertSummary: @Composable () -> String,
    onLicenses: () -> Unit,
    notice: String?,
    waiting: Int,
    drafts: @Composable () -> Unit,
    computers: @Composable () -> Unit,
    alerts: @Composable () -> Unit,
    updates: @Composable () -> Unit,
    storage: @Composable (onDetails: () -> Unit) -> Unit,
    connectionDetails: @Composable () -> Unit,
    appearance: Appearance,
    palette: PaletteChoice,
    display: @Composable () -> Unit,
    threads: @Composable () -> Unit,
) {
    // Connection details owns a LazyColumn. Keep the storage scroll position for Back.
    val layout =
        if (page == SettingsPage.ConnectionDetails) modifier
        else modifier.verticalScroll(scroll).padding(horizontal = 16.dp, vertical = 12.dp)
    Column(layout.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(18.dp)) {
        if (notice != null && page == SettingsPage.Overview) {
            SettingsSection {
                SettingsRow {
                    Text(
                        notice,
                        color = StatusColors.waiting,
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
            }
        }
        when (page) {
            SettingsPage.Computers,
            SettingsPage.Overview ->
                SettingsOverview(
                    computers = computers,
                    open = onOpen,
                    alertSummary = alertSummary(),
                    appearance = if (palette == PaletteChoice.Default) appearance.label
                        else "${stringResource(palette.label)} · ${appearance.label}",
                    drafts = draftCount,
                    scanFailed = scanFailed,
                    waiting = waiting,
                )
            SettingsPage.Notifications -> alerts()
            SettingsPage.Drafts ->
                SettingsSection {
                    if (draftCount > 0 || scanFailed) Column(Modifier.padding(16.dp)) { drafts() }
                    else SettingsRow { Text(stringResource(R.string.settings_empty_drafts)) }
                }
            SettingsPage.Storage -> storage { onOpen(SettingsPage.ConnectionDetails) }
            SettingsPage.ConnectionDetails -> connectionDetails()
            SettingsPage.Threads,
            SettingsPage.Appearance -> {
                display()
                threads()
            }
            SettingsPage.About -> AboutSection(updates, onLicenses)
        }
    }
}

@Composable
internal fun AppearanceSection(
    appearance: Appearance,
    onAppearance: (Appearance) -> Unit,
    pureBlack: Boolean,
    onPureBlack: (Boolean) -> Unit,
    palette: PaletteChoice,
    onPalette: (PaletteChoice) -> Unit,
    readingPercent: Int,
    onReadingPercent: (Int) -> Unit,
    appearanceInitiallyOpen: Boolean = false,
) {
    SettingsSection {
        AppearancePicker(appearance, onAppearance, appearanceInitiallyOpen)
        SettingsDivider()
        SettingsRow(
            Modifier.testTag("pure-black")
                .toggleable(value = pureBlack, role = Role.Switch, onValueChange = onPureBlack)
        ) {
            Column(Modifier.weight(1f)) {
                Text(stringResource(R.string.settings_pure_black))
                Text(
                    stringResource(R.string.settings_pure_black_detail),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Switch(checked = pureBlack, onCheckedChange = null)
        }
        SettingsDivider()
        PalettePicker(palette, pureBlack, onPalette)
        SettingsDivider()
        ReadingSizePicker(readingPercent, onReadingPercent)
    }
}

@Composable
internal fun ThreadSettingsSection(
    showRequestPill: Boolean,
    onRequestPill: (Boolean) -> Unit,
    foldIdleThreads: Boolean,
    onFoldIdleThreads: (Boolean) -> Unit,
) {
    SettingsSection(stringResource(R.string.tab_threads)) {
        SettingsRow(
            Modifier.testTag("settings-show-request-pill")
                .toggleable(
                    value = showRequestPill,
                    role = Role.Switch,
                    onValueChange = onRequestPill,
                )
        ) {
            Column(Modifier.weight(1f)) {
                Text(stringResource(R.string.settings_show_needs))
                Caption(stringResource(R.string.settings_needs_detail))
            }
            Switch(checked = showRequestPill, onCheckedChange = null)
        }
        SettingsDivider()
        SettingsRow(
            Modifier.testTag("fold-idle-threads")
                .toggleable(
                    value = foldIdleThreads,
                    role = Role.Switch,
                    onValueChange = onFoldIdleThreads,
                )
        ) {
            Column(Modifier.weight(1f)) {
                Text(stringResource(R.string.settings_fold_quiet))
                Caption(stringResource(R.string.settings_fold_detail))
            }
            Switch(checked = foldIdleThreads, onCheckedChange = null)
        }
    }
}

@Composable
private fun AboutSection(updates: @Composable () -> Unit, onLicenses: () -> Unit) {
    SettingsSection {
        val version = BuildConfig.VERSION_NAME
        SettingsValue(
            stringResource(R.string.settings_version),
            if (version == BuildConfig.VERSION_CODE.toString()) version
            else stringResource(R.string.settings_version_build, version, BuildConfig.VERSION_CODE),
        )
        SettingsDivider()
        updates()
        SettingsDivider()
        SettingsRow(
            Modifier.testTag("third-party-licenses")
                .clickable(role = Role.Button, onClick = onLicenses)
        ) {
            Text("Third-party licenses", Modifier.weight(1f))
            Icon(
                Icons.AutoMirrored.Filled.KeyboardArrowRight,
                null,
                Modifier.size(20.dp),
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        PublisherPage(stringResource(R.string.settings_privacy), BuildConfig.PRIVACY_URL, "privacy-policy")
        PublisherPage(stringResource(R.string.settings_support), BuildConfig.SUPPORT_URL, "support")
    }
}

@Composable
internal fun PublisherPage(label: String, url: String, tag: String) {
    if (url.isEmpty()) return
    val handler = LocalUriHandler.current
    var failed by remember(url) { mutableStateOf(false) }
    SettingsDivider()
    SettingsRow(Modifier.testTag(tag).clickable(role = Role.Button) {
        failed = runCatching { handler.openUri(url) }.isFailure
    }) {
        Text(label, Modifier.weight(1f))
        Icon(ThreadGlyph.Link.image, null, Modifier.size(18.dp), tint = RiverPilotPalette.muted)
    }
    if (failed) SelectionContainer { Caption(url, Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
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
internal fun SettingsDivider(start: Dp = 16.dp) = HorizontalDivider(Modifier.padding(start = start), thickness = Dp.Hairline)

@Composable
private fun PalettePicker(current: PaletteChoice, pureBlack: Boolean, onSelect: (PaletteChoice) -> Unit) {
    val dark = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    SettingsValue(stringResource(R.string.settings_theme), stringResource(current.label))
    LazyRow(
        Modifier.fillMaxWidth().selectableGroup().testTag("palette-picker"),
        state = rememberLazyListState(initialFirstVisibleItemIndex = current.ordinal),
        contentPadding = PaddingValues(start = 12.dp, end = 12.dp, bottom = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        items(PaletteChoice.entries) { choice ->
            val selected = choice == current
            val colors = remember(choice, dark, pureBlack) { choice.colors(dark, pureBlack) }
            val shape = RoundedCornerShape(12.dp)
            Column(
                Modifier.testTag("palette-${choice.name}")
                    .selectable(selected, role = Role.RadioButton, onClick = { onSelect(choice) })
                    .padding(4.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Column(
                    Modifier.background(colors.page, shape)
                        .border(if (selected) 2.dp else 1.dp, if (selected) colors.accent else colors.border, shape)
                        .padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Row(Modifier.size(76.dp, 18.dp), verticalAlignment = Alignment.CenterVertically) {
                        Spacer(Modifier.size(8.dp).background(colors.unread, CircleShape))
                        Spacer(Modifier.padding(start = 6.dp).size(36.dp, 5.dp).background(colors.muted, CircleShape))
                        if (selected) Icon(Icons.Filled.Check, null, Modifier.padding(start = 6.dp).size(18.dp), tint = colors.accent)
                    }
                    Box(Modifier.size(76.dp, 24.dp).background(colors.canvas, RoundedCornerShape(6.dp)).padding(5.dp)) {
                        Spacer(Modifier.align(Alignment.CenterEnd).size(46.dp, 14.dp).background(colors.selected, CircleShape))
                    }
                }
                Text(stringResource(choice.label), style = MaterialTheme.typography.labelMedium)
            }
        }
    }
}

@Composable
private fun ReadingSizePicker(current: Int, onSelect: (Int) -> Unit) {
    // Keep the slider still while dragging. Only its sample scales until the gesture finishes.
    val slider = rememberSliderState(
        value = current.toFloat(),
        trackRange = readingPercentRange.first.toFloat()..readingPercentRange.last.toFloat(),
        steps = readingPercentRange.count() - 2,
    )
    val preview = slider.value.roundToInt()
    val label = stringResource(R.string.settings_reading_size)
    val percent = stringResource(R.string.settings_reading_percent, preview)
    SettingsValue(label, percent)
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp).padding(bottom = 12.dp)) {
        Slider(
            state = slider,
            onValueChange = { slider.value = it },
            onValueChangeFinished = { onSelect(slider.value.roundToInt()) },
            modifier = Modifier.testTag("reading-size").semantics {
                contentDescription = label
                stateDescription = percent
            },
        )
        val density = LocalDensity.current
        CompositionLocalProvider(LocalDensity provides Density(density.density, density.fontScale * preview / current)) {
            Text(
                stringResource(R.string.settings_reading_sample),
                modifier = Modifier.testTag("reading-sample").fillMaxWidth()
                    .background(ConversationColors.page, RoundedCornerShape(12.dp)).padding(12.dp),
                style = MaterialTheme.typography.bodyMedium,
            )
        }
    }
}

private val Appearance.label: String get() = if (this == Appearance.System) "Automatic" else name

@Composable
private fun AppearancePicker(current: Appearance, onSelect: (Appearance) -> Unit, initiallyOpen: Boolean) {
    var open by remember { mutableStateOf(initiallyOpen) }
    PilotMenu(open, { open = false }, button = {
        SettingsRow(Modifier.clickable(role = Role.DropdownList, onClick = { open = true })) {
            Text("Appearance", Modifier.weight(1f))
            Text(current.label, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Icon(Icons.Filled.KeyboardArrowDown, null, Modifier.size(18.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }) {
        Appearance.entries.forEach { mode ->
            PilotMenuItem(
                null, mode.label,
                modifier = Modifier.testTag("appearance-${mode.name}"),
                selected = mode == current,
                onClick = { open = false; onSelect(mode) },
            )
        }
    }
}
