package io.github.mgwabel.motif

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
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
 * Keeps other devices able to reach the phone with Motif in the background, told by
 * `apps/desktop/src/media.rs` straight over JNI, as [Downloads]. Without [ReachService], Android
 * freezes the app seconds after it leaves the screen unless something is playing, and stops naming
 * the Wi-Fi, which closes the LAN (`apps/desktop/src/wifi.rs`).
 */
object Reach {
  private var wanted = false
  /** Asked to start, and not in the foreground yet (see [started]). */
  private var starting = false

  private const val CHANNEL = "reach"
  const val NOTIFICATION = 3

  private val main = Handler(Looper.getMainLooper())

  /** Called from any thread. */
  @JvmStatic
  fun keep(context: Context, on: Boolean) {
    val app = context.applicationContext
    main.post {
      wanted = on
      sync(app)
    }
  }

  private fun sync(context: Context) {
    val service = Intent(context, ReachService::class.java)
    when {
      // Stopped before it reached the foreground, Android kills the app; a starting service stops itself.
      !wanted -> if (!starting) context.stopService(service)
      // Also while running: it takes the location type up again if it had to start without.
      !starting -> try {
        ContextCompat.startForegroundService(context, service)
        starting = true
      } catch (e: IllegalStateException) {
        // Android 12+ refuses while the app is in the background: it starts once the app is opened ([resume]).
        Log.w("Motif", "can't start the reach service", e)
      }
    }
  }

  /** Called by [MediaPlugin.onResume], which can start the service the background couldn't. */
  fun resume(context: Context) = sync(context)

  /** [service] is in the foreground; it stops if nobody needs it any more. */
  fun started(service: Service) {
    starting = false
    if (!wanted) service.stopSelf()
  }

  fun notification(context: Context): Notification {
    context.getSystemService(NotificationManager::class.java).createNotificationChannel(
      NotificationChannel(CHANNEL, "Other devices", NotificationManager.IMPORTANCE_LOW)
    )
    return NotificationCompat.Builder(context, CHANNEL)
      .setSmallIcon(android.R.drawable.stat_notify_sync_noanim)
      .setContentTitle("Your other devices can reach Motif")
      .setContentText("Turn off under Settings, Devices, Other devices")
      .setContentIntent(
        PendingIntent.getActivity(context, 0, Intent(context, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
      )
      .setOnlyAlertOnce(true)
      .setOngoing(true)
      .build()
  }
}

/** Keeps the app in the foreground while [Reach] is wanted. */
class ReachService : Service() {
  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    val device = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE else 0
    // Started with the app on screen, this type keeps "while in use" Location, and so the Wi-Fi's name.
    val location =
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
        checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED
      ) ServiceInfo.FOREGROUND_SERVICE_TYPE_LOCATION else 0
    try {
      foreground(device or location)
    } catch (e: SecurityException) {
      // Android 14+ refuses the location type if the app left the screen meanwhile.
      Log.w("Motif", "the reach service runs without the Wi-Fi's name", e)
      foreground(device)
    }
    Reach.started(this)
    // Without the engine (the process died) there is nothing to restart.
    return START_NOT_STICKY
  }

  private fun foreground(types: Int) =
    ServiceCompat.startForeground(this, Reach.NOTIFICATION, Reach.notification(this), types)

  override fun onBind(intent: Intent?): IBinder? = null
}
