export interface Toast {
  id: number;
  message: string;
  kind: 'info' | 'error';
  /** A button that does something about it, such as "Add album". */
  action?: { label: string; run: () => unknown };
}

/** Short-lived notifications, e.g. "Installed layout X". */
class Toasts {
  items = $state<Toast[]>([]);
  #nextId = 1;

  show(message: string, kind: Toast['kind'] = 'info', action?: Toast['action']) {
    const id = this.#nextId++;
    this.items = [...this.items, { id, message, kind, action }];
    // One to act on stays long enough to read and reach.
    setTimeout(() => this.dismiss(id), kind === 'error' || action ? 8000 : 3000);
    return id;
  }

  dismiss(id: number) {
    this.items = this.items.filter((t) => t.id !== id);
  }
}

export const toasts = new Toasts();
