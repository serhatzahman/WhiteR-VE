package com.whiterve.android.data

import android.content.Context
import com.whiterve.android.R
import com.whiterve.android.bridge.BridgeException
import com.whiterve.android.bridge.Verdict

/** What someone can understand and do something about. */
fun Context.explain(problem: BridgeException): String = when (problem) {
    is BridgeException.LoggedOut -> getString(R.string.login_lost)
    is BridgeException.UnknownCertificate -> getString(R.string.certificate_unknown)
    is BridgeException.ChangedCertificate -> getString(R.string.certificate_changed)
    is BridgeException.Unreachable -> getString(R.string.error_unreachable, problem.reason)
    is BridgeException.NotApproved -> getString(
        when (problem.verdict) {
            Verdict.DENIED -> R.string.error_denied
            Verdict.USED -> R.string.error_already_approved
            Verdict.EXPIRED -> R.string.error_expired
            Verdict.UNANSWERED -> R.string.error_unanswered
        },
    )
    is BridgeException.Refused -> problem.reason
    is BridgeException.Failed -> problem.reason
}
