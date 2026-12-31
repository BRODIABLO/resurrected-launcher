import { useEffect, useEffectEvent, type KeyboardEvent, type RefObject } from "react";

const TABBABLE = 'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

/** Elements inside `root` reachable with Tab, in DOM order. */
export function tabbables(root: HTMLElement): HTMLElement[] {
  return [...root.querySelectorAll<HTMLElement>(TABBABLE)].filter((el) => el.tabIndex >= 0 && !el.closest("[inert]") && !el.hidden);
}

export interface FocusTrapOptions {
  /** Lets Tab reach the open notifications after the last control, for a dialog that raises them and stays open. */
  toasts?: boolean;
  /** Esc, wherever focus is. */
  onEscape?: () => void;
}

/** The open traps, topmost last: only that one takes keys. */
const open: HTMLElement[] = [];

/**
 * While mounted, keeps Tab inside `ref` and focuses its `[data-autofocus]` element (or the first
 * tabbable). On unmount, returns focus to whatever was focused before: the control that opened it.
 * It listens on the document, because a control that is disabled or removed drops focus on the body.
 */
export function useFocusTrap(ref: RefObject<HTMLElement | null>, { toasts = false, onEscape }: FocusTrapOptions = {}): void {
  const escape = useEffectEvent(() => onEscape?.());
  useEffect(() => {
    const root = ref.current;
    if (!root) return;
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const first = root.querySelector<HTMLElement>("[data-autofocus]") ?? tabbables(root)[0] ?? root;
    first.focus();
    open.push(root);
    const notes = document.querySelector<HTMLElement>(".toasts");
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (open.at(-1) !== root || e.defaultPrevented) return;
      if (e.key === "Escape") {
        e.stopImmediatePropagation(); // one press closes one dialog
        escape();
      }
      if (e.key !== "Tab" || (!toasts && notes?.contains(document.activeElement))) return;
      e.preventDefault();
      const items = [...tabbables(root), ...(toasts && notes ? tabbables(notes) : [])];
      if (items.length === 0) return;
      const i = items.indexOf(document.activeElement as HTMLElement);
      const next = e.shiftKey ? (i <= 0 ? items.length - 1 : i - 1) : i === items.length - 1 || i < 0 ? 0 : i + 1;
      items[next].focus();
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      open.splice(open.indexOf(root), 1);
      if (opener?.isConnected) opener.focus();
    };
  }, [ref, toasts]);
}

/** `both` takes ↑ ← as previous and ↓ → as next, for a vertical list people also expect ← → on. */
export type Orientation = "vertical" | "horizontal" | "both";

/**
 * Keydown handler that moves focus between `selector` matches inside the current target with the
 * arrow keys (and Home/End). Wraps at the ends. With `activate`, the newly focused item is clicked
 * too, as tabs do.
 */
export function arrowKeys(selector: string, orientation: Orientation, activate = false) {
  return (e: KeyboardEvent<HTMLElement>) => {
    const prev = orientation === "vertical" ? ["ArrowUp"] : orientation === "horizontal" ? ["ArrowLeft"] : ["ArrowUp", "ArrowLeft"];
    const next = orientation === "vertical" ? ["ArrowDown"] : orientation === "horizontal" ? ["ArrowRight"] : ["ArrowDown", "ArrowRight"];
    if (![...prev, ...next, "Home", "End"].includes(e.key)) return;
    const items = [...e.currentTarget.querySelectorAll<HTMLElement>(selector)].filter(
      (el) => !(el as HTMLButtonElement).disabled,
    );
    if (items.length === 0) return;
    const i = items.indexOf(document.activeElement as HTMLElement);
    let n: number;
    if (e.key === "Home") n = 0;
    else if (e.key === "End") n = items.length - 1;
    else if (next.includes(e.key)) n = (i + 1) % items.length;
    else n = (i - 1 + items.length) % items.length;
    e.preventDefault();
    e.stopPropagation();
    items[n].focus();
    if (activate) items[n].click();
  };
}
