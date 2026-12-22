package ai.river.pilot.lab

import androidx.compose.runtime.Composable
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.tooling.preview.PreviewParameter

internal class Inbox1States : SceneParameters(Group.Inbox, 0)

@Preview(group = "Needs you", name = "1–7", widthDp = 402, heightDp = 874)
@Composable
private fun Inbox1Preview(@PreviewParameter(Inbox1States::class) id: String) {
    PreviewScene(id)
}

internal class Inbox2States : SceneParameters(Group.Inbox, 7)

@Preview(group = "Needs you", name = "8–14", widthDp = 402, heightDp = 874)
@Composable
private fun Inbox2Preview(@PreviewParameter(Inbox2States::class) id: String) {
    PreviewScene(id)
}

internal class Inbox3States : SceneParameters(Group.Inbox, 14)

@Preview(group = "Needs you", name = "15–17", widthDp = 402, heightDp = 874)
@Composable
private fun Inbox3Preview(@PreviewParameter(Inbox3States::class) id: String) {
    PreviewScene(id)
}
