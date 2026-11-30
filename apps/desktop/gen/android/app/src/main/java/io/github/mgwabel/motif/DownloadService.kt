package io.github.mgwabel.motif

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat

/**
 * What the engine is downloading from linked engines (`DownloadStatus`), told by `apps/desktop/src/media.rs`
 * straight over JNI: a plugin call would hang once the activity is gone (the app swiped away). While songs are waiting, [DownloadService] runs in the foreground, so
 * Android keeps the app (and the engine, which does the downloading) going with it closed and the
 * screen off. When the network is metered and mobile data isn't allowed, the engine pauses and the
 * notification says so.
 */
object Downloads {
  private var waiting = 0
  /** The songs coming now together, in percent; -1 before their first bytes. */
  private var percent = -1
  private var paused = false
  /** The last attempt failed; the retry comes by itself, and the service stays up meanwhile. */
  private var failed = false
  /** Whether [DownloadService] is running. */
  var running = false
  /** Asked to start, and not in the foreground yet (see [started]). */
  private var starting = false

  private const val CHANNEL = "downloads"
  const val NOTIFICATION = 2

  private val main = Handler(Looper.getMainLooper())

  /** Called from any thread. */
  @JvmStatic
  fun show(context: Context, waiting: Int, percent: Int, paused: Boolean, failed: Boolean) {
    val app = context.applicationContext
    main.post {
      this.waiting = waiting
      this.percent = percent
      this.paused = paused
      this.failed = failed
      sync(app)
    }
  }

  private fun sync(context: Context) {
    val service = Intent(context, DownloadService::class.java)
    when {
      // Stopped before it reached the foreground, Android kills the app; a starting service stops itself.
      waiting == 0 -> if (!starting) context.stopService(service)
      running -> context.getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification(context))
      !starting -> try {
        ContextCompat.startForegroundService(context, service)
        starting = true
      } catch (e: IllegalStateException) {
        // Android 12+ refuses while the app is in the background (downloads that began there):
        // they carry on until the system freezes the app, and with the notification once it is opened.
        Log.w("Motif", "can't start the download service", e)
      }
    }
  }

  /** Called by [MediaPlugin.onResume], which can start the service the background couldn't. */
  fun resume(context: Context) = sync(context)

  /** [service] is in the foreground; it stops if the downloads finished meanwhile. */
  fun started(service: Service) {
    starting = false
    if (waiting == 0) service.stopSelf()
  }

  fun notification(context: Context): Notification {
    context.getSystemService(NotificationManager::class.java).createNotificationChannel(
      NotificationChannel(CHANNEL, "Downloads", NotificationManager.IMPORTANCE_LOW)
    )
    val songs = if (waiting == 1) "1 song" else "$waiting songs"
    return NotificationCompat.Builder(context, CHANNEL)
      .setSmallIcon(android.R.drawable.stat_sys_download)
      .setContentTitle(if (paused) "Downloads paused" else if (failed) "Downloads waiting" else "Downloading $songs")
      .setContentText(if (paused) "$songs waiting for Wi-Fi" else if (failed) "$songs waiting for a connection" else null)
      .setProgress(100, percent.coerceAtLeast(0), !paused && !failed && percent < 0)
      .setContentIntent(
        PendingIntent.getActivity(context, 0, Intent(context, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
      )
      .setOnlyAlertOnce(true)
      .setOngoing(true)
      .build()
  }
}

/** Keeps the app in the foreground while [Downloads] has songs to download. */
class DownloadService : Service() {
  override fun onCreate() {
    super.onCreate()
    Downloads.running = true
    Background.report()
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    ServiceCompat.startForeground(
      this, Downloads.NOTIFICATION, Downloads.notification(this),
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC else 0
    )
    Downloads.started(this)
    // Without the engine (the process died) there is nothing to restart.
    return START_NOT_STICKY
  }

  /** Android 15 gives dataSync 6 hours a day, then needs it stopped within seconds; it may not start again until the app is opened (see [Downloads.sync]). */
  override fun onTimeout(startId: Int, fgsType: Int) = stopSelf()

  override fun onDestroy() {
    Downloads.running = false
    Background.report()
    super.onDestroy()
  }

  override fun onBind(intent: Intent?): IBinder? = null
}
