import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { arrowKeys } from "./focus";
import { useExitGhost } from "./motion";

export interface MenuItem {
  label: string;
  onSelect: () => void;
  /** "danger" uses `--detail`. */
  tone?: "danger";
  /** Draws a divider above this item. */
  divider?: boolean;
  /**
   * Why the item is unavailable right now (issue 156): it shows `aria-disabled` (still focusable),
   * this text under its label, and choosing it does nothing.
   */
  disabledReason?: string;
  /** A choice of one (#328): the item is a `menuitemradio`, checked or not. */
  checked?: boolean;
}

export interface MenuProps {
  /** The trigger's accessible name, e.g. "Manage PD2R". */
  label: string;
  items: MenuItem[];
  defaultOpen?: boolean;
  /** Extra class names for the trigger button. */
  className?: string;
  /** Another action is running (issue 138): the trigger is `aria-disabled` and the menu won't open. */
  blocked?: boolean;
  /** The trigger's content: `⋯` by default. */
  glyph?: ReactNode;
  /** A wide trigger that shows its value (#328), instead of the square. */
  wide?: boolean;
  /** Extra class names for the menu list, e.g. to open it elsewhere. */
  menuClassName?: string;
}

const ITEM = "[role=menuitem], [role=menuitemradio]";

/** The `⋯` menu. Arrow keys move, Esc closes, focus returns to `⋯`. */
export function Menu({ label, items, defaultOpen = false, className = "", blocked = false, glyph = "⋯", wide = false, menuClassName = "" }: MenuProps) {
  const [wantOpen, setOpen] = useState(defaultOpen);
  // A menu open when an action starts closes; it doesn't reopen by itself afterwards.
  const open = wantOpen && !blocked;
  const [wasBlocked, setWasBlocked] = useState(blocked);
  if (blocked !== wasBlocked) {
    setWasBlocked(blocked);
    if (blocked) setOpen(false);
  }
  const trigger = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const id = useId();
  useExitGhost(list, open);

  useEffect(() => {
    if (open) (list.current?.querySelector<HTMLElement>("[aria-checked=true]") ?? list.current?.querySelector<HTMLElement>(ITEM))?.focus();
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => {
      const t = e.target as Node;
      if (!list.current?.contains(t) && !trigger.current?.contains(t)) setOpen(false);
    };
    document.addEventListener("mousedown", away);
    return () => document.removeEventListener("mousedown", away);
  }, [open]);

  // `ring`: the menu closed from the keyboard; a pointer choice refocuses without a focus ring (#328).
  const close = (refocus: boolean, ring = true) => {
    setOpen(false);
    if (refocus) trigger.current?.focus({ focusVisible: ring });
  };

  return (
    <span className="menu-wrap">
      <button
        ref={trigger}
        type="button"
        className={`btn ghost ${wide ? "wide" : "square"} ${className}`}
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        aria-disabled={blocked || undefined}
        onClick={() => !blocked && setOpen((o) => !o)}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            if (!blocked) setOpen(true);
          }
        }}
      >
        <span aria-hidden="true">{glyph}</span>
      </button>
      {open && (
        <div
          ref={list}
          id={id}
          className={`menu ${menuClassName}`}
          role="menu"
          aria-label={label}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.stopPropagation();
              close(true);
            } else if (e.key === "Tab") close(false);
            else arrowKeys(ITEM, "vertical")(e);
          }}
        >
          {items.map((item, i) => (
            <div key={item.label} role="none">
              {item.divider && <hr />}
              <button
                type="button"
                role={item.checked === undefined ? "menuitem" : "menuitemradio"}
                aria-checked={item.checked}
                tabIndex={-1}
                className={item.tone ?? undefined}
                aria-disabled={item.disabledReason ? true : undefined}
                aria-describedby={item.disabledReason ? `${id}-why-${i}` : undefined}
                onClick={(e) => {
                  if (item.disabledReason) return;
                  // detail is 0 for Enter or Space, the click count for a pointer.
                  close(true, e.detail === 0);
                  item.onSelect();
                }}
              >
                {item.label}
                {item.disabledReason && (
                  <span id={`${id}-why-${i}`} className="why">
                    {item.disabledReason}
                  </span>
                )}
              </button>
            </div>
          ))}
        </div>
      )}
    </span>
  );
}
