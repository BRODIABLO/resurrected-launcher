import { useEffect, useId, useRef, useState } from "react";
import { useAccount } from "../account/account";
import { useApi } from "../api/context";
import { operationFailureText } from "../product/format";
import { PRODUCTS } from "../products";
import { SettingsDot } from "../selfupdate/SettingsDot";
import { arrowKeys } from "../ui/focus";
import { useExitGhost } from "../ui/motion";
import { Spinner } from "../ui/pending";
import { useToast } from "../ui/Toast";

const PERSON = (
  <svg className="account-icon" viewBox="0 0 24 24" aria-hidden="true" focusable="false">
    <circle cx="12" cy="8" r="4" />
    <path d="M4 21c0-4.4 3.6-7 8-7s8 2.6 8 7" />
  </svg>
);

const COG = (
  <svg className="account-icon gear" viewBox="0 0 24 24" aria-hidden="true" focusable="false">
    <path d="M10.3 3.2a1.8 1.8 0 0 1 3.4 0l.3 1a1.8 1.8 0 0 0 2.5 1l1-.4a1.8 1.8 0 0 1 2.3 2.4l-.5 1a1.8 1.8 0 0 0 1 2.4l1 .4a1.8 1.8 0 0 1 0 3.3l-1 .4a1.8 1.8 0 0 0-1 2.4l.5 1a1.8 1.8 0 0 1-2.4 2.3l-1-.4a1.8 1.8 0 0 0-2.4 1l-.3 1a1.8 1.8 0 0 1-3.4 0l-.3-1a1.8 1.8 0 0 0-2.4-1l-1 .4a1.8 1.8 0 0 1-2.4-2.3l.5-1a1.8 1.8 0 0 0-1-2.4l-1-.4a1.8 1.8 0 0 1 0-3.3l1-.4a1.8 1.8 0 0 0 1-2.4l-.5-1a1.8 1.8 0 0 1 2.4-2.4l1 .5a1.8 1.8 0 0 0 2.4-1z" />
    <circle cx="12" cy="12.6" r="3.2" />
  </svg>
);

interface AccountMenuItem {
  id: string;
  label: string;
  /** Opens a page in the browser. */
  external?: boolean;
  dot?: boolean;
  disabled?: boolean;
  onSelect: () => void;
}

export interface AccountControlProps {
  settingsOpen: boolean;
  onOpenSettings: () => void;
}

const ITEM = "[role=menuitem]";

// Mirrors native `shown_name` (#375): bidi, line-break and control characters disqualify a name;
// invisible or filler characters alone leave nothing to show.
const BANNED = /[\p{Cc}\u200E\u200F\u2028-\u202E\u2066-\u2069]/u;
const INVISIBLE = /^(?:[\s\u00AD\u115F\u1160\u180E\u200B-\u200D\u2060-\u2064\u2800\u3164\uFEFF\uFFA0]|\u034F)*$/u;

/** The signed-in label: the account's display name when usable, else "Signed in". Never `account_id`. */
export function signedInLabel(status: { account_id: string; display_name?: string }): string {
  const name = status.display_name?.trim() ?? "";
  const usable =
    [...name].length >= 1 &&
    [...name].length <= 32 &&
    !BANNED.test(name) &&
    !INVISIBLE.test(name) &&
    name !== status.account_id;
  return usable ? name : "Signed in";
}

/**
 * Single top-right account and Settings menu in the launcher header row below window controls (#363, #437):
 * a round avatar, named on hover and focus, that opens a card saying who is signed in, above the menu.
 * - Signed in: the Discord display name, else a neutral label (never account_id); Account details, Settings, Sign out.
 * - Signed out / signing in: what signing in is for; Sign in / Cancel sign-in and Settings.
 * - Unavailable (no account service): a gear that opens Settings, with no misleading account label.
 */
export function AccountControl({ settingsOpen, onOpenSettings }: AccountControlProps) {
  const api = useApi();
  const toast = useToast();
  const { status, busy, signIn, cancelSignIn, signOut } = useAccount();
  const [open, setOpen] = useState(false);
  const focusEdge = useRef<"first" | "last">("first");
  const trigger = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const headId = useId();
  const menuId = useId();
  const hasAccount = Boolean(status && status.state !== "unavailable");

  useExitGhost(list, open && hasAccount);

  useEffect(() => {
    if (!open || !hasAccount) return;
    const items = list.current?.querySelectorAll<HTMLElement>(ITEM);
    if (!items?.length) return;
    (focusEdge.current === "last" ? items[items.length - 1] : items[0]).focus();
  }, [open, hasAccount]);

  useEffect(() => {
    if (!open || !hasAccount) return;
    const away = (e: MouseEvent) => {
      const t = e.target as Node;
      if (!list.current?.contains(t) && !trigger.current?.contains(t)) setOpen(false);
    };
    document.addEventListener("mousedown", away);
    return () => document.removeEventListener("mousedown", away);
  }, [open, hasAccount]);

  // `ring`: keyboard close restores a visible focus ring; pointer selection avoids a lingering ring.
  const close = (refocus: boolean, ring = true) => {
    setOpen(false);
    if (refocus) trigger.current?.focus({ focusVisible: ring });
  };

  if (status === null) return null; // The first status read is local and short.

  if (!hasAccount) {
    return (
      <div className="account-menu-wrap">
        <button
          type="button"
          className="account-menu-trigger settings-gear"
          aria-haspopup="dialog"
          aria-expanded={settingsOpen}
          onClick={onOpenSettings}
        >
          {COG}
          <span className="trigger-name">Settings</span>
          <SettingsDot />
        </button>
      </div>
    );
  }

  const waiting = busy === "signing_in" || busy === "cancelling" || status.state === "signing_in";
  const settings: AccountMenuItem = { id: "settings", label: "Settings", dot: true, onSelect: onOpenSettings };

  /** The avatar's name on hover, and the card's two lines. */
  let name: string;
  let title: string;
  let line: string;
  let items: AccountMenuItem[];

  if (waiting) {
    const cancelling = busy === "cancelling";
    name = title = cancelling ? "Cancelling…" : "Signing in…";
    line = cancelling ? "Closing the sign-in" : "Finish in browser";
    items = [{ id: "cancel-sign-in", label: "Cancel sign-in", disabled: cancelling, onSelect: () => void cancelSignIn() }, settings];
  } else if (status.state === "signed_in") {
    const signingOut = busy === "signing_out";
    const label = signedInLabel(status);
    name = signingOut ? "Signing out…" : label;
    title = label === "Signed in" ? "Project account" : label;
    line = signingOut ? "Signing out…" : "Signed in";
    items = [
      {
        id: "details",
        label: "Account details",
        external: true,
        onSelect: () =>
          void api.openSocialLink("account").catch((e) => toast.show({ tone: "error", text: operationFailureText(e, PRODUCTS[0].short) })),
      },
      settings,
      { id: "sign-out", label: "Sign out", disabled: signingOut, onSelect: () => void signOut() },
    ];
  } else {
    name = "Account";
    title = "Not signed in";
    line = "Optional. Sign in to show your account's looks in PD2R Standard.";
    items = [{ id: "sign-in", label: "Sign in", onSelect: () => void signIn() }, settings];
  }
  const face = (
    <>
      {waiting || busy === "signing_out" ? <Spinner /> : PERSON}
      {status.state === "signed_in" && <span className="signed-in-dot" aria-hidden="true" />}
    </>
  );

  return (
    <div className="account-menu-wrap">
      <button
        ref={trigger}
        type="button"
        className="account-menu-trigger avatar"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        onClick={() => {
          focusEdge.current = "first";
          setOpen((o) => !o);
        }}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            focusEdge.current = e.key === "ArrowUp" ? "last" : "first";
            setOpen(true);
          }
        }}
      >
        {face}
        <span className="trigger-name account-name">{name}</span>
        <SettingsDot />
      </button>
      {open && (
        <div ref={list} className="menu account-menu">
          <div className="account-card" id={headId}>
            <span className="avatar">{face}</span>
            <span className="account-title">{title}</span>
            <span className="why">{line}</span>
          </div>
          <div
            id={menuId}
            role="menu"
            aria-labelledby={headId}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.stopPropagation();
                close(true);
              } else if (e.key === "Tab") {
                close(false);
              } else {
                arrowKeys(ITEM, "vertical")(e);
              }
            }}
          >
            {items.map((item) => (
              <button
                key={item.id}
                type="button"
                role="menuitem"
                tabIndex={-1}
                aria-disabled={item.disabled || undefined}
                onClick={(e) => {
                  if (item.disabled) return;
                  // detail is 0 for Enter or Space, the click count for a pointer.
                  close(true, e.detail === 0);
                  item.onSelect();
                }}
              >
                {item.label}
                {item.external && <span aria-hidden="true">↗</span>}
                {item.dot && <SettingsDot />}
              </button>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
