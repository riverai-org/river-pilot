package ai.river.pilot.ui

import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.StoreError
import ai.river.pilot.kit.ThreadStore
import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import java.io.ByteArrayOutputStream
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * A button for one call to the host. It reads `pending` while the call is on its way, and
 * "Retry …" after a call the host refused or that did not reach it; the reason is in
 * Settings → Advanced.
 */
@Composable
internal fun HostActionButton(
    label: String,
    pending: String,
    tag: String,
    enabled: Boolean = true,
    action: suspend () -> Boolean,
) {
    val scope = rememberCoroutineScope()
    var running by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    TextButton(
        enabled = enabled && !running,
        modifier = Modifier.testTag(tag),
        onClick = {
            running = true
            scope.launch {
                try {
                    failed = !action()
                } finally {
                    running = false
                }
            }
        },
    ) {
        Text(
            when {
                running -> pending
                failed -> "Retry ${label.lowercase()}"
                else -> label
            },
        )
    }
}

/** An alert the host raised on the thread, until someone dismisses it here or on the desktop. */
@Composable
internal fun AlertCard(
    alert: Item,
    enabled: Boolean,
    dismiss: suspend () -> Boolean,
) {
    Surface(
        modifier = Modifier.fillMaxWidth().testTag("alert-${alert.id}"),
        shape = MaterialTheme.shapes.medium,
        color = MaterialTheme.colorScheme.tertiaryContainer,
        contentColor = MaterialTheme.colorScheme.onTertiaryContainer,
    ) {
        Row(Modifier.padding(start = 14.dp, top = 8.dp, bottom = 8.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text("Alert", style = MaterialTheme.typography.labelMedium)
                SelectionContainer { MarkdownView(alert.shownText) }
            }
            HostActionButton("Dismiss", "Dismissing…", "dismiss-alert-${alert.id}", enabled, dismiss)
        }
    }
}

/**
 * The desktop's Kill dialog: end the agent's session at once, or that and every process its
 * tools left running. `onKill` is told whether the tools go too.
 */
@Composable
internal fun ForceStopDialog(
    onDismiss: () -> Unit,
    onKill: (tools: Boolean) -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Force stop this thread?") },
        text = {
            Text(
                "Force stop ends the agent's session at once and puts the thread on hold. " +
                    "Ending its tools as well also ends the processes they left running in the background.",
            )
        },
        confirmButton = {
            Column(horizontalAlignment = Alignment.End) {
                TextButton(onClick = { onKill(false) }, modifier = Modifier.testTag("kill-thread")) { Text("Force stop") }
                TextButton(onClick = { onKill(true) }, modifier = Modifier.testTag("kill-thread-and-tools")) {
                    Text("Force stop and end its tools", color = MaterialTheme.colorScheme.error)
                }
                TextButton(onClick = onDismiss) { Text("Cancel") }
            }
        },
    )
}

/** A file the user picked, read whole: the host takes it in one call. */
internal class PickedFile(
    val name: String,
    val mediaType: String,
    val bytes: ByteArray,
) {
    companion object {
        /** Reads `uri`, and refuses a file over the most a phone can attach before or while reading it. */
        fun read(
            resolver: ContentResolver,
            uri: Uri,
        ): PickedFile {
            var name = uri.lastPathSegment?.substringAfterLast('/')?.ifEmpty { null } ?: "file"
            var size = -1L
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val nameColumn = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (nameColumn >= 0) cursor.getString(nameColumn)?.let { name = it }
                    val sizeColumn = cursor.getColumnIndex(OpenableColumns.SIZE)
                    if (sizeColumn >= 0 && !cursor.isNull(sizeColumn)) size = cursor.getLong(sizeColumn)
                }
            }
            if (size > ThreadStore.ATTACHMENT_LIMIT) throw StoreError.AttachmentTooLarge(name)
            val bytes =
                resolver.openInputStream(uri)?.use { stream ->
                    val held = ByteArrayOutputStream()
                    val buffer = ByteArray(64 * 1024)
                    while (true) {
                        val read = stream.read(buffer)
                        if (read < 0) break
                        held.write(buffer, 0, read)
                        if (held.size() > ThreadStore.ATTACHMENT_LIMIT) throw StoreError.AttachmentTooLarge(name)
                    }
                    held.toByteArray()
                } ?: throw IOException("Could not open $name")
            return PickedFile(name, resolver.getType(uri) ?: "application/octet-stream", bytes)
        }
    }
}

/** The attach button's state: `attach` opens the system's file picker. */
internal class Attacher(
    val busy: Boolean,
    val error: String?,
    val attach: () -> Unit,
)

/**
 * Puts each file the user picks on `host`, which keeps the only copy, and hands `onAttached` what
 * the next message then names. A file that could not be read or sent is reported in `error`.
 */
@Composable
internal fun rememberAttacher(
    store: ThreadStore,
    host: String,
    onAttached: (Attachment) -> Unit,
): Attacher {
    val resolver = LocalContext.current.contentResolver
    val scope = rememberCoroutineScope()
    var uploading by remember(host) { mutableIntStateOf(0) }
    var error by remember(host) { mutableStateOf<String?>(null) }
    val attached by rememberUpdatedState(onAttached)
    val picker =
        rememberLauncherForActivityResult(ActivityResultContracts.GetMultipleContents()) { uris ->
            if (uris.isNotEmpty()) error = null
            uploading += uris.size
            // In turn, in the order picked: one file in memory and on the wire at a time
            // (`ThreadStore.saveAttachment`). A file that fails does not stop the rest.
            scope.launch {
                var left = uris.size
                try {
                    for (uri in uris) {
                        try {
                            val file = withContext(Dispatchers.IO) { PickedFile.read(resolver, uri) }
                            attached(store.saveAttachment(host, file.name, file.mediaType, file.bytes))
                        } catch (cancelled: CancellationException) {
                            throw cancelled
                        } catch (failure: Exception) {
                            error = failure.message ?: "Couldn’t attach the file."
                        }
                        left -= 1
                        uploading -= 1
                    }
                } finally {
                    uploading -= left
                }
            }
        }
    return Attacher(uploading > 0, error) { picker.launch("*/*") }
}
