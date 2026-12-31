import { useId, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { useFocusTrap } from "./focus";
import { useExitGhost } from "./motion";

export interface DialogProps {
  title: string;
  /** "risk" outlines the dialog in red, for destructive or risky actions. */
  tone?: "info" | "risk";
  /** Esc and the backdrop call this; omit it while the dialog must stay open. */
  onClose?: () => void;
  children: ReactNode;
  /** The button row. */
  actions: ReactNode;
}

/** A modal dialog on `--panel`, over a backdrop. Traps focus and returns it to its opener. It lives on the body: inside
 *  something that is moving, its backdrop would cover only that. */
export function Dialog({ title, tone = "info", onClose, children, actions }: DialogProps) {
  const ref = useRef<HTMLDivElement>(null);
  const titleId = useId();
  useFocusTrap(ref, { onEscape: onClose });
  const backdrop = useRef<HTMLDivElement>(null);
  useExitGhost(backdrop);
  return createPortal(
    <div
      ref={backdrop}
      className="backdrop"
      onMouseDown={(e) => {
        if (e.target !== e.currentTarget || !onClose) return;
        e.preventDefault(); // or the press takes focus from the control that closing returns it to
        onClose();
      }}
    >
      <div
        ref={ref}
        className={`dialog ${tone}`}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
      >
        <h2 id={titleId}>{title}</h2>
        {children}
        <div className="dialog-actions">{actions}</div>
      </div>
    </div>,
    document.body,
  );
}
