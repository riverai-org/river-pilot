package ai.river.pilot

import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.ThreadKey
import java.io.DataOutputStream
import java.io.File
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

@OptIn(ExperimentalCoroutinesApi::class)
class MessageDraftTest {
    @get:Rule val temporary = TemporaryFolder()
    private val key = ThreadKey("mac", "conversation")

    @Test
    fun rapidReopenWhileWritingKeepsTheNewestTextAcrossProcesses() = runTest {
        val io =
            object : CoroutineDispatcher() {
                val queue = ArrayDeque<Runnable>()

                override fun dispatch(context: CoroutineContext, block: Runnable) {
                    queue.addLast(block)
                }
            }
        fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io)
        fun settle() {
            runCurrent()
            while (io.queue.isNotEmpty()) io.queue.removeFirst().run()
            runCurrent()
        }
        val drafts = repository()
        val first = drafts.editor(key)
        first.enter()
        settle()
        first.text = "Earlier content"
        first.leave()
        runCurrent() // The first atomic replacement is waiting for the I/O dispatcher.
        val reopened = drafts.editor(key)
        assertSame(first, reopened)
        reopened.enter()
        val large = "A line of a long unsent message.\n".repeat(35_000)
        reopened.text = large
        val request = reopened.requestId
        reopened.leave()
        settle()
        settle() // A newer revision was checkpointed while the first write was in flight.
        assertNotSame(reopened, drafts.editor(key))
        val fresh = repository().editor(key)
        fresh.enter()
        settle()
        assertEquals(large, fresh.text)
        assertEquals(request, fresh.restoredRequestId)
        fresh.confirmed(request)
        fresh.leave()
        settle()
        val empty = repository().editor(key)
        empty.enter()
        settle()
        assertEquals("", empty.text)
    }

    @Test
    fun unreadableRecordDoesNotOverwriteExistingDraft() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io)
        val original = repository().editor(key)
        original.enter()
        runCurrent()
        original.text = "Should stay available"
        original.leave()
        runCurrent()
        val record = temporary.root.walk().single(File::isFile)
        val valid = record.readBytes()
        record.writeBytes(byteArrayOf(0x7f))
        val editor = repository().editor(key)
        editor.enter()
        runCurrent()
        assertFalse(editor.ready)
        assertEquals(DraftProblem.Read, editor.problem)
        editor.text = "Typing before recovery"
        editor.save()
        runCurrent()
        assertEquals(1L, record.length())
        record.writeBytes(valid)
        editor.retry()
        runCurrent()
        assertEquals("Should stay available", editor.text)
    }

    @Test
    fun failedWritesKeepEditorsUntilRetryAndBoundInactiveDraftMemory() = runTest {
        val path = File(temporary.root, "drafts")
        val io = StandardTestDispatcher(testScheduler)
        val drafts = MessageDrafts(path, "relay", backgroundScope, io)
        val editors =
            (1..8).map { drafts.editor(key.copy(thread = it.toString())).apply { enter() } }
        runCurrent()
        path.writeText("This path cannot contain files")
        editors.forEachIndexed { index, editor ->
            editor.text = "Draft $index"
            editor.leave()
        }
        runCurrent()
        assertTrue(editors.all { it.problem == DraftProblem.Write })
        val next = drafts.editor(key)
        next.enter()
        runCurrent()
        assertFalse(next.ready)
        assertEquals(DraftProblem.Outstanding, next.problem)

        assertTrue(path.delete())
        val first = drafts.editor(key.copy(thread = "1"))
        assertSame(editors.first(), first)
        first.enter()
        assertEquals("Draft 0", first.text)
        first.retry()
        first.leave()
        runCurrent()
        next.retry()
        runCurrent()
        assertTrue(next.ready)
    }

    @Test
    fun countAndByteLimitsKeepSavedDraftsAndAllowRetryAfterFreeingSpace() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        val other = key.copy(thread = "second")
        val seed = MessageDrafts(temporary.root, "relay", backgroundScope, io)
        for ((thread, text) in listOf(key to "a".repeat(15), other to "b".repeat(15))) {
            val editor = seed.editor(thread)
            editor.enter()
            runCurrent()
            editor.text = text
            editor.leave()
            runCurrent()
        }
        // Include the actual owner headers in the disk budget, with room for a small extension.
        val bytes = temporary.root.walk().filter(File::isFile).sumOf(File::length) + 10
        fun repository() =
            MessageDrafts(
                temporary.root,
                "relay",
                backgroundScope,
                io,
                maxFiles = 2,
                maxBytes = bytes,
            )
        val drafts = repository()
        val first = drafts.editor(key)
        val second = drafts.editor(other)
        val third = drafts.editor(null)
        listOf(first, second, third).forEach { it.enter() }
        runCurrent()
        third.text = "c"
        third.save()
        runCurrent()
        assertEquals(DraftProblem.Full, third.problem)

        // This edit fits the character count, but the encoded record exceeds the byte budget.
        first.text = "界".repeat(16)
        first.save()
        runCurrent()
        assertEquals(DraftProblem.Full, first.problem)
        val fromDisk = repository().editor(key)
        fromDisk.enter()
        runCurrent()
        assertEquals("a".repeat(15), fromDisk.text)
        fromDisk.leave()

        second.discard()
        runCurrent()
        first.retry()
        runCurrent()
        assertEquals(null, first.problem)
        first.text = "a"
        first.save()
        runCurrent()
        third.retry()
        runCurrent()
        val restored = repository().editor(null)
        restored.enter()
        runCurrent()
        assertEquals("c", restored.text)
    }

    @Test
    fun attachmentOnlyDraftRestoresItsRequestAndKeepsFilesChangedDuringASend() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io)
        val first = repository().editor(key)
        val file = Attachment("/host/file", "file\n名.png", "image/png")
        first.enter()
        runCurrent()
        first.attachments = listOf(file)
        val id = first.requestId
        first.leave()
        runCurrent()
        val restored = repository().editor(key)
        restored.enter()
        runCurrent()
        assertEquals("", restored.text)
        assertEquals(listOf(file), restored.attachments)
        assertEquals(id, restored.restoredRequestId)
        val finish = restored.submit()
        assertTrue(finish(false))
        assertEquals(listOf(file), restored.attachments)
        val earlierReceipt = restored.submit()
        val replacement = file.copy(path = "/host/other")
        restored.attachments = listOf(replacement)
        assertFalse(earlierReceipt(true))
        assertEquals(listOf(replacement), restored.attachments)
        assertFalse(id == restored.requestId)
        val currentReceipt = restored.submit()
        assertTrue(currentReceipt(true))
        restored.leave()
        runCurrent()
        assertTrue(temporary.root.walk().none(File::isFile))
    }

    @Test
    fun emptyQueuedEditRestoresIndependentlyOfTheComposerAndCanBeDiscarded() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io)
        val drafts = repository()
        val composer = drafts.editor(key)
        val queued = drafts.editor(key, "queued-item")
        composer.enter()
        queued.enter()
        runCurrent()
        assertFalse(queued.hasText)
        composer.text = "New message"
        queued.text = ""
        composer.leave()
        queued.leave()
        runCurrent()
        val recovered = repository().editor(key, "queued-item")
        recovered.enter()
        runCurrent()
        assertTrue(recovered.hasText)
        assertEquals("", recovered.text)
        recovered.discard()
        recovered.leave()
        runCurrent()
        val fresh = repository()
        val cleared = fresh.editor(key, "queued-item")
        val message = fresh.editor(key)
        cleared.enter()
        message.enter()
        runCurrent()
        assertFalse(cleared.hasText)
        assertEquals("New message", message.text)
    }

    @Test
    fun aCurrentOwnersRemovalReclaimsAnUntouchedDraftAndFreesItsQuota() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io, maxFiles = 1)
        val first = repository()
        val queued = first.editor(key, "message")
        queued.enter()
        runCurrent()
        queued.openQueuedEdit()
        queued.editQueuedText("changed", "original")
        queued.editQueuedText("original", "original")
        queued.leave()
        runCurrent()
        val restored = repository()
        val second = restored.editor(null)
        second.enter()
        runCurrent()
        second.text = "New draft"
        second.save()
        runCurrent()
        assertEquals(DraftProblem.Full, second.problem)
        restored.updatePresence({ null }) { thread, _ ->
            if (thread.host == "another") false else null
        }
        runCurrent()
        assertEquals(1, temporary.root.walk().count(File::isFile))
        restored.updatePresence({ null }) { thread, message ->
            if (thread == key && message == "message") false else null
        }
        runCurrent()
        assertTrue(temporary.root.walk().none(File::isFile))
        second.retry()
        runCurrent()
        assertEquals(null, second.problem)
        assertEquals(1, temporary.root.walk().count(File::isFile))
    }

    @Test
    fun changedEditsRemainReachableAfterRecreationAndAnOlderSaveCannotDiscardThem() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io)
        val first = repository()
        val queued = first.editor(key, "message")
        queued.enter()
        runCurrent()
        queued.openQueuedEdit()
        queued.editQueuedText("Earlier revision", "Original")
        val earlierSave = queued.requestId
        queued.editQueuedText("Keep this edit", "Original")
        assertFalse(queued.discardIfCurrent(earlierSave))
        queued.leave()
        runCurrent()
        val fresh = repository()
        runCurrent()
        val recovered = fresh.recoveredDrafts.value.single()
        assertEquals(key, recovered.thread)
        fresh.updatePresence({ null }) { _, _ -> true }
        assertTrue(fresh.recoveredDrafts.value.isEmpty())
        fresh.updatePresence({ null }) { _, _ -> false }
        val editor = fresh.editor(fresh.recoveredDrafts.value.single())
        editor.enter()
        runCurrent()
        assertEquals("Keep this edit", editor.text)
        assertTrue(editor.discardIfCurrent(editor.requestId))
        editor.leave()
        runCurrent()
        assertTrue(temporary.root.walk().none(File::isFile))
    }

    @Test
    fun unknownLegacyQueuedFileCanBeOpenedWithoutItsRow() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io)
        val first = repository().editor(key, "message")
        first.enter()
        runCurrent()
        first.openQueuedEdit()
        first.leave()
        runCurrent()
        val file = temporary.root.walk().single(File::isFile)
        DataOutputStream(file.outputStream()).use {
            it.writeUTF("old-request")
            it.write("Recovered from an older build".toByteArray())
        }
        val fresh = repository()
        fresh.updatePresence({ null }) { _, _ -> false }
        runCurrent()
        val unassigned = fresh.recoveredDrafts.value.single()
        assertEquals(null, unassigned.thread)
        val recovery = fresh.editor(unassigned)
        recovery.enter()
        runCurrent()
        assertEquals("Recovered from an older build", recovery.text)
        recovery.leave()
        val reopened = fresh.editor(key, "message")
        reopened.enter()
        runCurrent()
        assertEquals(key, fresh.recoveredDrafts.value.single().thread)
        assertEquals("Recovered from an older build", reopened.text)
        reopened.leave()
        runCurrent()
        val afterAssociation = repository()
        runCurrent()
        assertEquals(key, afterAssociation.recoveredDrafts.value.single().thread)
    }

    @Test
    fun deletedThreadComposerAndAttachmentOnlyDraftStayRecoverableWithoutTheirRows() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io)
        val original = repository()
        val attachmentKey = key.copy(thread = "files")
        val text = original.editor(key)
        val files = original.editor(attachmentKey)
        val sheet = original.editor(null)
        listOf(text, files, sheet).forEach { it.enter() }
        runCurrent()
        val attachment = Attachment("/host/file", "plans.png", "image/png")
        text.text = "Unsent changes"
        files.attachments = listOf(attachment)
        sheet.text = "Keep in new message"
        val request = text.requestId
        val fileRequest = files.requestId
        listOf(text, files, sheet).forEach { it.leave() }
        runCurrent()
        val fresh = repository()
        fresh.updatePresence({ true }) { _, _ -> null }
        runCurrent()
        assertTrue(fresh.recoveredDrafts.value.isEmpty())
        fresh.updatePresence({ thread -> if (thread == key) false else null }) { _, _ -> true }
        val recovered = fresh.recoveredDrafts.value.associateBy { it.thread }
        assertEquals(setOf(key, attachmentKey), recovered.keys)
        assertTrue(recovered.values.none { it.isQueued })
        val composer = fresh.editor(recovered.getValue(key))
        val attached = fresh.editor(recovered.getValue(attachmentKey))
        composer.enter()
        attached.enter()
        runCurrent()
        assertEquals("Unsent changes", composer.text)
        assertEquals(request, composer.restoredRequestId)
        assertEquals(listOf(attachment), attached.attachments)
        assertEquals(fileRequest, attached.restoredRequestId)
        assertTrue(composer.discardIfCurrent(request))
        runCurrent()
        assertEquals(listOf(attachmentKey), fresh.recoveredDrafts.value.map { it.thread })
    }

    @Test
    fun oldUnassignedComposerRetainsItsRequestAndAttachmentReferencesWhenItsThreadReturns() =
        runTest {
            val io = StandardTestDispatcher(testScheduler)
            fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io)
            val seed = repository().editor(key)
            seed.enter()
            runCurrent()
            seed.text = "Seed"
            seed.leave()
            runCurrent()
            val file = temporary.root.walk().single(File::isFile)
            val attachment = Attachment("/from/old", "old.txt", "text/plain")
            DataOutputStream(file.outputStream()).use {
                it.writeUTF("")
                it.writeUTF("old-composer-request")
                it.write(
                    """[{"path":"/from/old","name":"old.txt","mediaType":"text/plain"}]"""
                        .toByteArray()
                )
                it.writeByte(10)
                it.write("Previous version's unsent text".toByteArray())
            }
            val fresh = repository()
            runCurrent()
            val unassigned = fresh.recoveredDrafts.value.single()
            assertEquals(null, unassigned.thread)
            assertFalse(unassigned.isQueued)
            val recovered = fresh.editor(unassigned)
            recovered.enter()
            runCurrent()
            assertEquals("Previous version's unsent text", recovered.text)
            assertEquals(listOf(attachment), recovered.attachments)
            assertEquals("old-composer-request", recovered.restoredRequestId)
            recovered.leave()
            val owned = fresh.editor(key)
            owned.enter()
            runCurrent()
            assertEquals("old-composer-request", owned.requestId)
            owned.leave()
            runCurrent()
            val restarted = repository()
            runCurrent()
            assertEquals(key, restarted.recoveredDrafts.value.single().thread)
            val editor = restarted.editor(key)
            editor.enter()
            runCurrent()
            assertEquals(listOf(attachment), editor.attachments)
            assertEquals("old-composer-request", editor.requestId)
        }

    @Test
    fun unreadableDraftCanBeDiscardedWithoutDeletingARepairedReplacement() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io)
        val original = repository().editor(key)
        original.enter()
        runCurrent()
        original.text = "Recovered safely"
        original.leave()
        runCurrent()
        val file = temporary.root.walk().single(File::isFile)
        val valid = file.readBytes()
        file.writeBytes(byteArrayOf(0x7f))
        val fresh = repository()
        runCurrent()
        val editor = fresh.editor(fresh.recoveredDrafts.value.single())
        editor.enter()
        runCurrent()
        assertTrue(editor.canDiscardUnreadable)
        file.writeBytes(valid)
        assertTrue(editor.discardUnreadable())
        runCurrent()
        assertEquals("Recovered safely", editor.text)
        editor.leave()
        file.writeBytes(byteArrayOf(0x12))
        val retry = repository()
        runCurrent()
        val broken = retry.editor(retry.recoveredDrafts.value.single())
        broken.enter()
        runCurrent()
        assertTrue(broken.discardUnreadable())
        runCurrent()
        assertFalse(file.exists())
        assertTrue(retry.recoveredDrafts.value.isEmpty())
    }

    @Test
    fun cancelDuringTheFirstReadOnlyDiscardsTheDraftIfThatReadSucceeds() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        fun sheet() = MessageDrafts(temporary.root, "relay", backgroundScope, io).editor(null)
        val original = sheet()
        original.enter()
        runCurrent()
        original.text = "Preserve the restored sheet"
        original.leave()
        runCurrent()
        val file = temporary.root.walk().single(File::isFile)
        val valid = file.readBytes()

        val pending = sheet()
        pending.enter()
        pending.discard()
        runCurrent()
        assertTrue(pending.ready)
        assertFalse(file.exists())
        pending.leave()

        file.writeBytes(byteArrayOf(0x7f))
        val damaged = sheet()
        damaged.enter()
        damaged.discard()
        runCurrent()
        assertTrue(damaged.canDiscardUnreadable)
        damaged.discard()
        file.writeBytes(valid)
        damaged.retry()
        damaged.discard()
        runCurrent()
        assertEquals("Preserve the restored sheet", damaged.text)
        assertTrue(valid.contentEquals(file.readBytes()))
    }

    @Test
    fun delayedReceiptKeepsAnEditedDraftEvenWhenItsTextMatches() = runTest {
        val drafts =
            MessageDrafts(
                temporary.root,
                "relay",
                backgroundScope,
                StandardTestDispatcher(testScheduler),
            )
        val first = drafts.editor(null)
        first.enter()
        runCurrent()
        first.text = "First"
        val id = first.requestId
        val receipt = first.submit()
        assertFalse(first.canSubmit)
        first.leave()
        runCurrent()
        val reopened = drafts.editor(null)
        reopened.enter()
        reopened.text = "Second"
        reopened.text = "First"
        assertTrue(reopened.canSubmit)
        assertFalse(receipt(true))
        assertEquals("First", reopened.text)
        assertFalse(id == reopened.requestId)
        val rejection = reopened.submit()
        assertTrue(rejection(false))
        assertEquals("First", reopened.text)
        val accepted = reopened.submit()
        assertTrue(accepted(true))
        assertEquals("", reopened.text)
    }

    @Test
    fun attachmentJsonWithUnknownFutureFieldsDecodesCleanly() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        fun repository() = MessageDrafts(temporary.root, "relay", backgroundScope, io)
        val seed = repository().editor(key)
        seed.enter()
        runCurrent()
        seed.text = "Seed"
        seed.leave()
        runCurrent()
        val file = temporary.root.walk().single(File::isFile)
        DataOutputStream(file.outputStream()).use {
            it.writeUTF("")
            it.writeUTF("future-req")
            it.write(
                """[{"path":"/host/pic.png","name":"pic.png","mediaType":"image/png","futureField":42}]"""
                    .toByteArray()
            )
            it.writeByte(10)
            it.write("Draft with future attachment field".toByteArray())
        }
        val restored = repository().editor(key)
        restored.enter()
        runCurrent()
        assertTrue(restored.ready)
        assertEquals(null, restored.problem)
        assertEquals("Draft with future attachment field", restored.text)
        assertEquals(
            listOf(Attachment("/host/pic.png", "pic.png", "image/png")),
            restored.attachments,
        )
    }
}
