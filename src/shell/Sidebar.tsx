import type { SettingsTab } from "../settings";
import { useApi } from "../api/context";
import { PRODUCTS } from "../products";
import { operationFailureText } from "../product/format";
import { useToast } from "../ui/Toast";
import type { Badge } from "../product/journey";
import { SettingsDot } from "../selfupdate/SettingsDot";
import { arrowKeys } from "../ui/focus";
import { BRANDING } from "./branding";

// Brand marks from Simple Icons (CC0), all on one 24x24 grid. The round GitHub mark fills the full
// grid height, so it is scaled about its centre down to the 18.4-unit height of the other two.
const SOCIAL = [
  { id: "github", label: "GitHub", transform: "matrix(.787 0 0 .787 2.556 2.556)", path: "M12 .297c-6.63 0-12 5.373-12 12 0 5.303 3.438 9.8 8.205 11.385.6.113.82-.258.82-.577 0-.285-.01-1.04-.015-2.04-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729 1.205.084 1.838 1.236 1.838 1.236 1.07 1.835 2.809 1.305 3.495.998.108-.776.417-1.305.76-1.605-2.665-.3-5.466-1.332-5.466-5.93 0-1.31.465-2.38 1.235-3.22-.135-.303-.54-1.523.105-3.176 0 0 1.005-.322 3.3 1.23.96-.267 1.98-.399 3-.405 1.02.006 2.04.138 3 .405 2.28-1.552 3.285-1.23 3.285-1.23.645 1.653.24 2.873.12 3.176.765.84 1.23 1.91 1.23 3.22 0 4.61-2.805 5.625-5.475 5.92.42.36.81 1.096.81 2.22 0 1.606-.015 2.896-.015 3.286 0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12" },
] as const;

export type View = { kind: "product"; id: string } | { kind: "settings"; tab?: SettingsTab };

const BADGE_NAME: Record<Exclude<Badge["kind"], "progress">, [string, string]> = {
  update: ["↑", "update available"],
  running: ["●", "running"],
  error: ["!", "error"],
};

function BadgeView({ badge }: { badge: Badge }) {
  const [glyph, name] = badge.kind === "progress" ? [badge.text, `${badge.text} done`] : BADGE_NAME[badge.kind];
  return (
    <span className={`badge badge-${badge.kind}`} role="img" aria-label={name}>
      {glyph}
    </span>
  );
}

export interface SidebarProps {
  view: View;
  badges: Record<string, Badge | null>;
  onSelect: (view: View) => void;
}

/** Branding, the products in spec order (arrow keys move between them), then Settings and the community links at the bottom. */
export function Sidebar({ view, badges, onSelect }: SidebarProps) {
  const api = useApi();
  const toast = useToast();
  const current = view.kind === "product" ? view.id : null;
  return (
    <nav className="sidebar" aria-label="Launcher">
      <div className="brand">
        <span className="glyph" aria-hidden="true">
          {BRANDING.glyph}
        </span>
        <span className="name">{BRANDING.name}</span>
      </div>
      <ul className="products" aria-label="Products" onKeyDown={arrowKeys(".item", "vertical")}>
        {PRODUCTS.map((p, i) => {
          const active = p.id === current;
          const badge = badges[p.id];
          return (
            <li key={p.id}>
              <button
                type="button"
                className="item"
                aria-current={active ? "page" : undefined}
                tabIndex={active || (current === null && i === 0) ? 0 : -1}
                onClick={() => onSelect({ kind: "product", id: p.id })}
              >
                <span className="item-name">{p.name}</span>
                {badge && <BadgeView badge={badge} />}
              </button>
            </li>
          );
        })}
      </ul>
      <button
        type="button"
        className="item settings"
        aria-current={view.kind === "settings" ? "page" : undefined}
        onClick={() => onSelect({ kind: "settings" })}
      >
        <svg className="cog" viewBox="0 0 24 24" aria-hidden="true" focusable="false">
          <circle cx="12" cy="12" r="3.2" />
          <path d="M12 2.5v3M12 18.5v3M2.5 12h3M18.5 12h3M5.3 5.3l2.1 2.1M16.6 16.6l2.1 2.1M5.3 18.7l2.1-2.1M16.6 7.4l2.1-2.1" />
          <circle cx="12" cy="12" r="6.5" />
        </svg>
        Settings
        <SettingsDot />
      </button>
      <div className="social" role="group" aria-label="Community links">
        {SOCIAL.map((s) => (
          <button
            key={s.id}
            type="button"
            className="social-link"
            aria-label={s.label}
            title={s.label}
            onClick={() =>
              void api
                .openSocialLink(s.id)
                .catch((e) =>
                  toast.show({ tone: "error", text: operationFailureText(e, PRODUCTS[0].short) }),
                )
            }
          >
            <svg
              className="social-icon"
              viewBox="0 0 24 24"
              aria-hidden="true"
              focusable="false"
            >
              <path d={s.path} transform={"transform" in s ? s.transform : undefined} />
            </svg>
          </button>
        ))}
      </div>
    </nav>
  );
}
