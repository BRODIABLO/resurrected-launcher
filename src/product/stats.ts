import type { ProgressEvent } from "../api/types";

export interface Sample {
  /** Milliseconds, from the receiver's clock. */
  at: number;
  event: ProgressEvent;
}

export interface ProgressStats {
  percent: number | null;
  bytesDone: number | null;
  bytesTotal: number | null;
  /** Bytes per second over the recent samples; null until two byte samples exist. */
  speed: number | null;
  /** Seconds; null without a speed. */
  secondsLeft: number | null;
  filesDone: number | null;
  filesTotal: number | null;
}

/** How far back speed is averaged. */
export const SPEED_WINDOW_MS = 5000;

/** Computes %, speed and time left from successive progress events of one operation. Every figure
 *  comes from the latest event, so a finished step's counts never show during the next (#307): a
 *  step that has not reported a count yet has a null percent, shown as an indeterminate bar. */
export function progressStats(samples: Sample[]): ProgressStats {
  const last = samples.at(-1)?.event ?? null;
  const bytes = last?.bytes_total ? last : null;
  const bytesDone = bytes?.bytes_done ?? null;
  const bytesTotal = bytes?.bytes_total ?? null;
  const files = last?.files_total ? last : null;
  const filesDone = files?.files_done ?? null;
  const filesTotal = files?.files_total ?? null;

  let speed: number | null = null;
  if (bytes && last?.phase === "downloading") {
    const lastAt = samples.at(-1)!.at;
    const window = samples.filter((s) => s.event.phase === "downloading" && s.event.bytes_total && lastAt - s.at <= SPEED_WINDOW_MS);
    const first = window[0];
    const dt = (lastAt - first.at) / 1000;
    const db = (bytesDone ?? 0) - (first.event.bytes_done ?? 0);
    if (dt > 0 && db > 0) speed = db / dt;
  }
  const secondsLeft = speed && bytesTotal !== null && bytesDone !== null ? (bytesTotal - bytesDone) / speed : null;

  let percent: number | null = null;
  if (filesTotal && filesDone !== null) percent = Math.floor((filesDone / filesTotal) * 100);
  else if (bytesTotal && bytesDone !== null) percent = Math.floor((bytesDone / bytesTotal) * 100);

  return { percent, bytesDone, bytesTotal, speed, secondsLeft, filesDone, filesTotal };
}
