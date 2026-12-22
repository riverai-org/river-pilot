package ai.river.pilot.ui

import ai.river.pilot.BuildConfig
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.UsageEvent.Screen
import androidx.activity.compose.BackHandler
import androidx.annotation.DrawableRes
import androidx.annotation.StringRes
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.produceState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay

internal enum class SettingsPage(@param:StringRes val title: Int) {
    Overview(R.string.settings_title),
    Computers(R.string.settings_computers),
    Notifications(R.string.thread_notifications),
    Appearance(R.string.settings_appearance),
    Threads(R.string.tab_threads),
    Drafts(R.string.draft_saved_drafts),
    Storage(R.string.settings_advanced),
    ConnectionDetails(R.string.settings_connection_details),
    About(R.string.settings_about);

    val usageScreen: Screen?
        get() =
            when (this) {
                Overview -> Screen.Settings
                Appearance -> Screen.Appearance
                Notifications -> Screen.Notifications
                Storage -> Screen.Storage
                Computers,
                Threads,
                Drafts,
                ConnectionDetails,
                About -> null
            }

    // The nested connection list scrolls independently of its parent form.
    val scrollKey: SettingsPage
        get() = if (this == ConnectionDetails) Storage else this

    val parent: SettingsPage?
        get() =
            when (this) {
                Overview -> null
                ConnectionDetails -> Storage
                else -> Overview
            }
}

@Composable
internal fun SettingsNavigation(
    page: SettingsPage,
    childOpen: Boolean,
    content: @Composable () -> Unit,
) {
    // Licenses and pairing open above the current form, which keeps its own scroll position.
    val destination = page to childOpen
    val parent = if (childOpen) page else page.parent
    val motion =
        Modifier.screenMotion(null, destination) { (previous, wasChild) ->
            !wasChild && previous == parent
        }
    key(destination) {
        Box(Modifier.fillMaxSize().clipToBounds().then(motion).background(RiverPilotPalette.page)) {
            content()
        }
    }
}

@Composable
internal fun SettingsScaffold(
    page: SettingsPage,
    onBack: () -> Unit,
    content: @Composable (Modifier) -> Unit,
) {
    BackHandler(onBack = onBack)
    Column(Modifier.fillMaxSize().background(RiverPilotPalette.page)) {
        Box(
            Modifier.fillMaxWidth()
                .padding(horizontal = headerMargin, vertical = 6.dp)
                .heightIn(min = RiverPilotMetrics.touchTarget)
        ) {
            HeaderButton(
                "settings-back",
                HeaderSlot.Single,
                onBack,
                Modifier.align(Alignment.CenterStart),
            ) {
                Icon(
                    painterResource(R.drawable.ic_header_back),
                    stringResource(R.string.inbox_back),
                )
            }
            Text(
                stringResource(page.title),
                Modifier.align(Alignment.Center).padding(horizontal = 52.dp).semantics {
                    heading()
                },
                style = MaterialTheme.typography.titleMedium,
                textAlign = TextAlign.Center,
            )
        }
        content(Modifier.weight(1f))
    }
}

@Composable
internal fun SettingsOverview(
    computers: @Composable () -> Unit,
    open: (SettingsPage) -> Unit,
    alertSummary: String,
    appearance: String,
    drafts: Int,
    scanFailed: Boolean,
    waiting: Int,
    lastSync: Long?,
) {
    computers()
    SettingsSection(stringResource(R.string.settings_preferences)) {
        SettingsLink(
            R.drawable.ic_settings_bell,
            R.string.thread_notifications,
            "settings-notifications",
            alertSummary,
        ) {
            open(SettingsPage.Notifications)
        }
        SettingsLink(
            R.drawable.ic_settings_palette,
            R.string.settings_appearance,
            "settings-appearance",
            appearance,
            divider = true,
        ) {
            open(SettingsPage.Appearance)
        }
        SettingsLink(
            R.drawable.ic_threads,
            R.string.tab_threads,
            "settings-threads",
            divider = true,
        ) {
            open(SettingsPage.Threads)
        }
        if (drafts > 0 || scanFailed) {
            SettingsLink(
                R.drawable.ic_settings_draft,
                R.string.draft_saved_drafts,
                "settings-drafts",
                drafts.takeIf { it > 0 }?.toString(),
                divider = true,
            ) {
                open(SettingsPage.Drafts)
            }
        }
    }
    SettingsSection(stringResource(R.string.settings_app)) {
        val pending =
            if (waiting > 0) stringResource(R.string.settings_pending_count, waiting) else null
        SettingsLink(
            R.drawable.ic_settings_storage,
            R.string.settings_advanced,
            "settings-storage",
            pending,
        ) {
            open(SettingsPage.Storage)
        }
        SettingsLink(
            R.drawable.ic_settings_about,
            R.string.settings_about,
            "settings-about",
            BuildConfig.VERSION_NAME,
            divider = true,
        ) {
            open(SettingsPage.About)
        }
    }
    if (lastSync != null) LastSync(lastSync)
}

@Composable
private fun LastSync(at: Long) {
    val now by
        produceState(System.currentTimeMillis(), at) {
            while (true) {
                value = System.currentTimeMillis()
                delay(60_000L - (value - at).coerceAtLeast(0L) % 60_000L)
            }
        }
    Row(
        Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(Icons.Filled.Refresh, null, Modifier.size(16.dp), tint = RiverPilotPalette.muted)
        Text(
            stringResource(R.string.settings_last_sync, timeAgo(at, now)),
            style = MaterialTheme.typography.bodySmall,
            color = RiverPilotPalette.muted,
        )
    }
}

@Composable
internal fun SettingsLink(
    @DrawableRes icon: Int,
    @StringRes label: Int,
    tag: String,
    value: String? = null,
    divider: Boolean = false,
    onClick: () -> Unit,
) {
    if (divider)
        HorizontalDivider(Modifier.padding(start = 46.dp), color = RiverPilotPalette.colors.border)
    SettingsRow(Modifier.testTag(tag).clickable(role = Role.Button, onClick = onClick)) {
        Icon(painterResource(icon), null, Modifier.size(20.dp))
        BoxWithConstraints(Modifier.weight(1f)) {
            val title = stringResource(label)
            val hint = MaterialTheme.typography.bodySmall
            if (value == null || maxWidth < 215.dp * LocalDensity.current.fontScale) {
                Column {
                    Text(title, style = MaterialTheme.typography.bodyLarge)
                    if (value != null) Text(value, style = hint, color = RiverPilotPalette.muted)
                }
            } else {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(title, Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge)
                    Text(
                        value,
                        Modifier.widthIn(max = this@BoxWithConstraints.maxWidth * 0.44f),
                        style = hint,
                        color = RiverPilotPalette.muted,
                        textAlign = TextAlign.End,
                    )
                }
            }
        }
        Chevron()
    }
}

@Composable
internal fun Chevron() {
    Icon(
        Icons.AutoMirrored.Filled.KeyboardArrowRight,
        null,
        Modifier.size(18.dp),
        tint = RiverPilotPalette.muted,
    )
}

@Composable
internal fun ComputerSummary(
    hosts: List<SettingsComputer>,
    selected: SettingsComputer?,
    unified: Boolean,
    now: Long,
    open: () -> Unit,
) {
    val online = hosts.count { it.online }
    val status =
        when {
            selected?.online ?: (unified && online > 0) -> StatusColors.online
            selected?.state == ConnectionState.Connecting -> RiverPilotPalette.subtle
            else -> MaterialTheme.colorScheme.outline
        }
    SettingsRow(
        Modifier.testTag("settings-computers")
            .clickable(role = Role.Button, onClick = open)
            .padding(vertical = 6.dp)
    ) {
        Box(Modifier.size(42.dp).background(RiverPilotPalette.ink, CircleShape)) {
            Icon(
                painterResource(R.drawable.ic_river_pilot_mark),
                null,
                Modifier.align(Alignment.Center).size(26.dp),
                tint = RiverPilotPalette.card,
            )
            Spacer(
                Modifier.align(Alignment.BottomEnd)
                    .size(13.dp)
                    .background(status, CircleShape)
                    .border(2.dp, RiverPilotPalette.card, CircleShape)
            )
        }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                selected?.name
                    ?: stringResource(
                        if (unified) R.string.sidebar_all_computers else R.string.sidebar_saved
                    ),
                style = MaterialTheme.typography.titleMedium,
            )
            Text(
                selected?.detail(now)
                    ?: AnnotatedString(
                        if (unified)
                            pluralStringResource(
                                R.plurals.settings_connected_count,
                                hosts.size,
                                online,
                                hosts.size,
                            )
                        else stringResource(R.string.connection_offline)
                    ),
                style = MaterialTheme.typography.bodySmall,
                color = RiverPilotPalette.muted,
            )
        }
        Chevron()
    }
}
