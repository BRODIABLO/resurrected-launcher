import { useEffect, useId, useRef } from "react";
import { Spinner } from "../ui/pending";

export interface ProgressProps {
  label: string;
  /** Null when the step has no measure yet: an indeterminate bar with no % (#307). */
  percent: number | null;
  detail: string;
  cancelLabel: string;
  /** Omit to disable Cancel; `detail` then says why. */
  onCancel?: () => void;
  /** The striped bar of a safe stop. */
  striped?: boolean;
  /** Patch Notes: a 250px bar with Cancel and no detail line. */
  compact?: boolean;
  /** Cancel was chosen and hasn't answered yet (issue 138): a spinner, and no second request. */
  busy?: boolean;
  /** Omit the Cancel button when the running flow has no cancel command (e.g. Alpha setup, #365). */
  hideCancel?: boolean;
}

/** Replaces Play while an operation runs: label, %, bar, detail and Cancel. */
export function Progress({ label, percent, detail, cancelLabel, onCancel, striped, compact, busy, hideCancel }: ProgressProps) {
  const detailId = useId();
  const fill = useRef<HTMLDivElement>(null);
  const value = percent ?? 0;
  useEffect(() => {
    // CSSOM, not a style attribute: the CSP has `style-src 'self'`.
    // A clip, not a scale or width: the stripes keep their size, and nothing relayouts.
    fill.current?.style.setProperty("--p", String(value / 100));
  }, [value]);
  return (
    <div className={`progress${compact ? " compact" : ""}`}>
      <div className="progress-top">
        <b>{label}</b>
        {percent !== null && <span className="pct">{percent}%</span>}
      </div>
      <div
        className="track"
        role="progressbar"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={percent ?? undefined}
      >
        <div ref={fill} className={`fill${striped ? " striped" : ""}${percent === null ? " indeterminate" : ""}`} />
      </div>
      <div className="progress-bottom">
        <span id={detailId} className="detail">
          {detail}
        </span>
        {!hideCancel && (
          <button
            type="button"
            className="btn ghost small"
            disabled={!onCancel}
            aria-describedby={onCancel ? undefined : detailId}
            aria-busy={busy || undefined}
            aria-disabled={busy || undefined}
            onClick={busy ? undefined : onCancel}
          >
            {busy && <Spinner />}
            {cancelLabel}
          </button>
        )}
      </div>
    </div>
  );
}
