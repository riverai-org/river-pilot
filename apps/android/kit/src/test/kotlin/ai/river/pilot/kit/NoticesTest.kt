package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith

class NoticesTest {
    private fun numbered(lines: Int) = (1..lines).joinToString("\n") { "line $it" }

    @Test
    fun cutsTheFileIntoParagraphsOfWholeLinesAndLosesNone() {
        val text = "MIT License\n\nCopyright (c) 2015\n\n\n${numbered(Notices.BLOCK_LINES * 2 + 5)}\n  \nend\n"
        val blocks = Notices.blocks(text)
        assertEquals(listOf(1, 1, 40, 40, 5, 1), blocks.map { it.split("\n").size })
        assertEquals(listOf("MIT License", "Copyright (c) 2015"), blocks.take(2))
        assertEquals(text.split("\n").filter { it.isNotBlank() }, blocks.flatMap { it.split("\n") })
        assertEquals(listOf("one", "two"), Notices.blocks("one\ntwo", lines = 1))
        assertEquals(emptyList(), Notices.blocks(""))
        assertFailsWith<IllegalArgumentException> { Notices.blocks("one", lines = 0) }
    }
}
