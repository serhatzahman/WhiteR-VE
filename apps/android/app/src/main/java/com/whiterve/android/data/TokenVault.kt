package com.whiterve.android.data

import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import androidx.core.content.edit
import java.security.GeneralSecurityException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** Opens the notices of a cluster, and nothing else. */
data class SavedAccess(val id: String, val token: String)

/**
 * Logins and the keys of WireGuard, encrypted with keys of the Android Keystore that never leave the phone. The key for
 * locked logins only works right after someone has shown a fingerprint or face.
 */
class TokenVault(context: Context) {
    private val file = context.getSharedPreferences("vault", Context.MODE_PRIVATE)

    private class Entry(val isLocked: Boolean, val iv: ByteArray, val content: ByteArray)

    private fun entry(cluster: String): Entry? {
        val parts = file.getString(cluster, null)?.split(':') ?: return null
        val (lock, iv, content) = parts.takeIf { it.size == 3 } ?: return null
        return Entry(lock == LOCKED, Base64.decode(iv, Base64.NO_WRAP), Base64.decode(content, Base64.NO_WRAP))
    }

    fun has(cluster: String) = entry(cluster) != null

    fun isLocked(cluster: String) = entry(cluster)?.isLocked == true

    /** With `locked`, someone has to be recognized before it can be used. */
    fun cipherToSave(locked: Boolean): Cipher = try {
        encrypting(locked)
    } catch (_: GeneralSecurityException) {
        // The key ends with the fingerprints it was made for.
        keys().deleteEntry(alias(locked))
        encrypting(locked)
    }

    private fun encrypting(locked: Boolean) = Cipher.getInstance(TRANSFORMATION).apply {
        init(Cipher.ENCRYPT_MODE, key(locked) ?: makeKey(locked))
    }

    fun save(cluster: String, token: String, cipher: Cipher, locked: Boolean) {
        cipher.updateAAD(cluster.toByteArray())
        val content = cipher.doFinal(token.toByteArray())
        val parts = listOf(cipher.iv, content).map { Base64.encodeToString(it, Base64.NO_WRAP) }
        file.edit { putString(cluster, (listOf(if (locked) LOCKED else OPEN) + parts).joinToString(":")) }
    }

    /** `null` if there is nothing to read, or if the key is gone. */
    fun cipherToRead(cluster: String): Cipher? {
        val entry = entry(cluster) ?: return null
        val key = key(entry.isLocked) ?: return null
        return try {
            Cipher.getInstance(TRANSFORMATION).apply {
                init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, entry.iv))
            }
        } catch (_: GeneralSecurityException) {
            null
        }
    }

    fun read(cluster: String, cipher: Cipher): String? {
        val entry = entry(cluster) ?: return null
        return try {
            cipher.updateAAD(cluster.toByteArray())
            String(cipher.doFinal(entry.content))
        } catch (_: GeneralSecurityException) {
            null
        }
    }

    /** Only if nobody has to be recognized for it. */
    fun readOpen(cluster: String): String? {
        if (isLocked(cluster)) return null
        return cipherToRead(cluster)?.let { read(cluster, it) }
    }

    /** Only the login ends. */
    fun forget(cluster: String) = file.edit { remove(cluster) }

    /**
     * WireGuard configuration of a cluster. Without a login it opens nothing, so that nobody has
     * to be recognized for it.
     */
    fun tunnel(cluster: String): String? = readOpen(TUNNEL + cluster)

    fun saveTunnel(cluster: String, configuration: String?) = saveOpen(TUNNEL + cluster, configuration)

    /** Nobody has to be recognized for it, because the phone uses it while nobody is looking. */
    fun access(cluster: String): SavedAccess? {
        val parts = readOpen(NOTICES + cluster)?.split(' ')?.takeIf { it.size == 2 } ?: return null
        return SavedAccess(parts[0], parts[1])
    }

    fun saveAccess(cluster: String, access: SavedAccess?) = saveOpen(NOTICES + cluster, access?.run { "$id $token" })

    private fun saveOpen(name: String, content: String?) {
        if (content == null) forget(name) else save(name, content, cipherToSave(false), false)
    }

    private fun keys() = KeyStore.getInstance(PROVIDER).apply { load(null) }

    private fun alias(locked: Boolean) = if (locked) "whiter-login-locked" else "whiter-login"

    private fun key(locked: Boolean) = keys().getKey(alias(locked), null) as SecretKey?

    private fun makeKey(locked: Boolean): SecretKey {
        val purposes = KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
        val spec = KeyGenParameterSpec.Builder(alias(locked), purposes)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
        if (locked) {
            spec.setUserAuthenticationRequired(true).setInvalidatedByBiometricEnrollment(true)
            // Every single use has to be confirmed. This is the default of older versions.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                spec.setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG)
            }
        }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
        generator.init(spec.build())
        return generator.generateKey()
    }

    private companion object {
        const val PROVIDER = "AndroidKeyStore"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
        const val TAG_BITS = 128
        const val LOCKED = "locked"
        const val OPEN = "open"
        const val TUNNEL = "tunnel/"
        const val NOTICES = "notices/"
    }
}
