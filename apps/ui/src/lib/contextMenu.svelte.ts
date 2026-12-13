export interface MenuItem {
  label: string;
  run: () => void;
  /** Draws a tick (checked) or blank space (unchecked) before the label. */
  checked?: boolean;
  /** A menu of its own, which `run` opens where the context menu was; {@link runItem} opens it by the button pressed (centred on phones). */
  items?: MenuItem[];
  /** Drawn as a line of text, not an item to pick (a heading, or a word on what is missing). */
  note?: boolean;
}

/** The one open context menu, drawn by `ContextMenu.svelte`. */
class ContextMenuState {
  items = $state<MenuItem[]>([]);
  x = $state(0);
  y = $state(0);
  /** On phones, a modal in the middle of the screen, as a view's ⋮ sheet is there (`ViewOptionsSheet`). */
  centred = $state(false);
  /** Gets the focus back when the menu closes. */
  #origin: HTMLElement | null = null;

  show(items: MenuItem[], x: number, y: number, origin: HTMLElement | null, centred = false) {
    this.items = items;
    this.centred = centred;
    this.x = x;
    this.y = y;
    this.#origin = origin;
  }

  close(restoreFocus = false) {
    if (!this.items.length) return;
    this.items = [];
    if (restoreFocus) this.#origin?.focus({ preventScroll: true });
  }
}

export const contextMenu = new ContextMenuState();

/** Runs a menu item drawn as a button outside the context menu: one with a menu of its own opens it below the button. */
export function runItem(item: MenuItem, e: MouseEvent) {
  if (!item.items) return item.run();
  const button = e.currentTarget as HTMLElement;
  const box = button.getBoundingClientRect();
  contextMenu.show(item.items, box.left, box.bottom + 4, button, true);
}

/**
 * Whether a `contextmenu` event from a press of `pointer` opens the menu: a
 * right-click does, a long press on a phone never (there it is a gesture,
 * Select, or nothing).
 */
export const menuOpens = (pointer: string, phone: boolean) => !phone || pointer === 'mouse';

/**
 * Svelte action: right-click, the Menu key or Shift+F10 on the element opens
 * its menu. Touch long-press arrives as a `contextmenu` event too, which opens
 * it wider than a phone only (`menuOpens`).
 */
export function menu(node: HTMLElement, items: () => MenuItem[]) {
  let pointer = 'mouse';
  const onPointerDown = (e: PointerEvent) => (pointer = e.pointerType);
  const open = (x: number, y: number) => {
    const list = items();
    if (list.length) contextMenu.show(list, x, y, node);
  };
  const onContextMenu = (e: MouseEvent) => {
    e.preventDefault();
    if (!menuOpens(pointer, matchMedia('(max-width: 700px)').matches)) return;
    if (e.clientX || e.clientY) open(e.clientX, e.clientY);
    else open(node.getBoundingClientRect().left + 16, node.getBoundingClientRect().top + 16);
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.target !== node || !(e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey))) return;
    e.preventDefault();
    const box = node.getBoundingClientRect();
    open(box.left + 16, box.top + box.height / 2);
  };
  node.addEventListener('pointerdown', onPointerDown);
  node.addEventListener('contextmenu', onContextMenu);
  node.addEventListener('keydown', onKeyDown);
  return {
    update(next: () => MenuItem[]) {
      items = next;
    },
    destroy() {
      node.removeEventListener('pointerdown', onPointerDown);
      node.removeEventListener('contextmenu', onContextMenu);
      node.removeEventListener('keydown', onKeyDown);
    },
  };
}
