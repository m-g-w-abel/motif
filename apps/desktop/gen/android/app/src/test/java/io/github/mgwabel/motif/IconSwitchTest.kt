package io.github.mgwabel.motif

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class IconSwitchTest {
  /** The enabled aliases, as Android would hold them; every change made is checked against them. */
  private val enabled = mutableSetOf("White")
  private var changes = 0
  private val icons = IconSwitch(listOf("White", "Black", "Teal"), enabled::contains) { icon, on ->
    if (on) enabled += icon else enabled -= icon
    changes++
    assertTrue("no icon left in the launcher", enabled.isNotEmpty())
  }

  @Test
  fun `the chosen icon replaces the one before it, with one enabled at every step`() {
    icons.choose("Black")
    assertEquals(setOf("Black"), enabled)
    assertEquals("Black", icons.current())
    icons.choose("White")
    assertEquals(setOf("White"), enabled)
  }

  @Test
  fun `choosing the current icon again changes nothing`() {
    icons.choose("Teal")
    changes = 0
    icons.choose("Teal")
    assertEquals(0, changes)
    assertEquals("Teal", icons.current())
  }

  @Test
  fun `choosing again finishes a switch that was cut short`() {
    enabled += "Teal"
    icons.choose("Teal")
    assertEquals(setOf("Teal"), enabled)
  }

  @Test
  fun `an unknown icon is refused`() {
    icons.choose("Plaid")
    assertEquals(setOf("White"), enabled)
  }
}
