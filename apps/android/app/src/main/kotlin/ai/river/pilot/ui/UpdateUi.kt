package ai.river.pilot.ui

import ai.river.pilot.AppUpdateController
import ai.river.pilot.BuildConfig
import ai.river.pilot.R
import ai.river.pilot.kit.UpdateState
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.net.toUri
import androidx.lifecycle.compose.collectAsStateWithLifecycle

/**
 * Calm home-screen banner shown only when a newer signed release is available, actively
 * downloading, waiting for Android's install-unknown-apps permission or install confirmation, or
 * installing. Emits no layout nodes when hidden.
 */
@Composable
internal fun UpdateBanner(updates: AppUpdateController) {
    if (BuildConfig.PLAY_DISTRIBUTION) return
    val state by updates.state.collectAsStateWithLifecycle()
    val dismissed = updates.dismissedVersionCode
    if (!updates.shouldShowBanner(state, dismissed)) return
    UpdateBannerContent(
        state,
        updates::dismissBanner,
        updates::downloadAndInstall,
        updates::cancelDownload,
    )
}

@Composable
internal fun UpdateBannerContent(
    state: UpdateState,
    onDismiss: () -> Unit,
    onInstall: () -> Unit,
    onCancel: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val surfaceColor =
        if (colors.surface.luminance() > 0.5f) colors.surfaceContainerLowest
        else colors.surfaceContainer

    Surface(
        modifier =
            Modifier.fillMaxWidth()
                .padding(horizontal = RiverPilotMetrics.pageMargin, vertical = 6.dp)
                .testTag("update-banner"),
        shape = RoundedCornerShape(16.dp),
        color = surfaceColor,
        contentColor = colors.onSurface,
        tonalElevation = 1.dp,
    ) {
        Column(
            modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            when (val current = state) {
                is UpdateState.Available -> {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Column(Modifier.weight(1f)) {
                            Text(
                                stringResource(R.string.update_banner_title),
                                style = MaterialTheme.typography.titleSmall,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                stringResource(
                                    R.string.update_version_ready,
                                    current.release.versionCode,
                                ),
                                style = MaterialTheme.typography.bodySmall,
                                color = colors.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        TextButton(
                            onClick = onDismiss,
                            modifier = Modifier.testTag("update-banner-later"),
                        ) {
                            Text(stringResource(R.string.update_action_later))
                        }
                        Button(
                            onClick = onInstall,
                            modifier = Modifier.testTag("update-banner-install"),
                        ) {
                            Text(stringResource(R.string.update_action_update))
                        }
                    }
                }
                is UpdateState.Downloading -> {
                    val progress = downloadFraction(current.downloadedBytes, current.totalBytes)
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            downloadProgressLabel(
                                versionCode = current.release.versionCode,
                                downloadedBytes = current.downloadedBytes,
                                totalBytes = current.totalBytes,
                            ),
                            modifier = Modifier.weight(1f),
                            style = MaterialTheme.typography.bodyMedium,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        TextButton(
                            onClick = onCancel,
                            modifier = Modifier.testTag("update-banner-cancel"),
                        ) {
                            Text(stringResource(R.string.update_action_cancel))
                        }
                    }
                    if (progress != null) {
                        LinearProgressIndicator(
                            progress = { progress },
                            modifier = Modifier.fillMaxWidth().testTag("update-progress"),
                        )
                    } else {
                        LinearProgressIndicator(
                            modifier = Modifier.fillMaxWidth().testTag("update-progress")
                        )
                    }
                }
                is UpdateState.NeedsInstallPermission -> {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Column(Modifier.weight(1f)) {
                            Text(
                                stringResource(R.string.update_permission_title),
                                style = MaterialTheme.typography.titleSmall,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                stringResource(
                                    R.string.update_permission_detail,
                                    current.release.versionCode,
                                ),
                                style = MaterialTheme.typography.bodySmall,
                                color = colors.onSurfaceVariant,
                            )
                        }
                        TextButton(
                            onClick = onDismiss,
                            modifier = Modifier.testTag("update-banner-later"),
                        ) {
                            Text(stringResource(R.string.update_action_later))
                        }
                        Button(
                            onClick = onInstall,
                            modifier = Modifier.testTag("update-banner-allow"),
                        ) {
                            Text(stringResource(R.string.update_action_allow))
                        }
                    }
                }
                is UpdateState.NeedsConfirmation -> {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Column(Modifier.weight(1f)) {
                            Text(
                                stringResource(R.string.update_confirm_title),
                                style = MaterialTheme.typography.titleSmall,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                stringResource(
                                    R.string.update_confirm_detail,
                                    current.release.versionCode,
                                ),
                                style = MaterialTheme.typography.bodySmall,
                                color = colors.onSurfaceVariant,
                            )
                        }
                        Button(
                            onClick = onInstall,
                            modifier = Modifier.testTag("update-banner-continue"),
                        ) {
                            Text(stringResource(R.string.update_action_continue))
                        }
                    }
                }
                is UpdateState.Installing -> {
                    Text(
                        stringResource(R.string.update_installing, current.release.versionCode),
                        style = MaterialTheme.typography.bodyMedium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    LinearProgressIndicator(
                        modifier = Modifier.fillMaxWidth().testTag("update-progress")
                    )
                }
                is UpdateState.Failed -> {
                    if (current.release != null) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Column(Modifier.weight(1f)) {
                                Text(
                                    stringResource(R.string.update_failed_title),
                                    style = MaterialTheme.typography.titleSmall,
                                    color = colors.error,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    current.message,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = colors.onSurfaceVariant,
                                )
                            }
                            TextButton(
                                onClick = onDismiss,
                                modifier = Modifier.testTag("update-banner-later"),
                            ) {
                                Text(stringResource(R.string.update_action_later))
                            }
                            Button(
                                onClick = onInstall,
                                modifier = Modifier.testTag("update-banner-retry"),
                            ) {
                                Text(stringResource(R.string.offline_retry))
                            }
                        }
                    }
                }
                else -> Unit
            }
        }
    }
}

/** Update controls placed beside Version inside Settings. */
@Composable
internal fun UpdatesSettingsRows(updates: AppUpdateController) {
    if (BuildConfig.PLAY_DISTRIBUTION) return PlayUpdatesSettingsRow()
    val state by updates.state.collectAsStateWithLifecycle()
    UpdatesSettingsContent(
        state = state,
        currentVersionCode = updates.currentVersionCode,
        autoCheckEnabled = updates.autoCheckEnabled,
        onAutoCheck = updates::setAutoCheck,
        onCheck = updates::checkNow,
        onInstall = updates::downloadAndInstall,
        onCancel = updates::cancelDownload,
    )
}

private val playStoreUrl =
    "https://play.google.com/store/apps/details?id=${BuildConfig.APPLICATION_ID}"

/** The store decides whether an update is available; this action never downloads an APK. */
internal fun openPlayStore(context: Context): Boolean {
    val listing =
        Intent(Intent.ACTION_VIEW, playStoreUrl.toUri()).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    try {
        context.startActivity(Intent(listing).setPackage("com.android.vending"))
        return true
    } catch (_: ActivityNotFoundException) {
        // Devices without the Play app can still open the same listing in a browser.
    }
    return try {
        context.startActivity(listing)
        true
    } catch (_: ActivityNotFoundException) {
        false
    }
}

@Composable
internal fun PlayUpdatesSettingsRow() {
    val context = LocalContext.current
    var failed by remember { mutableStateOf(false) }
    SettingsRow(Modifier.testTag("play-updates")) {
        Column(Modifier.weight(1f)) {
            Text(stringResource(R.string.update_settings_label))
            Text(
                stringResource(R.string.update_play_detail),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        TextButton(
            onClick = { failed = !openPlayStore(context) },
            modifier = Modifier.testTag("open-play-updates"),
        ) {
            Text(stringResource(R.string.update_play_open))
        }
    }
    if (failed) {
        SelectionContainer {
            Caption(playStoreUrl, Modifier.padding(horizontal = 16.dp, vertical = 8.dp))
        }
    }
}

@Composable
internal fun UpdatesSettingsContent(
    state: UpdateState,
    currentVersionCode: Int,
    autoCheckEnabled: Boolean,
    onAutoCheck: (Boolean) -> Unit,
    onCheck: () -> Unit,
    onInstall: () -> Unit,
    onCancel: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    if (state is UpdateState.Unsupported) return UpdatesUnavailableRow()
    SettingsRow {
        Column(Modifier.weight(1f)) {
            Text(stringResource(R.string.update_auto_check_label))
            Text(
                stringResource(R.string.update_auto_check_detail),
                style = MaterialTheme.typography.bodySmall,
                color = colors.onSurfaceVariant,
            )
        }
        Switch(
            checked = autoCheckEnabled,
            onCheckedChange = onAutoCheck,
            modifier = Modifier.testTag("updates-auto-check"),
        )
    }
    SettingsDivider()
    Column(Modifier.fillMaxWidth().testTag("updates-status-row")) {
        SettingsRow {
            Column(Modifier.weight(1f)) {
                Text(stringResource(R.string.update_settings_label))
                val detail =
                    when (val current = state) {
                        UpdateState.Idle ->
                            stringResource(R.string.update_status_version, currentVersionCode)
                        UpdateState.Checking -> stringResource(R.string.update_status_checking)
                        UpdateState.UpToDate -> stringResource(R.string.update_status_up_to_date)
                        is UpdateState.Available ->
                            stringResource(
                                R.string.update_version_ready,
                                current.release.versionCode,
                            )
                        is UpdateState.Downloading ->
                            downloadProgressLabel(
                                versionCode = current.release.versionCode,
                                downloadedBytes = current.downloadedBytes,
                                totalBytes = current.totalBytes,
                            )
                        is UpdateState.NeedsInstallPermission ->
                            stringResource(
                                R.string.update_permission_detail,
                                current.release.versionCode,
                            )
                        is UpdateState.NeedsConfirmation ->
                            stringResource(
                                R.string.update_confirm_detail,
                                current.release.versionCode,
                            )
                        is UpdateState.Installing ->
                            stringResource(R.string.update_installing, current.release.versionCode)
                        is UpdateState.Failed -> current.message
                        UpdateState.Unsupported -> stringResource(R.string.update_dev_disabled)
                    }
                Text(
                    detail,
                    style = MaterialTheme.typography.bodySmall,
                    color =
                        if (state is UpdateState.Failed) colors.error else colors.onSurfaceVariant,
                )
            }
            when (val current = state) {
                UpdateState.Checking,
                is UpdateState.Installing -> {
                    CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                }
                is UpdateState.Available -> {
                    Button(
                        onClick = onInstall,
                        modifier = Modifier.testTag("settings-install-update"),
                    ) {
                        Text(stringResource(R.string.update_action_update))
                    }
                }
                is UpdateState.Downloading -> {
                    TextButton(
                        onClick = onCancel,
                        modifier = Modifier.testTag("settings-cancel-update"),
                    ) {
                        Text(stringResource(R.string.update_action_cancel))
                    }
                }
                is UpdateState.NeedsInstallPermission -> {
                    Button(
                        onClick = onInstall,
                        modifier = Modifier.testTag("settings-allow-install"),
                    ) {
                        Text(stringResource(R.string.update_action_allow))
                    }
                }
                is UpdateState.NeedsConfirmation -> {
                    Button(
                        onClick = onInstall,
                        modifier = Modifier.testTag("settings-continue-update"),
                    ) {
                        Text(stringResource(R.string.update_action_continue))
                    }
                }
                is UpdateState.Failed -> {
                    TextButton(
                        onClick = { if (current.release != null) onInstall() else onCheck() },
                        modifier = Modifier.testTag("settings-retry-update"),
                    ) {
                        Text(stringResource(R.string.offline_retry))
                    }
                }
                UpdateState.Idle,
                UpdateState.UpToDate -> {
                    TextButton(
                        onClick = onCheck,
                        modifier = Modifier.testTag("settings-check-updates"),
                    ) {
                        Text(stringResource(R.string.update_action_check))
                    }
                }
                UpdateState.Unsupported -> Unit
            }
        }
        val downloading = state as? UpdateState.Downloading
        if (downloading != null) {
            val fraction = downloadFraction(downloading.downloadedBytes, downloading.totalBytes)
            val barModifier =
                Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, bottom = 10.dp)
            if (fraction != null) {
                LinearProgressIndicator(progress = { fraction }, modifier = barModifier)
            } else {
                LinearProgressIndicator(modifier = barModifier)
            }
        }
    }
}

@Composable
internal fun UpdatesUnavailableRow() {
    SettingsValue(
        stringResource(R.string.update_settings_label),
        stringResource(R.string.update_dev_disabled),
    )
}

private fun downloadFraction(downloadedBytes: Long, totalBytes: Long?): Float? {
    if (totalBytes == null || totalBytes <= 0L) return null
    return (downloadedBytes.toFloat() / totalBytes.toFloat()).coerceIn(0f, 1f)
}

@Composable
private fun downloadProgressLabel(
    versionCode: Int,
    downloadedBytes: Long,
    totalBytes: Long?,
): String {
    val pct = downloadFraction(downloadedBytes, totalBytes)?.let { (it * 100).toInt() }
    return if (pct != null) {
        stringResource(R.string.update_downloading_percent, versionCode, pct)
    } else {
        stringResource(R.string.update_downloading, versionCode)
    }
}
