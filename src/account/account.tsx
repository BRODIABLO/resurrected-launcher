// The global, optional Project account (#328): one sign-in for every product on this device.
// The native session is the only truth: after every request the status is read again, so a late
// answer can never show a sign-in the player cancelled or signed out of (#332).
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useApi } from "../api/context";
import { isLauncherError, type AccountStatus } from "../api/types";
import { useToast } from "../ui/Toast";

/** What this window is waiting on: at most one account action at a time. */
export type AccountBusy = "signing_in" | "cancelling" | "signing_out" | null;

export interface Account {
  /** null until the first status read. */
  status: AccountStatus | null;
  busy: AccountBusy;
  signIn(): Promise<void>;
  cancelSignIn(): Promise<void>;
  signOut(): Promise<void>;
  /** Reads the native status again (local, no network). */
  refresh(): Promise<AccountStatus | null>;
}

const AccountContext = createContext<Account | null>(null);

export function useAccount(): Account {
  const account = useContext(AccountContext);
  if (!account) throw new Error("useAccount needs an AccountProvider");
  return account;
}

export function signInFailureText(e: unknown): string {
  switch (isLauncherError(e) ? e.code : null) {
    case "account_unavailable":
      return "The Project account service can't be reached. Standard play is unaffected. Try again later.";
    case "sign_in_refused":
      return "Sign-in didn't complete. Try again.";
    case "operation_in_progress":
      return "A sign-in is already open in your browser.";
    default:
      return "Sign-in failed. Try again.";
  }
}

export function AccountProvider({ children }: { children: ReactNode }) {
  const api = useApi();
  const toast = useToast();
  const [status, setStatus] = useState<AccountStatus | null>(null);
  const [busy, setBusy] = useState<AccountBusy>(null);
  const busyRef = useRef<AccountBusy>(null);
  const cancelled = useRef(false);
  const mark = (b: AccountBusy) => {
    busyRef.current = b;
    setBusy(b);
  };

  const refresh = useCallback(
    () =>
      api.getAccountStatus().then(
        (s) => (setStatus(s), s),
        // An unreadable status hides sign-in; Standard never depends on it.
        () => (setStatus({ state: "unavailable" }), null),
      ),
    [api],
  );
  useEffect(() => void refresh(), [refresh]);

  const signIn = useCallback(async () => {
    if (busyRef.current) return;
    cancelled.current = false;
    mark("signing_in");
    try {
      await api.signIn();
    } catch (e) {
      const quiet = cancelled.current || (isLauncherError(e) && e.code === "cancelled");
      if (!quiet) toast.show({ tone: "error", text: signInFailureText(e) });
    } finally {
      await refresh();
      mark(null);
    }
  }, [api, refresh, toast]);

  const cancelSignIn = useCallback(async () => {
    if (busyRef.current !== "signing_in" && status?.state !== "signing_in") return;
    cancelled.current = true;
    const own = busyRef.current === "signing_in";
    if (own) mark("cancelling");
    await api.cancelSignIn().catch(() => false);
    // A sign-in opened before this window loaded has no promise here to settle it.
    if (!own) await refresh();
  }, [api, refresh, status]);

  const signOut = useCallback(async () => {
    if (busyRef.current) return;
    mark("signing_out");
    try {
      await api.signOut();
    } catch {
      toast.show({ tone: "error", text: "Couldn't remove the saved sign-in from this PC. Try again." });
    } finally {
      await refresh();
      mark(null);
    }
  }, [api, refresh, toast]);

  const value = useMemo(() => ({ status, busy, signIn, cancelSignIn, signOut, refresh }), [status, busy, signIn, cancelSignIn, signOut, refresh]);
  return <AccountContext.Provider value={value}>{children}</AccountContext.Provider>;
}
