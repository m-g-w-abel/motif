import type { View } from './views.svelte';

/**
 * Where each list was left scrolled, keyed by source, layout and place in it.
 * Kept in memory only: it lasts for this session, and no further.
 */
export const scrollMemory = new Map<string, number>();

/** A view's key in it. */
export const scrollKey = (view: View) => `view:${JSON.stringify(view)}`;
