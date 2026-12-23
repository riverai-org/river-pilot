package ai.river.pilot.lab

import ai.river.pilot.kit.ActionFeedback
import ai.river.pilot.kit.Attachment
import ai.river.pilot.lab.fixtures.componentFiles
import ai.river.pilot.lab.fixtures.notesFile
import ai.river.pilot.ui.Attacher
import ai.river.pilot.ui.AttachmentFileTile
import ai.river.pilot.ui.AttachmentPreviewSheet
import ai.river.pilot.ui.AttachmentSource
import ai.river.pilot.ui.AttachmentsRow
import ai.river.pilot.ui.Caption
import ai.river.pilot.ui.ComposerModelLabel
import ai.river.pilot.ui.ConversationComposer
import ai.river.pilot.ui.UserBubble
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.heightIn
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.unit.dp

@Composable
internal fun ComposerSamples() {
    val longText = LocalLongText.current
    val focus = LocalFocusManager.current
    var edited by remember { mutableStateOf<String?>(null) }
    val draft =
        edited
            ?: if (longText)
                "Überprüfe bitte die Reihenfolge der Tastaturnavigation bei vergrößerter Schrift."
            else "Check the focus order."
    var files by remember { mutableStateOf(emptyList<Attachment>()) }
    var running by remember { mutableStateOf(true) }
    var fast by remember { mutableStateOf(false) }
    var sent by remember { mutableStateOf<String?>(null) }
    var sentFiles by remember { mutableStateOf(emptyList<Attachment>()) }
    var queued by remember { mutableStateOf(false) }
    fun send(text: String, attachments: List<Attachment>, afterTurn: Boolean) {
        sent = text.trim()
        sentFiles = attachments
        queued = afterTurn
        focus.clearFocus()
    }
    fun sendDraft(afterTurn: Boolean) {
        send(draft, files, afterTurn)
        edited = ""
        files = emptyList()
    }
    Caption(if (running) "Running · hold Send for options" else "Idle")
    AttachmentsRow(files, onRemove = { files = files - it })
    Box(Modifier.heightIn(max = 320.dp)) {
        ConversationComposer(
            text = draft,
            onChange = { edited = it },
            writtenAnswer = false,
            editable = true,
            canSend = draft.isNotBlank() || files.isNotEmpty(),
            onSend = { sendDraft(false) },
            onQueueAfterTurn = if (running) ({ sendDraft(true) }) else null,
            stop = if (running) ActionFeedback.Ready else null,
            canStop = running,
            onStop = { running = false },
            attacher =
                Attacher { source ->
                    files =
                        listOf(
                            if (source == AttachmentSource.Files) notesFile else samplePastedImage
                        )
                },
            canAttach = files.isEmpty(),
            modelLabel =
                if (fast) ComposerModelLabel("Fast")
                else ComposerModelLabel("Standard", "High", "256k"),
            canChooseModel = true,
            onChooseModel = { fast = !fast },
        )
    }
    sent?.let { UserBubble(it, if (queued) "Queued locally" else "Sent locally", sentFiles) }
    Caption("Limited computer · no attachments or model selection")
    var message by remember { mutableStateOf("") }
    Box(Modifier.heightIn(max = 320.dp)) {
        ConversationComposer(
            text = message,
            onChange = { message = it },
            writtenAnswer = false,
            editable = true,
            canSend = message.isNotBlank(),
            onSend = {
                send(message, emptyList(), false)
                message = ""
            },
            stop = null,
            canStop = false,
            onStop = {},
        )
    }
    Caption("Sending written answer")
    Box(Modifier.heightIn(max = 320.dp)) {
        ConversationComposer(
            text = "Keep the original order.",
            onChange = {},
            writtenAnswer = true,
            editable = false,
            canSend = false,
            onSend = {},
            stop = null,
            canStop = false,
            onStop = {},
        )
    }
}

@Composable
internal fun AttachmentSamples() {
    val longText = LocalLongText.current
    val files = remember(longText) { componentFiles(longText) }
    var removed by remember { mutableStateOf(emptySet<String>()) }
    var opened by remember { mutableStateOf<String?>(null) }
    Caption("Staged · previews unavailable")
    AttachmentsRow(
        files.keys.filterNot { it.path in removed },
        onRemove = { removed = removed + it.path },
    )
    if (removed.isNotEmpty())
        TextButton(onClick = { removed = emptySet() }) { Text("Restore attachments") }
    Caption("Sent · tap to preview")
    FlowRow(
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        for ((attachment, preview) in files) {
            AttachmentFileTile(
                attachment,
                preview,
                compact = false,
                onOpen = { opened = attachment.path },
            )
        }
    }
    files.keys
        .firstOrNull { it.path == opened }
        ?.let { attachment ->
            AttachmentPreviewSheet(
                attachment,
                files.getValue(attachment),
                loading = false,
                failed = null,
                onDismiss = { opened = null },
            )
        }
}
