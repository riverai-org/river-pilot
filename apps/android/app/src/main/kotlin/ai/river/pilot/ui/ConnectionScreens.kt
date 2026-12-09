package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.ThreadGrouping
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun OfflineSheet(model: AppModel, hostId: String?, onDismiss: () -> Unit, onSettings: () -> Unit) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val pairingStatuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val host = hosts.firstOrNull { it.id == hostId }
    val paired = hostId?.let { model.pairingFor(it) }
    val status = hostId?.let { pairingStatuses[it] }
    val displayName = host?.name?.takeIf { it.isNotBlank() } ?: paired?.hostName?.takeIf { it.isNotBlank() }
    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            Modifier.fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .navigationBarsPadding()
                .padding(start = 20.dp, end = 20.dp, bottom = 18.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    displayName
                        ?.let { stringResource(R.string.offline_host_title, it) }
                        ?: stringResource(R.string.offline_title),
                    Modifier.weight(1f).semantics { heading() },
                    style = MaterialTheme.typography.titleLarge,
                )
                TextButton(onClick = onSettings) { Text(stringResource(R.string.settings_title)) }
            }
            val summary =
                listOfNotNull(
                    host?.takeIf { it.lastSeen > 0 }?.let {
                        stringResource(R.string.offline_last_seen, ThreadGrouping.timeAgo(it.lastSeen, System.currentTimeMillis()))
                    },
                    stringResource(R.string.offline_keeps_sends).takeIf { host?.snapshot?.capabilities?.commands == true },
                ).joinToString(" ")
            if (summary.isNotEmpty()) {
                Text(
                    summary,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            status?.lastFailure?.reason?.takeIf { it.isNotBlank() }?.let { reason ->
                Text(
                    reason,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    CheckText(
                        stringResource(R.string.offline_mac),
                        stringResource(R.string.offline_mac_check),
                    )
                    HorizontalDivider()
                    CheckText(
                        stringResource(R.string.offline_network),
                        stringResource(R.string.offline_network_check),
                    )
                }
            }
            Button(
                onClick = {
                    model.reconnect(hostId)
                    model.store.resync(hostId)
                    onDismiss()
                },
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text(stringResource(R.string.offline_retry))
            }
        }
    }
}

@Composable
private fun CheckText(title: String, detail: String) {
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Text(title, style = MaterialTheme.typography.titleSmall)
        Text(
            detail,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}
