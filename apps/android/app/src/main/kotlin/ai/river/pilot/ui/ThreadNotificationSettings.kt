package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.THREAD_ALERT_CHANNEL
import android.Manifest
import android.app.NotificationManager
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect

@Composable
internal fun notificationSummary(model: AppModel): String {
    val alerts = model.alerts
    if (!alerts.enabled) return stringResource(R.string.settings_notifications_off)
    var allowed by remember(alerts) { mutableStateOf(alerts.allowed()) }
    LifecycleEventEffect(Lifecycle.Event.ON_RESUME) { allowed = alerts.allowed() }
    return notificationSummary(alerts.active, allowed, alerts.needsYou, alerts.finishedReplies)
}

@Composable
internal fun notificationSummary(
    active: Boolean,
    allowed: Boolean,
    needsYou: Boolean,
    replies: Boolean,
): String {
    return stringResource(
        when {
            !active -> R.string.settings_notifications_off
            !allowed -> R.string.settings_notifications_blocked
            !needsYou && !replies -> R.string.settings_notifications_overrides
            needsYou && !replies -> R.string.thread_alerts_needs_you
            replies && !needsYou -> R.string.thread_alerts_finished_replies
            else -> R.string.settings_notifications_on
        }
    )
}

@Composable
internal fun ThreadNotificationSettings(model: AppModel) {
    val context = LocalContext.current
    val alerts = model.alerts
    var allowed by remember(alerts) { mutableStateOf(alerts.allowed()) }
    LifecycleEventEffect(Lifecycle.Event.ON_RESUME) { allowed = alerts.allowed() }
    val permission =
        rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) alerts.choose(true)
            allowed = alerts.allowed()
        }
    ThreadNotificationControls(
        allowed = allowed,
        enabled = alerts.enabled,
        needsYou = alerts.needsYou,
        replies = alerts.finishedReplies,
        onEnable = { on ->
            if (
                on &&
                    Build.VERSION.SDK_INT >= 33 &&
                    context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
                        PackageManager.PERMISSION_GRANTED
            ) {
                permission.launch(Manifest.permission.POST_NOTIFICATIONS)
            } else {
                alerts.choose(on)
                allowed = alerts.allowed()
            }
        },
        onNeedsYou = { alerts.categories(it, alerts.finishedReplies) },
        onReplies = { alerts.categories(alerts.needsYou, it) },
        onSettings = { channel ->
            val app =
                Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                    .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
            val manager = context.getSystemService(NotificationManager::class.java)
            val target =
                if (channel && manager?.getNotificationChannel(THREAD_ALERT_CHANNEL) != null) {
                    Intent(Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS)
                        .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
                        .putExtra(Settings.EXTRA_CHANNEL_ID, THREAD_ALERT_CHANNEL)
                } else app
            try {
                context.startActivity(target)
            } catch (missing: ActivityNotFoundException) {
                context.startActivity(
                    Intent(
                        Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                        android.net.Uri.fromParts("package", context.packageName, null),
                    )
                )
            }
        },
    )
}

@Composable
internal fun ThreadNotificationControls(
    allowed: Boolean,
    enabled: Boolean,
    needsYou: Boolean,
    replies: Boolean,
    onEnable: (Boolean) -> Unit,
    onNeedsYou: (Boolean) -> Unit,
    onReplies: (Boolean) -> Unit,
    onSettings: (channel: Boolean) -> Unit,
) {
    SettingsSection(
        stringResource(R.string.thread_alerts),
        stringResource(R.string.thread_alerts_summary),
    ) {
        SettingsRow(
            Modifier.testTag("thread-alerts")
                .toggleable(enabled, role = Role.Switch, onValueChange = onEnable)
        ) {
            Column(Modifier.weight(1f)) {
                Text(stringResource(R.string.thread_alerts_master))
                Text(
                    stringResource(
                        if (allowed) R.string.settings_alerts_allowed
                        else R.string.settings_alerts_not_allowed
                    ),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Switch(checked = enabled, onCheckedChange = null)
        }
        if (enabled) {
            AlertSwitch(
                "notify-needs-you",
                R.string.thread_alerts_needs_you,
                R.string.thread_alerts_needs_detail,
                needsYou,
                onNeedsYou,
            )
            AlertSwitch(
                "notify-replies",
                R.string.thread_alerts_finished_replies,
                R.string.thread_alerts_replies_detail,
                replies,
                onReplies,
            )
        }
        if (enabled && allowed) {
            SettingsDivider()
            SettingsRow(
                Modifier.testTag("notify-badge").clickable(role = Role.Button) { onSettings(true) }
            ) {
                Column(Modifier.weight(1f)) {
                    Text(stringResource(R.string.thread_alerts_badge))
                    Caption(stringResource(R.string.thread_alerts_badge_detail))
                }
                Chevron()
            }
        }
        SettingsDivider()
        SettingsRow(
            Modifier.testTag("notify-permission").clickable(role = Role.Button) {
                onSettings(false)
            }
        ) {
            Text(
                stringResource(
                    if (allowed) R.string.thread_alerts_settings else R.string.thread_alerts_blocked
                ),
                Modifier.weight(1f),
            )
            Chevron()
        }
    }
}

@Composable
private fun AlertSwitch(
    tag: String,
    label: Int,
    detail: Int,
    checked: Boolean,
    onChange: (Boolean) -> Unit,
) {
    SettingsDivider()
    SettingsRow(
        Modifier.testTag(tag).toggleable(checked, role = Role.Switch, onValueChange = onChange)
    ) {
        Column(Modifier.weight(1f)) {
            Text(stringResource(label))
            Caption(stringResource(detail))
        }
        Switch(checked = checked, onCheckedChange = null)
    }
}
