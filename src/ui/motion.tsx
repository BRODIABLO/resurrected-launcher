import { useEffect, useLayoutEffect, useRef, type ComponentProps, type RefObject } from "react";

/** The motion durations in ms; keep equal to `--dur-*` in tokens.css (motion.test.tsx checks). */
export const MOTION = { fast: 140, base: 205, slow: 300 } as const;

/** False under prefers-reduced-motion (and without matchMedia): nothing animates, so nothing waits. */
export function motionAllowed(): boolean {
  return typeof window.matchMedia === "function" && !window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/** A ghost never outlives this, whatever the stylesheet says (an exit never blocks anything). */
export const GHOST_MAX_MS = MOTION.slow + 100;

/**
 * Exit animation without keeping anything mounted. When the element in `ref` leaves the DOM (its
 * owner unmounts, or `active` turns false), an inert, id-free copy stays in its place with
 * `.ghost-out` (ui.css) and fades away. The real UI is gone at once, so clicks, focus and state
 * act immediately; the ghost can't be reached. Skipped under reduced motion.
 */
export function useExitGhost(ref: RefObject<HTMLElement | null>, active = true, below = false): void {
  // Read before the element leaves the DOM: a detached scroller, and so its copy, is back at the top.
  const scrolled = useRef<number[]>([]);
  useLayoutEffect(() => {
    const el = ref.current;
    return () => {
      scrolled.current = [...(el?.querySelectorAll("*") ?? [])].map((n) => n.scrollTop);
    };
  }, [ref, active]);
  useEffect(() => {
    const el = ref.current;
    const parent = el?.parentNode;
    if (!active || !el || !parent) return;
    return () => {
      if (!motionAllowed()) return;
      const ghost = el.cloneNode(true) as HTMLElement;
      // After the commit: still connected means this was only a Strict Mode re-run, not an exit.
      queueMicrotask(() => {
        if (el.isConnected || !parent.isConnected) return;
        ghost.removeAttribute("id");
        ghost.querySelectorAll("[id]").forEach((n) => n.removeAttribute("id"));
        // Nameless, a copied radio can't join (or uncheck) a live group; it keeps its look.
        ghost.querySelectorAll("[name]").forEach((n) => n.removeAttribute("name"));
        ghost.setAttribute("inert", "");
        ghost.setAttribute("aria-hidden", "true");
        ghost.classList.add("ghost-out");
        // `below`: first child, so it paints beneath the live view that replaced it (absolute siblings
        // stack by DOM order). Dialogs and menus stay last, on top.
        if (below) parent.insertBefore(ghost, parent.firstChild);
        else parent.appendChild(ghost);
        ghost.querySelectorAll("*").forEach((n, i) => {
          if (scrolled.current[i]) n.scrollTop = scrolled.current[i];
        });
        const done = () => ghost.remove();
        if (below) {
          // A view switch never fades anything: the left view stays fully opaque beneath the new,
          // opaque one while it slides in, then goes.
          ghost.classList.add("ghost-hold");
          setTimeout(done, MOTION.base);
          return;
        }
        ghost.addEventListener("animationend", (e) => e.target === ghost && done());
        setTimeout(done, GHOST_MAX_MS);
      });
    };
  }, [ref, active, below]);
}

/** A div for a view switch (see `useExitGhost`): a tab's panel, a whole product page. It is opaque; it never fades. */
export function Ghosted(props: ComponentProps<"div">) {
  const ref = useRef<HTMLDivElement>(null);
  useExitGhost(ref, true, true);
  return <div {...props} ref={ref} />;
}
