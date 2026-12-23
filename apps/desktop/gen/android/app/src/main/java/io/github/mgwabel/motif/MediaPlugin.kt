package io.github.mgwabel.motif

import android.Manifest
import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.database.ContentObserver
import android.graphics.BitmapFactory
import android.location.LocationManager
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.net.wifi.WifiInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.core.location.LocationManagerCompat
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class ListenArgs {
  lateinit var channel: Channel
}

@InvokeArg
class VolumeArgs {
  var index: Int = 0
}

/** The Rust side is `apps/desktop/src/media.rs`; updates are `integrations::media_controls::Update`. */
@TauriPlugin(
  permissions = [Permission(strings = [Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION], alias = "location")],
)
class MediaPlugin(private val activity: Activity) : Plugin(activity) {
  private val main = Handler(Looper.getMainLooper())

  override fun onResume(activity: AppCompatActivity) {
    Background.visible(true)
    Playback.sync(activity.applicationContext)
    Downloads.resume(activity.applicationContext)
    Reach.resume(activity.applicationContext)
  }

  override fun onStop(activity: AppCompatActivity) = Background.visible(false)

  /** The phone's model ("Pixel 8"), which names its engine until renamed. */
  @Command
  fun model(invoke: Invoke) = invoke.resolve(JSObject().put("model", Build.MODEL))

  /** Where "hold background work" goes, as `{ held }` (now, then on each change). */
  @Command
  fun listenBackground(invoke: Invoke) {
    Background.listen(invoke.parseArgs(ListenArgs::class.java).channel)
    invoke.resolve()
  }

  /** Where the media buttons go, as engine commands. */
  @Command
  fun listen(invoke: Invoke) {
    Playback.buttons = invoke.parseArgs(ListenArgs::class.java).channel
    invoke.resolve()
  }

  /** Where audio focus changes and unplugged headphones go, as `crate::focus::Change`. */
  @Command
  fun listenFocus(invoke: Invoke) {
    val channel = invoke.parseArgs(ListenArgs::class.java).channel
    val context = activity.applicationContext
    main.post { Focus.listen(context, channel) }
    invoke.resolve()
  }

  /** Where media volume changes go, as `crate::volume::System` (now, then on each change). */
  @Command
  fun listenVolume(invoke: Invoke) {
    val channel = invoke.parseArgs(ListenArgs::class.java).channel
    val context = activity.applicationContext
    main.post { Volume.listen(context, channel) }
    invoke.resolve()
  }

  /** Where "a new activity was created" goes (`Activities`). */
  @Command
  fun listenActivity(invoke: Invoke) {
    Activities.channel = invoke.parseArgs(ListenArgs::class.java).channel
    invoke.resolve()
  }

  /** Where the network goes, as `{ metered, wifi, ssid }` (now, then on each change). */
  @Command
  fun listenNetwork(invoke: Invoke) {
    Metered.listen(activity.applicationContext, invoke.parseArgs(ListenArgs::class.java).channel)
    invoke.resolve()
  }

  /**
   * The Wi-Fi's name for trusting it (#354), asking for precise Location first (Android names Wi-Fi networks
   * only with it): `{ ssid, allowed, locationOn }`, `ssid` null when it can't tell. The network listener
   * reports names from then on.
   */
  @Command
  fun wifiName(invoke: Invoke) {
    if (precise()) located(invoke) else requestPermissionForAlias("location", invoke, "located")
  }

  private fun precise() =
    ContextCompat.checkSelfPermission(activity, Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED

  @PermissionCallback
  private fun located(invoke: Invoke) {
    val context = activity.applicationContext
    val on = LocationManagerCompat.isLocationEnabled(context.getSystemService(LocationManager::class.java))
    Metered.relisten(context) { ssid ->
      invoke.resolve(JSObject().put("ssid", ssid).put("allowed", precise()).put("locationOn", on))
    }
  }
}

/**
 * The media session's updates and the volume, called over JNI from `apps/desktop/src/media.rs`
 * (`crates/android-jni`): plugin commands hang with no activity (a swiped-away app).
 */
object Media {
  private val main = Handler(Looper.getMainLooper())

  /** Sets the media volume step, without showing the system volume panel. */
  @JvmStatic
  fun setVolume(context: Context, index: Int) {
    Volume.audio(context).setStreamVolume(AudioManager.STREAM_MUSIC, index, 0)
  }

  /** Shows an `integrations::media_controls::Update`, given as JSON. Called from any thread. */
  @JvmStatic
  fun show(context: Context, json: String) {
    val update = org.json.JSONObject(json)
    val app = context.applicationContext
    if (update.getString("type") == "metadata") {
      // Decoded here, off the main thread.
      val art = update.optStringOrNull("cover")
        ?.let { Uri.parse(it).path }
        ?.let(BitmapFactory::decodeFile)
      val title = update.optStringOrNull("title")
      val artist = update.optStringOrNull("artist")
      val album = update.optStringOrNull("album")
      val duration = if (update.isNull("duration_ms")) -1L else update.getLong("duration_ms")
      main.post { Playback.showTrack(app, title, artist, album, duration, art) }
    } else {
      val status = update.getString("status")
      val position = update.getLong("position_ms")
      main.post { Playback.showStatus(app, status, position) }
    }
  }

  private fun org.json.JSONObject.optStringOrNull(key: String): String? =
    if (isNull(key)) null else getString(key)
}

/**
 * The default network: whether it costs by the byte, for streams from linked engines (`NetState::metered`), and
 * whether it is Wi-Fi and its name, for opening the LAN to jams on trusted ones (`apps/desktop/src/wifi.rs`).
 * Native, so it is heard with the window paused.
 */
object Metered {
  private var callback: ConnectivityManager.NetworkCallback? = null
  private var channel: Channel? = null
  /** Waits for the name the next report carries ([relisten]). */
  private var named: ((String?) -> Unit)? = null
  private val main = Handler(Looper.getMainLooper())

  /** The Wi-Fi's name, or null: not Wi-Fi, or Android won't say (Location not allowed or off). */
  private fun ssid(capabilities: NetworkCapabilities): String? {
    if (!capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) return null
    // shortcut: Android 9 and older have no transport info, so their Wi-Fi stays unnamed (jams there stay off the LAN).
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return null
    val name = (capabilities.transportInfo as? WifiInfo)?.ssid ?: return null
    return name.takeIf { it != WifiManager.UNKNOWN_SSID }?.removeSurrounding("\"")
  }

  private var connectivity: ConnectivityManager? = null
  /** The network last named, and its name. */
  private var known: Pair<Network, String>? = null

  /** `capabilities` of `network`, the default one now; null: none. */
  @Synchronized private fun send(network: Network?, capabilities: NetworkCapabilities?) {
    val wifi = capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
    // Android leaves the name out while the app is in the background without [ReachService], or with
    // Location switched off since: the same connection keeps the name it had, or the LAN would close.
    val ssid = capabilities?.let(::ssid) ?: known?.takeIf { wifi && it.first == network }?.second
    known = if (network != null && ssid != null) network to ssid else null
    val report = JSObject()
      .put("wifi", wifi)
      .put("ssid", ssid)
      // The LAN opens only on this interface, so mobile data's addresses never reach a ticket.
      .put("interface", network?.let { connectivity?.getLinkProperties(it)?.interfaceName })
    if (capabilities != null) report.put("metered", !capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED))
    channel?.send(report)
    named?.invoke(ssid)
    named = null
  }

  @Synchronized fun listen(context: Context, channel: Channel) {
    val connectivity = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
    callback?.let(connectivity::unregisterNetworkCallback)
    this.connectivity = connectivity
    this.channel = channel
    channel.send(JSObject().put("metered", connectivity.isActiveNetworkMetered))
    // Names come only to a callback that asks for them (Android 12 on).
    val now = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      object : ConnectivityManager.NetworkCallback(ConnectivityManager.NetworkCallback.FLAG_INCLUDE_LOCATION_INFO) {
        override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) = send(network, capabilities)
        override fun onLost(network: Network) = send(null, null)
      }
    } else {
      object : ConnectivityManager.NetworkCallback() {
        override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) = send(network, capabilities)
        override fun onLost(network: Network) = send(null, null)
      }
    }
    connectivity.registerDefaultNetworkCallback(now)
    callback = now
  }

  /** Listens again, which reports the network at once, now with its name if Location allows; `then` gets it. */
  fun relisten(context: Context, then: (String?) -> Unit) {
    val channel = synchronized(this) {
      named?.invoke(null)
      named = then
      channel
    }
    if (channel != null) listen(context, channel)
    // No network: nothing reports, so no name.
    main.postDelayed({
      synchronized(this) {
        if (named === then) named = null else return@postDelayed
      }
      then(null)
    }, 2000)
  }
}

/** The media volume, which is the phone engine's volume; the Rust side is `apps/desktop/src/media.rs`. */
object Volume {
  private var observer: ContentObserver? = null
  private var sent = -1

  fun audio(context: Context) = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager

  /** On the main thread. Volume keys, the system panel and other apps all change it in `Settings.System`. */
  fun listen(context: Context, channel: Channel) {
    val audio = audio(context)
    fun report() {
      val index = audio.getStreamVolume(AudioManager.STREAM_MUSIC)
      if (index == sent) return
      sent = index
      channel.send(JSObject().put("index", index).put("max", audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC)))
    }
    observer?.let(context.contentResolver::unregisterContentObserver)
    observer = object : ContentObserver(Handler(Looper.getMainLooper())) {
      override fun onChange(selfChange: Boolean) = report()
    }.also { context.contentResolver.registerContentObserver(Settings.System.CONTENT_URI, true, it) }
    sent = -1
    report()
  }
}

/**
 * Audio focus, held from playing until stopped, and headphones or Bluetooth
 * audio disconnecting. Reported to `apps/desktop/src/focus.rs`, which pauses,
 * resumes and ducks (Android doesn't duck AAudio streams itself).
 */
object Focus {
  private var channel: Channel? = null
  private var noisy: BroadcastReceiver? = null
  private val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
    .setAudioAttributes(
      AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_MEDIA)
        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
        .build()
    )
    .setOnAudioFocusChangeListener { change ->
      when (change) {
        AudioManager.AUDIOFOCUS_GAIN -> "gain"
        AudioManager.AUDIOFOCUS_LOSS -> "loss"
        AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> "loss_transient"
        AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> "loss_transient_can_duck"
        else -> null
      }?.let(::send)
    }
    .build()

  private fun send(change: String) {
    channel?.sendObject(change)
  }

  /** On the main thread. */
  fun listen(context: Context, channel: Channel) {
    this.channel = channel
    if (noisy != null) return
    noisy = object : BroadcastReceiver() {
      override fun onReceive(context: Context, intent: Intent) = send("noisy")
    }.also {
      ContextCompat.registerReceiver(
        context, it, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY), ContextCompat.RECEIVER_NOT_EXPORTED
      )
    }
  }

  /**
   * On starting to play. Granted, it counts as a gain (Android reports none), which ends a duck;
   * during a call Android refuses, and the music pauses again.
   */
  fun request(context: Context) {
    when (Volume.audio(context).requestAudioFocus(request)) {
      AudioManager.AUDIOFOCUS_REQUEST_GRANTED -> send("gain")
      AudioManager.AUDIOFOCUS_REQUEST_FAILED -> Playback.sendLocal("pause")
    }
  }

  fun abandon(context: Context) {
    Volume.audio(context).abandonAudioFocusRequest(request)
  }
}

/**
 * Whether the library should hold its background work (hashing, thumbnails):
 * while the app is out of sight and neither [PlaybackService] nor [DownloadService] is keeping it
 * in the foreground, Android kills it for using the CPU. The Rust side is `apps/desktop/src/media.rs`.
 */
object Background {
  private var channel: Channel? = null
  private var visible = true
  private var sent: Boolean? = null

  @Synchronized fun listen(channel: Channel) {
    this.channel = channel
    sent = null
    report()
  }

  @Synchronized fun visible(now: Boolean) {
    visible = now
    report()
  }

  /** Call when [visible], [Playback.running] or [Downloads.running] changes. */
  @Synchronized fun report() {
    val held = !visible && !Playback.running && !Downloads.running
    val channel = channel ?: return
    if (held == sent) return
    sent = held
    channel.send(JSObject().put("held", held))
  }
}

/**
 * A new [MainActivity] while the process lives on (the app was swiped away with a service
 * running): Tauri hears nothing of it, so the Rust side (`apps/desktop/src/lib.rs`) makes its
 * window when told. Not told the first time, which Tauri sets up itself.
 */
object Activities {
  @Volatile var channel: Channel? = null

  fun created() {
    channel?.send(JSObject())
  }
}
