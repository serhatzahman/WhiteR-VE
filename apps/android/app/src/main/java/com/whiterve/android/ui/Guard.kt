package com.whiterve.android.ui

import androidx.biometric.BiometricManager
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_WEAK
import androidx.biometric.BiometricManager.Authenticators.DEVICE_CREDENTIAL
import androidx.biometric.BiometricPrompt
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import com.whiterve.android.R
import javax.crypto.Cipher
import kotlin.coroutines.resume
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.suspendCancellableCoroutine

val LocalGuard = staticCompositionLocalOf<Guard> { error("there is no activity") }

/** Asks who is holding the phone. */
class Guard(private val activity: FragmentActivity) {
    private val manager = BiometricManager.from(activity)

    /** Whether the phone can recognize anybody, with a fingerprint, a face, or its PIN. */
    val canConfirm
        get() = manager.canAuthenticate(BIOMETRIC_WEAK or DEVICE_CREDENTIAL) == BiometricManager.BIOMETRIC_SUCCESS

    /** Whether keys can be tied to a fingerprint or face. */
    val canLock get() = manager.canAuthenticate(BIOMETRIC_STRONG) == BiometricManager.BIOMETRIC_SUCCESS

    suspend fun confirm(what: String): Boolean = suspendCancellableCoroutine { done ->
        val info = BiometricPrompt.PromptInfo.Builder()
            .setTitle(activity.getString(R.string.confirm_title))
            .setSubtitle(what)
            .setAllowedAuthenticators(BIOMETRIC_WEAK or DEVICE_CREDENTIAL)
            .build()
        prompt(done, success = { true }, failure = false).authenticate(info)
    }

    /** Returns the cipher once it can be used, or `null` if nobody was recognized. */
    suspend fun unlock(cipher: Cipher): Cipher? = suspendCancellableCoroutine { done ->
        val info = BiometricPrompt.PromptInfo.Builder()
            .setTitle(activity.getString(R.string.unlock_title))
            .setNegativeButtonText(activity.getString(R.string.cancel))
            .setAllowedAuthenticators(BIOMETRIC_STRONG)
            .setConfirmationRequired(false)
            .build()
        prompt(done, success = { it.cryptoObject?.cipher }, failure = null)
            .authenticate(info, BiometricPrompt.CryptoObject(cipher))
    }

    private fun <T> prompt(
        done: CancellableContinuation<T>,
        success: (BiometricPrompt.AuthenticationResult) -> T,
        failure: T,
    ): BiometricPrompt {
        val prompt = BiometricPrompt(
            activity,
            ContextCompat.getMainExecutor(activity),
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    if (done.isActive) done.resume(success(result))
                }

                override fun onAuthenticationError(code: Int, message: CharSequence) {
                    if (done.isActive) done.resume(failure)
                }
            },
        )
        done.invokeOnCancellation { activity.runOnUiThread(prompt::cancelAuthentication) }
        return prompt
    }
}
