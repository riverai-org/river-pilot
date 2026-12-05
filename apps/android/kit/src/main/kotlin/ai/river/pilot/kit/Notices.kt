package ai.river.pilot.kit

/**
 * The text of THIRD-PARTY-NOTICES.txt, which a release build carries, as Settings shows it: one
 * block per paragraph, the lines between blank ones, each cut into blocks of at most [lines] lines.
 * Every line that is not blank is kept, in order. A list lays out only the blocks near what shows,
 * and each is its own element for TalkBack.
 */
object Notices {
    const val BLOCK_LINES = 40

    fun blocks(
        text: String,
        lines: Int = BLOCK_LINES,
    ): List<String> {
        require(lines > 0) { "a block holds at least one line" }
        val blocks = mutableListOf<String>()
        val paragraph = mutableListOf<String>()
        fun close() {
            paragraph.chunked(lines).forEach { blocks += it.joinToString("\n") }
            paragraph.clear()
        }
        for (line in text.split("\n")) {
            if (line.isBlank()) close() else paragraph += line
        }
        close()
        return blocks
    }
}
