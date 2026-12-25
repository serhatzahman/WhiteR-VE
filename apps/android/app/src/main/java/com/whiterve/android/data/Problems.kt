package com.whiterve.android.data

import android.content.Context
import com.whiterve.android.R
import com.whiterve.android.bridge.BridgeException

/** What someone can understand and do something about. */
fun Context.explain(problem: BridgeException): String = when (problem) {
    is BridgeException.LoggedOut -> getString(R.string.login_lost)
    is BridgeException.UnknownCertificate -> getString(R.string.certificate_unknown)
    is BridgeException.ChangedCertificate -> getString(R.string.certificate_changed)
    is BridgeException.Unreachable -> getString(R.string.error_unreachable, problem.reason)
    is BridgeException.NotApproved -> getString(R.string.error_not_approved, problem.reason)
    is BridgeException.Refused -> problem.reason
    is BridgeException.Failed -> problem.reason
}
