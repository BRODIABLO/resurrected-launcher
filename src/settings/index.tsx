// Settings (spec: Settings, concept C): a large dialog over the page, with the sections on the left and one panel at a time.
import { useEffect, useId, useRef, useState } from "react";
import { SIDEBAR_MARKS } from "../art";
import type { useProducts } from "../product/store";
import { PRODUCTS, productById } from "../products";
import { arrowKeys, useFocusTrap } from "../ui/focus";
import { useExitGhost } from "../ui/motion";
import { LauncherPanel, ProductPanel, TroubleshootingPanel } from "./panels";
import "./settings.css";

/** A product's id, or one of the tabs every product shares. */
export type SettingsTab = "launcher" | "troubleshooting" | (string & {});

export const SETTINGS_TABS: readonly [SettingsTab, string][] = [
  ...PRODUCTS.map((p): [SettingsTab, string] => [p.id, p.short]),
  ["launcher", "Launcher"],
  ["troubleshooting", "Troubleshooting"],
];

export interface SettingsProps extends Pick<ReturnType<typeof useProducts>, "products" | "refresh"> {
  tab: SettingsTab;
  onTab: (tab: SettingsTab) => void;
  onClose: () => void;
}

export function Settings({ tab, onTab, products, refresh, onClose }: SettingsProps) {
  /** The side the shown section's tab is on, seen from the last one: the section arrives from there. */
  const [from, setFrom] = useState<"above" | "below">();
  const base = useId();
  const product = productById(tab);
  const layer = useRef<HTMLDivElement>(null);
  const dialog = useRef<HTMLDivElement>(null);
  useFocusTrap(dialog, { toasts: true, onEscape: onClose });
  useExitGhost(layer);
  // Opening Settings reads the state again, as a section that couldn't read it says.
  useEffect(() => void refresh(), [refresh]);

  const place = (key: SettingsTab) => SETTINGS_TABS.findIndex(([k]) => k === key);
  const select = (key: SettingsTab) => {
    if (key === tab) return;
    setFrom(place(key) > place(tab) ? "below" : "above");
    onTab(key);
  };

  return (
    <div
      ref={layer}
      className="settings-layer"
      onMouseDown={(e) => {
        if (e.target !== e.currentTarget) return;
        e.preventDefault(); // or the press takes focus from the control that closing returns it to
        onClose();
      }}
    >
      <div
        ref={dialog}
        className="settings"
        role="dialog"
        aria-modal="true"
        aria-labelledby={`${base}-title`}
        tabIndex={-1}
      >
        <div className="snav">
          <h2 id={`${base}-title`}>Settings</h2>
          <div
            role="tablist"
            aria-label="Settings sections"
            aria-orientation="vertical"
            // Vertical, but ← → move too: the owner reached for them first (issue 127).
            onKeyDown={arrowKeys("[role=tab]", "both", true)}
          >
            {SETTINGS_TABS.map(([key, name]) => {
              const mark = productById(key)?.hero;
              return (
                <button
                  key={key}
                  type="button"
                  role="tab"
                  id={`${base}-${key}-tab`}
                  aria-selected={tab === key}
                  // Only the selected tab's panel is rendered.
                  aria-controls={tab === key ? `${base}-${key}` : undefined}
                  tabIndex={tab === key ? 0 : -1}
                  data-autofocus={tab === key ? "" : undefined}
                  onClick={() => select(key)}
                >
                  {mark && <img src={SIDEBAR_MARKS[mark]} alt="" draggable={false} />}
                  {name}
                </button>
              );
            })}
          </div>
        </div>
        <div key={tab} className="spanel" data-from={from} role="tabpanel" id={`${base}-${tab}`} aria-labelledby={`${base}-${tab}-tab`}>
          <h3>
            <img className={product ? undefined : "swirl"} src={SIDEBAR_MARKS[product?.hero ?? "project"]} alt="" draggable={false} />
            {product?.name ?? SETTINGS_TABS[place(tab)][1]}
          </h3>
          <div className="sscroll">
            {product && (
              <ProductPanel
                product={product}
                state={products[product.id]?.state ?? null}
                stateFailed={Boolean(products[product.id]?.error)}
                sharedWith={PRODUCTS.filter((p) => {
                  const other = products[p.id]?.state;
                  const here = products[product.id]?.state?.location?.path;
                  return p.id !== product.id && other?.installed && here && other.location?.path === here;
                }).map((p) => p.short)}
                refresh={refresh}
              />
            )}
            {tab === "launcher" && <LauncherPanel />}
            {tab === "troubleshooting" && <TroubleshootingPanel />}
          </div>
        </div>
        <p className="sfoot">Changes are saved automatically.</p>
        <button type="button" className="sclose" aria-label="Close Settings" onClick={onClose}>
          <svg viewBox="0 0 16 16" aria-hidden="true" focusable="false">
            <path d="M3 3l10 10M13 3L3 13" />
          </svg>
        </button>
      </div>
    </div>
  );
}
