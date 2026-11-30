package io.github.mgwabel.motif

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Secrets encrypted with an AES key that never leaves the Android Keystore, kept in
 * private preferences. Called over JNI from `apps/desktop/src/secrets.rs` (`crates/android-jni`),
 * which works with no activity, from any thread.
 */
object Secrets {
  /** The secret under `key`, null when there is none (or it can't be read, e.g. restored from a backup without its key). */
  @JvmStatic
  fun get(context: Context, key: String): String? =
    prefs(context).getString(key, null)?.let {
      try {
        decrypt(key, it)
      } catch (e: Exception) {
        null
      }
    }

  /** Stores `value` under `key`, or forgets it if `value` is null. Throws when it can't. */
  @JvmStatic
  fun set(context: Context, key: String, value: String?) {
    val edit = prefs(context).edit()
    if (value != null) edit.putString(key, encrypt(key, value)) else edit.remove(key)
    if (!edit.commit()) throw IllegalStateException("can't save the secret")
  }

  private fun prefs(context: Context) =
    context.applicationContext.getSharedPreferences("secrets", Context.MODE_PRIVATE)

  private fun encrypt(key: String, value: String): String {
    val cipher = Cipher.getInstance(TRANSFORMATION)
    cipher.init(Cipher.ENCRYPT_MODE, keystoreKey())
    // Ties the ciphertext to its name, so one secret can't be swapped for another.
    cipher.updateAAD(key.toByteArray())
    return Base64.encodeToString(cipher.iv + cipher.doFinal(value.toByteArray()), Base64.NO_WRAP)
  }

  private fun decrypt(key: String, stored: String): String {
    val bytes = Base64.decode(stored, Base64.NO_WRAP)
    val cipher = Cipher.getInstance(TRANSFORMATION)
    cipher.init(Cipher.DECRYPT_MODE, keystoreKey(), GCMParameterSpec(128, bytes, 0, IV_SIZE))
    cipher.updateAAD(key.toByteArray())
    return String(cipher.doFinal(bytes, IV_SIZE, bytes.size - IV_SIZE))
  }

  private fun keystoreKey(): SecretKey {
    val store = KeyStore.getInstance(KEYSTORE).apply { load(null) }
    (store.getKey(ALIAS, null) as SecretKey?)?.let { return it }
    val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
    generator.init(
      KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
        .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
        .build()
    )
    return generator.generateKey()
  }

  private const val KEYSTORE = "AndroidKeyStore"
  private const val ALIAS = "motif-secrets"
  private const val TRANSFORMATION = "AES/GCM/NoPadding"
  private const val IV_SIZE = 12
}
