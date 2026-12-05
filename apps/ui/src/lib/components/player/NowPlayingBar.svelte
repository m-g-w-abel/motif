<script lang="ts">
  import { getApp } from '../../context';
  import { formatTime } from '../../format';
  import { jamMark } from '../../jam';
  import { gesture, mapped, slide } from '../../gestures';
  import { BAR_ART_SIZE } from '../../library.svelte';
  import Heart from '../Heart.svelte';
  import Icon from '../Icon.svelte';
  import PhoneMenu from '../shell/PhoneMenu.svelte';
  import SelectBar from '../shell/SelectBar.svelte';
  import Artwork from './Artwork.svelte';
  import RepeatButton from './RepeatButton.svelte';
  import ShuffleButton from './ShuffleButton.svelte';
  import SeekBar from './SeekBar.svelte';
  import TrackLabel from './TrackLabel.svelte';
  import Transport from './Transport.svelte';
  import Volume from './Volume.svelte';
  import { untrack } from 'svelte';
  import { surface } from '../../motion/surface';
  import { risen } from '../../motion/swap';
  import { Transition } from '../../motion/transition';

  const { engine, library, position, sheet, settings, settingsView, views } = getApp();
  const playing = $derived(engine.current?.track);
  const marks = $derived(library.details(playing));
  const jam = $derived(engine.pairing?.jam.session);
  let sliding = $state<HTMLElement>();
  const duration = $derived(engine.current?.track.duration_ms ?? 0);

  /**
   * Dragging up anywhere on the bar pulls the now-playing sheet out of it;
   * tapping the track expands it, and a sideways swipe (touch) skips.
   * Controls keep their own clicks.
   */
  function onPointerDown(e: PointerEvent) {
    const target = e.target as HTMLElement;
    if (target.closest('button:not(.identity), [role="slider"], .grown, .select-bar')) return;
    views.menu = null;
    const onTrack = !!target.closest('.identity');
    gesture(
      e,
      mapped(settings.current.gestures, 'bar'),
      { next: () => skip('next'), previous: () => skip('previous') },
      sliding ? slide(sliding) : undefined,
    );
    sheet.drag(e, 'bar', onTrack ? () => sheet.expand() : undefined);
  }

  // A swipe shows its own skip (`slide`); any other change of track, the new one rises into place.
  let swiped = 0;
  function skip(type: 'next' | 'previous') {
    swiped = performance.now();
    engine.run({ type });
  }
  let shownId: number | undefined = untrack(() => engine.current?.id);
  $effect(() => {
    const id = engine.current?.id;
    if (id === shownId) return;
    shownId = id;
    if (sliding && performance.now() - swiped > 1000) void risen(sliding).play(1);
  });

  /** The phone's Library and Search buttons: back to that root view, out of Settings. */
  // Only phones have the menu; a window widened with it open leaves it closed.
  /** Phones: select mode's bar takes this one's place, which goes inert under it. */
  const picking = $derived(views.phone ? views.picking : null);
  // The select bar's ⋮ menu goes with it.
  const menu = $derived(views.phone && !!views.menu && (!views.pickMenu || !!picking));
  // What the bar holds fades out as the select bar fades in over it, and back; a change midway turns the fade round.
  let row = $state<HTMLElement>();
  let strip = $state<HTMLElement>();
  let buttons = $state<HTMLElement>();
  let faded = untrack(() => !!picking);
  let fading: Transition | null = null;
  $effect(() => {
    const out = !!picking;
    untrack(() => {
      if (out === faded) return;
      faded = out;
      if (!out && views.pickMenu) views.menu = null;
      if (fading?.grab() == null) {
        const parts = [row, strip, buttons].filter((el) => !!el);
        fading = new Transition(parts.map((el) => ({ el, frames: [{ opacity: 1 }, { opacity: 0 }] })));
        fading.seek(out ? 0 : 1);
      }
      void fading.play(out ? 1 : 0);
    });
  });

  function go(kind: 'home' | 'search') {
    views.show({ kind });
    settingsView.close();
  }
</script>

{#if menu}<button class="scrim" aria-label="Close menu" tabindex="-1" onclick={() => (views.menu = null)} transition:surface={{ enter: 'fade' }}></button>{/if}

<!-- svelte-ignore a11y_no_static_element_interactions -->
<section bind:this={sheet.origin} class="bar" class:open={menu} class:picking aria-label="Player" onpointerdown={onPointerDown}>
  <!-- Over the music area, not pushing it up. -->
  <!-- It rises out of the bar's top edge, which clips it. -->
  {#if menu}<div class="grown"><div class="panel" transition:surface={{ enter: 'below' }}><PhoneMenu /></div></div>{/if}

  {#if picking}<SelectBar {picking} />{/if}

  <div class="row" bind:this={row} inert={!!picking}>
    <div class="transport" data-enter="fade"><Transport size={17} /></div>

    <button class="identity" title="Expand player">
      <!-- Follows a touch swipe; the button clips it. -->
      <span class="slide" bind:this={sliding}>
        <Artwork track={engine.current?.track} size={40} exact={BAR_ART_SIZE} move="cover:now" />
        <TrackLabel />
      </span>
    </button>

    {#if jam}
      <button class="jam" title="{jamMark(jam)}: open the session" aria-label={jamMark(jam)} onclick={() => (views.jam = true)}>
        <Icon name="jam" size={16} /><span class="full">{jamMark(jam)}</span><span class="short">{jam.guests.length}</span>{#if jam.rules.pending.length}<span class="waiting" aria-hidden="true"></span>{/if}
      </button>
    {:else if engine.jamView}
      {@const mark = `Jam · ${engine.jamView.host}`}
      <button class="jam" title="{mark}: you're a guest" aria-label={mark} onclick={() => (views.jam = true)}>
        <Icon name="jam" size={16} /><span class="full">{mark}</span><span class="short">{engine.jamView.guests.length}</span>
      </button>
    {/if}

    <div class="end" data-enter="fade">
      <span class="time">
        {formatTime(position.ms)}<span class="total">{' / '}{duration ? formatTime(duration) : '-:--'}</span>
      </span>
      {#if playing && marks?.favourite && settings.current.ratings === 'hearts' && engine.can('library')}
        <Heart size={18} unlove={() => library.setFavourite([playing], false)} />
      {/if}
      <ShuffleButton />
      <RepeatButton />
      <Volume />
      <button class="icon-button" aria-label="Expand player" title="Expand player" onclick={() => sheet.expand()}>
        <Icon name="chevron-up" size={18} />
      </button>
    </div>

    <div class="mobile-controls"><Transport compact size={20} /></div>
  </div>

  <!-- The seek bar runs along the whole top edge, like a progress line; on phones, under the track. -->
  <div class="strip" bind:this={strip} inert={!!picking}><SeekBar variant="strip" /></div>

  {#if views.phone}
    <nav class="buttons" bind:this={buttons} aria-label="Views" inert={!!picking} data-enter="below" data-span="fall">
      <button class="icon-button" class:active={views.root === 'library' && !settingsView.group} aria-label="Library" onclick={() => go('home')}>
        <Icon name="grid" size={24} />
      </button>
      <button class="icon-button" class:active={views.root === 'search' && !settingsView.group} aria-label="Search" onclick={() => go('search')}>
        <Icon name="search" size={24} />
      </button>
      <button
        class="icon-button"
        class:active={menu}
        aria-label="Menu"
        aria-expanded={menu}
        onclick={() => (views.menu = menu ? null : 'main')}
      >
        <Icon name="menu" size={24} />
      </button>
    </nav>
  {/if}
</section>

<style>
  .jam .short,
  .jam .waiting {
    display: none;
  }

  /* Songs wait for the host to allow them, in its queue. */
  .waiting {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--danger);
  }

  .jam {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--space-1);
    height: 24px;
    padding: 0 var(--space-2);
    border: 0;
    border-radius: 999px;
    background: var(--hover);
    color: var(--accent);
    font-size: 12px;
    font-weight: 600;
    white-space: nowrap;
    cursor: pointer;
  }

  .bar {
    position: relative;
    flex: none;
    background: var(--surface);
    border-top: 1px solid var(--divider);
    touch-action: none;
  }

  .strip {
    position: absolute;
    left: 0;
    right: 0;
    top: -1px;
    z-index: 1;
  }

  .row {
    display: flex;
    align-items: center;
    gap: var(--space-4);
    height: var(--bar-height);
    padding: 6px var(--space-3) 0;
  }

  .transport {
    flex: none;
  }

  .identity {
    flex: 1;
    display: flex;
    min-width: 0;
    overflow: hidden;
    padding: 0;
    border: 0;
    background: none;
    text-align: left;
    cursor: pointer;
  }

  .slide {
    flex: 1;
    display: flex;
    align-items: center;
    gap: var(--space-3);
    min-width: 0;
  }

  .end {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--space-3);
  }

  .time {
    font-family: var(--font-mono);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
    color: var(--accent);
  }

  .total {
    color: var(--text-muted);
  }

  .mobile-controls {
    display: none;
  }

  .scrim {
    position: fixed;
    inset: 0;
    z-index: 29;
    padding: 0;
    border: 0;
    background: rgb(0 0 0 / 0.55);
  }

  .grown {
    position: absolute;
    left: -1px;
    right: -1px;
    bottom: 100%;
    overflow: hidden;
  }

  .panel {
    border: 1px solid var(--border);
    border-bottom: 0;
    border-radius: 12px 12px 0 0;
    background: var(--surface);
  }

  .picking > .row,
  .picking > .strip,
  .picking > .buttons {
    opacity: 0;
  }

  .buttons {
    display: flex;
    justify-content: space-around;
    padding: var(--space-1) 0 var(--space-2);
  }

  .buttons .icon-button {
    width: 56px;
    height: 40px;
    color: var(--text-muted);
  }

  .buttons .icon-button.active {
    color: var(--text);
  }

  /* Phones: a card at the bottom, with the menu growing up out of it. */
  @media (max-width: 700px) {
    .bar {
      margin: 0 var(--space-2) var(--space-2);
      border: 1px solid var(--border);
      border-radius: 12px;
    }

    .bar.open {
      z-index: 30;
      border-top-color: transparent;
      border-radius: 0 0 12px 12px;
    }

    .row {
      gap: var(--space-2);
      height: 60px;
      padding-top: 0;
    }

    .strip {
      position: static;
      margin: 0 var(--space-3);
    }

    .transport,
    .end {
      display: none;
    }

    .jam .full {
      display: none;
    }

    .jam .short {
      display: inline;
    }

    .jam .waiting {
      display: block;
    }

    .mobile-controls {
      display: block;
    }
  }
</style>
