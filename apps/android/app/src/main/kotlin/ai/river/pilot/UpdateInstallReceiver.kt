package ai.river.pilot

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * Unexported receiver for `PackageInstaller.Session.commit` status callbacks.
 *
 * When the app model is already alive in this process, dispatches directly to
 * [AppUpdateController.onInstallResult]. When Android wakes a fresh process for a status broadcast
 * (such as `STATUS_SUCCESS` right after self-replacement), handles persisted state cleanup directly
 * without constructing `AppModel` or starting relay/Iroh connections.
 */
class UpdateInstallReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != ACTION_INSTALL_STATUS) return
        val app = context.applicationContext as? RiverPilotApplication
        val liveModel = app?.initializedModelOrNull()
        if (liveModel != null) {
            liveModel.updates.onInstallResult(intent)
        } else {
            AppUpdateController.handleColdBroadcast(context.applicationContext, intent)
        }
    }

    companion object {
        const val ACTION_INSTALL_STATUS = "ai.river.pilot.action.UPDATE_INSTALL_STATUS"
        const val EXTRA_NONCE = "ai.river.pilot.extra.UPDATE_NONCE"
    }
}
