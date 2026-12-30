package io.github.mgwabel.motif

import android.content.ComponentName
import android.content.Context
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.os.Build

/** Which of [icons] the launcher shows: the enabled one, which is the only record of the choice. */
internal class IconSwitch(
  private val icons: List<String>,
  private val isEnabled: (String) -> Boolean,
  private val setEnabled: (String, Boolean) -> Unit,
) {
  fun current(): String = icons.firstOrNull(isEnabled) ?: icons.first()

  /** The new one comes before the old one goes: with none enabled, Motif would be gone from the launcher. */
  fun choose(icon: String) {
    if (icon !in icons) return
    if (!isEnabled(icon)) setEnabled(icon, true)
    icons.filter { it != icon && isEnabled(it) }.forEach { setEnabled(it, false) }
  }
}

/** The launcher's entries for Motif, one `activity-alias` of [MainActivity] per icon, by id (`apps/ui/src/lib/appIcons.ts`). */
class AppIcons(private val context: Context) {
  private val pm = context.packageManager
  private val aliases: Map<String, ActivityInfo> = run {
    val flags = PackageManager.GET_ACTIVITIES or PackageManager.MATCH_DISABLED_COMPONENTS
    val info =
      if (Build.VERSION.SDK_INT >= 33) pm.getPackageInfo(context.packageName, PackageManager.PackageInfoFlags.of(flags.toLong()))
      else @Suppress("DEPRECATION") pm.getPackageInfo(context.packageName, flags)
    info.activities.orEmpty()
      .filter { it.targetActivity == MainActivity::class.java.name }
      .associateBy { it.name.substringAfterLast(".Icon") }
  }
  private val switch = IconSwitch(aliases.keys.toList(), ::isEnabled) { id, on ->
    val state = if (on) PackageManager.COMPONENT_ENABLED_STATE_ENABLED else PackageManager.COMPONENT_ENABLED_STATE_DISABLED
    // Without DONT_KILL_APP the music would stop.
    pm.setComponentEnabledSetting(component(id), state, PackageManager.DONT_KILL_APP)
  }

  fun current(): String = switch.current()

  fun choose(id: String) = switch.choose(id)

  /** The current icon's drawable resource. */
  fun resource(): Int = aliases.getValue(current()).iconResource

  // The app's id ends in .dev in debug builds, the class names don't.
  private fun component(id: String) = ComponentName(context.packageName, aliases.getValue(id).name)

  private fun isEnabled(id: String): Boolean =
    when (pm.getComponentEnabledSetting(component(id))) {
      PackageManager.COMPONENT_ENABLED_STATE_DEFAULT -> aliases.getValue(id).enabled
      PackageManager.COMPONENT_ENABLED_STATE_ENABLED -> true
      else -> false
    }
}
