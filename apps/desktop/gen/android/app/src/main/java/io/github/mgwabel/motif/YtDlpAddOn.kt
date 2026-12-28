package io.github.mgwabel.motif

import android.content.Context
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log

/**
 * The yt-dlp add-on (#382): a companion app (`apps/ytdlp-addon`) holding Python and QuickJS as
 * native libraries, which Motif runs from that app's folder (Android won't run programs from
 * Motif's own). Called over JNI from `crates/android-jni`, from any thread.
 */
object YtDlpAddOn {
  // A debug add-on is debug-signed like a debug Motif, and has the same ".dev" id suffix.
  val PACKAGE = if (BuildConfig.DEBUG) "io.github.mgwabel.motif.ytdlp.dev" else "io.github.mgwabel.motif.ytdlp"

  /** The installed add-on; null if there is none or it isn't signed like Motif (another app taking its name). */
  fun installed(context: Context): PackageInfo? {
    val pm = context.packageManager
    val info =
      try {
        if (Build.VERSION.SDK_INT >= 33) pm.getPackageInfo(PACKAGE, PackageManager.PackageInfoFlags.of(0))
        else @Suppress("DEPRECATION") pm.getPackageInfo(PACKAGE, 0)
      } catch (e: PackageManager.NameNotFoundException) {
        return null
      }
    if (pm.checkSignatures(context.packageName, PACKAGE) != PackageManager.SIGNATURE_MATCH) {
      Log.w("Motif", "the yt-dlp add-on isn't signed like Motif; not used")
      return null
    }
    return info
  }

  /**
   * Where the [installed] add-on is, as "native library folder\nversion\nMotif's files folder\ncache
   * folder", or null without one.
   */
  @JvmStatic
  fun find(context: Context): String? {
    val info = installed(context) ?: return null
    val lib = info.applicationInfo?.nativeLibraryDir ?: return null
    val version = "${info.longVersionCode}-${info.lastUpdateTime}"
    return listOf(lib, version, context.noBackupFilesDir.path, context.cacheDir.path).joinToString("\n")
  }
}
