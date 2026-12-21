package ai.river.pilot.ui

import ai.river.pilot.DraftUploads
import ai.river.pilot.MessageDraft
import ai.river.pilot.R
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.StoreError
import ai.river.pilot.kit.ThreadStore
import android.content.ClipboardManager
import android.content.ContentResolver
import android.graphics.BitmapFactory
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
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import java.io.ByteArrayOutputStream
import java.io.IOException
import kotlinx.coroutines.launch

internal enum class HostActionStyle {
    Text,
    Outlined,
    Filled,
}

/**
 * A button for one call to the host. It reads `pending` while the call is on its way, and
 * "Retry …" after a call the host refused or that did not reach it; the reason is in
 * Settings → Storage & diagnostics → Connection details.
 */
@Composable
internal fun HostActionButton(
    label: String,
    pending: String,
    tag: String,
    enabled: Boolean,
    modifier: Modifier = Modifier,
    style: HostActionStyle = HostActionStyle.Text,
    action: suspend () -> Boolean,
) {
    val scope = rememberCoroutineScope()
    var running by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    fun submit() {
        if (running) return
        running = true
        scope.launch {
            try {
                failed = !action()
            } finally {
                running = false
            }
        }
    }
    val title =
        when {
            running -> pending
            failed -> "Retry ${label.lowercase()}"
            else -> label
        }
    val tagged = modifier.testTag(tag)
    val available = enabled && !running
    when (style) {
        HostActionStyle.Text -> TextButton(::submit, tagged, available) { Text(title) }
        HostActionStyle.Outlined -> OutlinedButton(::submit, tagged, available) { Text(title) }
        HostActionStyle.Filled -> Button(::submit, tagged, available) { Text(title) }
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
            HostActionButton(
                "Dismiss",
                "Dismissing…",
                "dismiss-alert-${alert.id}",
                enabled,
                action = dismiss,
            )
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
    CompactDialog(
        onDismissRequest = onDismiss,
        title = "Force stop this thread?",
        text = {
            Text(
                "Force stop ends the agent's session at once and puts the thread on hold. " +
                    "Ending its tools as well also ends the processes they left running in the background.",
            )
        },
    ) {
        DialogAction("Force stop and end its tools", { onKill(true) }, Modifier.testTag("kill-thread-and-tools"), destructive = true)
        DialogAction(stringResource(R.string.common_cancel), onDismiss)
        DialogAction("Force stop", { onKill(false) }, Modifier.testTag("kill-thread"), primary = true, destructive = true)
    }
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

/** Check the provider and the bytes, not just the clipboard's advertised type. */
internal fun readPastedImage(resolver: ContentResolver, uri: Uri): PickedFile? {
    if (uri.scheme != ContentResolver.SCHEME_CONTENT || resolver.getType(uri)?.startsWith("image/") != true) return null
    val file = PickedFile.read(resolver, uri)
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(file.bytes, 0, file.bytes.size, bounds)
    return file.takeIf { it.mediaType.startsWith("image/") && bounds.outWidth > 0 && bounds.outHeight > 0 }
}

@Composable
internal fun AttachmentDialog(onDismiss: () -> Unit, chooseFiles: () -> Unit, paste: () -> Unit) {
    CompactDialog(onDismissRequest = onDismiss, title = stringResource(R.string.conversation_attach_files)) {
        DialogAction(stringResource(R.string.conversation_attach_files), chooseFiles)
        DialogAction(stringResource(R.string.attach_paste_image), paste, Modifier.testTag("paste-image"), primary = true)
    }
}

/** The attach button's state: `attach` offers available sources. */
internal class Attacher(
    val busy: Boolean,
    val error: String?,
    val pending: List<DraftUploads.Pending> = emptyList(),
    val attach: () -> Unit,
)

/** A picker belongs to the current screen. Its results belong to the draft. */
@Composable
internal fun rememberAttacher(
    store: ThreadStore,
    host: String,
    draft: MessageDraft,
    enabled: Boolean,
    limit: Int = Int.MAX_VALUE,
): Attacher {
    val context = LocalContext.current
    val resolver = context.applicationContext.contentResolver
    val clipboard = context.getSystemService(ClipboardManager::class.java)
    val unavailable = stringResource(R.string.attach_paste_unavailable)
    var choosing by remember(host, enabled) { mutableStateOf(false) }
    val pending = draft.uploads.items
    var error by remember(draft, host) { mutableStateOf<String?>(null) }
    val target = "$host:${draft.pickerOwner.orEmpty()}"
    var pickerTarget by rememberSaveable { mutableStateOf<String?>(null) }
    var returned by remember { mutableStateOf<List<Uri>?>(null) }

    fun upload(uris: List<Uri>, paste: Boolean = false) {
        val room = limit - draft.attachments.size - pending.size
        if (uris.size > room) {
            error = "Choose at most $room more files."
            return
        }
        if (uris.isEmpty()) return
        error = null
        for (uri in uris) draft.uploads.add(store, host, resolver, uri, paste)
    }

    val picker = rememberLauncherForActivityResult(ActivityResultContracts.GetMultipleContents()) { returned = it }
    // Returning from the picker may reconnect the phone or reload the draft. Wait
    // for the same editor, not for its host to finish reconnecting.
    LaunchedEffect(returned, draft.ready, target) {
        val uris = returned ?: return@LaunchedEffect
        if (!draft.ready) return@LaunchedEffect
        if (uris.isNotEmpty() && pickerTarget != target) error = "The destination changed. Choose the files again."
        else upload(uris)
        returned = null
        pickerTarget = null
    }
    fun chooseFiles() {
        choosing = false
        pickerTarget = target
        picker.launch("*/*")
    }
    if (choosing) {
        AttachmentDialog(onDismiss = { choosing = false }, chooseFiles = ::chooseFiles) {
            choosing = false
            // The clipboard may have changed while the chooser was open. Never coerce text to a URI.
            val uri = runCatching {
                clipboard.primaryClip?.takeIf { it.itemCount == 1 && it.description.hasMimeType("image/*") }
                    ?.getItemAt(0)?.uri
            }.getOrNull()
            if (uri == null) error = unavailable else upload(listOf(uri), paste = true)
        }
    }
    val problem = pending.firstNotNullOfOrNull { it.problem }
    return Attacher(pending.isNotEmpty(), error ?: problem?.let { stringResource(it) }, pending) {
        // Only inspect metadata on Attach. Reading the clip itself requires a separate Paste tap.
        if (enabled && draft.attachments.size + pending.size < limit) {
            if (runCatching { clipboard.primaryClipDescription?.hasMimeType("image/*") == true }.getOrDefault(false)) choosing = true
            else chooseFiles()
        }
    }
}
