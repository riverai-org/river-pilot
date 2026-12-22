package ai.river.pilot.lab

import androidx.compose.runtime.Composable
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.tooling.preview.PreviewParameter

internal class PullRequests1States : SceneParameters(Group.PullRequests, 0)

@Preview(group = "Pull requests", name = "1–7", widthDp = 402, heightDp = 874)
@Composable
private fun PullRequests1Preview(@PreviewParameter(PullRequests1States::class) id: String) {
    PreviewScene(id)
}

internal class PullRequests2States : SceneParameters(Group.PullRequests, 7)

@Preview(group = "Pull requests", name = "8–13", widthDp = 402, heightDp = 874)
@Composable
private fun PullRequests2Preview(@PreviewParameter(PullRequests2States::class) id: String) {
    PreviewScene(id)
}
