package ai.river.pilot.kit

/**
 * What the app makes of a [DirectLink.Event] when it applies it, later, on
 * its main thread. The pairing it shows and saves is always the one the
 * link has settled on by then, so a late event never leaves the app and the
 * link disagreeing. The event's own message (a failure, a removal, phones
 * turned off, the digits to compare) shows only while it still applies.
 */
object PairingProjection {
    data class Outcome(
        /** The pairing to show and save. */
        val pairing: DirectPairing?,
        /** Shown until the user dismisses it: this phone was removed. */
        val notice: String? = null,
        /** A newer pairing makes an older notice moot. */
        val clearsNotice: Boolean = false,
        /** The pairing attempt's failure, to show. */
        val failure: String? = null,
        /** No pairing attempt is under way any more: stop showing its progress. */
        val attemptEnded: Boolean = false,
        /** Phones were turned off, or the certificate changed, on the River Pilot used now. */
        val suspend: Boolean = false,
        /**
         * The digits the pairing attempt under way shows beside the computer's Allow, or null
         * once the connection that showed them is gone; untouched unless [confirms].
         */
        val digits: String? = null,
        /** This event is about the digits the attempt under way shows. */
        val confirms: Boolean = false,
    )

    /** `event`, emitted at link epoch `emittedAt`, applied when the link is as `now` says. */
    fun apply(
        event: DirectLink.Event,
        emittedAt: Long,
        now: DirectLink.Snapshot,
    ): Outcome =
        when (event) {
            is DirectLink.Event.Paired ->
                // A newer attempt keeps its progress; this pairing is what it goes back to.
                Outcome(now.settled, clearsNotice = !now.attempting, attemptEnded = !now.attempting)
            is DirectLink.Event.PairingFailed ->
                // A newer attempt is under way: this failure is not its own.
                if (now.attempting) {
                    Outcome(now.settled)
                } else {
                    // No reconnect from here: `RelayClient` already retries to the
                    // River Pilot the link went back to (see `PairingRefused`).
                    Outcome(now.settled, failure = event.reason, attemptEnded = true)
                }
            is DirectLink.Event.Removed ->
                Outcome(
                    now.settled,
                    // Paired again with that River Pilot since, as a new device: nothing to tell.
                    notice =
                        if (now.settled?.device == event.pairing.device) {
                            null
                        } else if (event.keyReset) {
                            "${event.pairing.hostName} reset its connection key. Pair again to reconnect."
                        } else {
                            "${event.pairing.hostName} removed this phone. Pair again to reconnect."
                        },
                )
            is DirectLink.Event.Confirm ->
                // Only the attempt under way shows digits, and only while nothing changed since.
                if (now.attempting && emittedAt == now.epoch) Outcome(now.settled, digits = event.digits, confirms = true) else Outcome(now.settled)
            is DirectLink.Event.Updated ->
                // What the link holds now is saved, however many updates came since.
                Outcome(now.settled)
            is DirectLink.Event.Suspended ->
                // Changes no target: it still applies only if nothing changed since.
                Outcome(now.settled, suspend = emittedAt == now.epoch)
        }

    /** The thread to keep open once `settled` is the pairing: one of its own River Pilot, or none. */
    fun route(
        route: ThreadKey?,
        settled: DirectPairing?,
    ): ThreadKey? = route?.takeIf { settled != null && it.host == settled.hostId }
}
