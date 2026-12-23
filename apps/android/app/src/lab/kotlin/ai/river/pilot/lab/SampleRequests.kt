package ai.river.pilot.lab

import ai.river.pilot.R
import ai.river.pilot.kit.ActionFeedback
import ai.river.pilot.kit.Answer
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ModelList
import ai.river.pilot.kit.ModelOption
import ai.river.pilot.kit.ModelSettings
import ai.river.pilot.kit.QuestionDraft
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.ui.ApprovalContent
import ai.river.pilot.ui.ModelCatalog
import ai.river.pilot.ui.ModelPickerContent
import ai.river.pilot.ui.Note
import ai.river.pilot.ui.QuestionContent
import ai.river.pilot.ui.QuestionPlacement
import ai.river.pilot.ui.RecordedQuestion
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.res.stringResource

/** Kept outside the dock so that collapsing the card doesn't discard a written answer. */
internal class SampleAnswers(initial: QuestionDraft = QuestionDraft()) {
    var draft by mutableStateOf(initial)
        private set

    fun change(id: String, update: (Answer) -> Answer) {
        val answer = update(draft.answers[id] ?: Answer())
        draft = draft.copy(answers = draft.answers + (id to answer))
    }

    fun explain(id: String) {
        draft = draft.copy(explanations = draft.explanations + (id to id))
    }
}

@Composable
internal fun SampleQuestion(
    item: Item,
    answers: SampleAnswers = remember(item.id) { SampleAnswers() },
    docked: Boolean = false,
    expanded: Boolean = false,
    onExplain: (String) -> Unit = {},
    onAnswered: (Answer) -> Unit,
) {
    QuestionContent(
        item,
        answers.draft,
        online = true,
        allowSkip = true,
        placement = if (docked) QuestionPlacement.Docked else QuestionPlacement.Inline,
        dictatingAnswer = false,
        onChange = answers::change,
        onAnswer = { onAnswered(answers.draft.answers.values.first()) },
        onDismiss = { onAnswered(Answer()) },
        onExplain = { id, prompt ->
            answers.explain(id)
            onExplain(prompt)
        },
        explanation = { Note(stringResource(R.string.question_explain_sent)) },
        history = { RecordedQuestion(item) },
        initiallyReading = expanded,
    )
}

@Composable
internal fun SampleApproval(
    item: Item,
    computer: String,
    docked: Boolean = false,
    onRespond: (Boolean) -> Unit,
) {
    ApprovalContent(
        item,
        computer,
        docked,
        online = true,
        feedback = ActionFeedback.Ready,
        submitted = null,
        onRespond = onRespond,
        waitNote = null,
    )
}

private val models =
    ModelList(
        models =
            listOf(
                ModelOption("sample-large", "sample", listOf("low", "medium", "high")),
                ModelOption("sample-fast", "sample", listOf("low", "medium", "high")),
            ),
        defaultModel = "sample-large",
        defaultEffort = "medium",
    )

@Composable
internal fun SampleModelPicker(
    initial: ModelSettings?,
    onDismiss: () -> Unit,
    reset: (() -> Unit)? = null,
    thread: RiverPilotThread? = null,
    selection: ModelSettings? = null,
    query: String = "",
    apply: (ModelSettings) -> Unit,
) {
    ModelPickerContent(
        "studio" to thread?.id,
        ModelCatalog.Loaded(models),
        thread,
        initial,
        onDismiss,
        reset,
        retry = {},
        initialSelection = selection,
        initialQuery = query,
    ) { picked ->
        apply(picked)
        true
    }
}
