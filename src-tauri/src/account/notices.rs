//! Announcements and countdowns for one League game (#430): what is active now
//! and what the player has been told. No clock, file or network of its own: every
//! call takes `now`. The game's own polls drive it, so a reminder nobody could
//! see is skipped, and a countdown goes on while the service is away.
//! Contract: docs/specs/project-account.md.

use std::collections::BTreeMap;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::alpha::sync::wire::Mode;

/// A reminder or an end the game asks for later than this is skipped: while it
/// did not ask, nothing synced, so the countdown may have moved or been canceled.
const LATE_MS: u64 = 10_000;
/// Longer text could fill a whole reply to the game.
const TEXT_BYTES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Priority {
    Important,
    Urgent,
    #[serde(other)]
    Info,
}

#[derive(Deserialize)]
struct Announcement {
    id: u64,
    kind: String,
    priority: Priority,
    text: String,
    until: u64,
}

#[derive(Deserialize)]
struct Countdown {
    id: u64,
    priority: Priority,
    label: String,
    ends: u64,
    reminders: Vec<u64>,
    done: Option<String>,
}

/// Everything active in one answer of the service, which is state, not events.
#[derive(Deserialize)]
pub(super) struct Active {
    now_ms: u64,
    notices: Vec<Announcement>,
    countdowns: Vec<Countdown>,
}

struct Running {
    c: Countdown,
    /// The player has seen it, so its end or cancellation means something.
    told: bool,
    /// Its remaining time is still to be told: at first sight and once moved.
    tell: bool,
    /// Service time up to which its reminders are done.
    past: u64,
    over: bool,
}

/// One line for the game, and the id and end of the announcement it shows.
pub(super) struct Notice {
    pub(super) announcement: Option<(u64, u64)>,
    pub(super) body: Value,
}

impl Notice {
    fn new(priority: Priority, text: &str, banner: bool) -> Self {
        let banner = banner && priority != Priority::Info;
        Self {
            announcement: None,
            body: json!({ "kind": "notice", "priority": priority, "text": text, "banner": banner }),
        }
    }
}

#[derive(Default)]
pub(super) struct Notices {
    /// The mode the service answered for.
    mode: Option<Mode>,
    /// The service's clock in milliseconds, and when it said so.
    clock: Option<(Instant, u64)>,
    /// Announcements shown, in this launch or an earlier one: id and end. An id
    /// counts only until then, as a replaced service numbers from 1 again.
    pub(super) shown: BTreeMap<u64, u64>,
    announcements: Vec<Announcement>,
    countdowns: Vec<Running>,
    canceled: Vec<Countdown>,
}

impl Notices {
    /// Takes the answer for `mode` to a request made at `sent`, read at `got`.
    pub(super) fn update(&mut self, mode: Mode, active: Active, sent: Instant, got: Instant) {
        let same_mode = self.mode.replace(mode) == Some(mode);
        let half = got.saturating_duration_since(sent) / 2;
        self.clock = Some((sent + half, active.now_ms));
        self.announcements = active.notices;
        self.announcements
            .retain(|a| a.kind == "announcement" && fits(&a.text));
        let mut before = std::mem::take(&mut self.countdowns);
        for c in active.countdowns {
            if !fits(&c.label) || !c.done.as_deref().is_none_or(fits) {
                continue;
            }
            let known = before.iter().position(|r| r.c.id == c.id);
            self.countdowns
                .push(match known.map(|i| before.swap_remove(i)) {
                    Some(r) if r.c.ends == c.ends => Running { c, ..r },
                    known => Running {
                        c,
                        told: known.is_some_and(|r| r.told),
                        tell: true,
                        past: 0,
                        over: false,
                    },
                });
        }
        // Gone from the answer. One for the other mode is neither over nor canceled.
        for r in before {
            if !same_mode || !r.told || r.over {
                continue;
            }
            // Within a second of its end it ran out: the service may round.
            if millis(r.c.ends) <= active.now_ms.saturating_add(1000) {
                self.countdowns.push(r);
            } else {
                self.canceled.push(r.c);
            }
        }
    }

    /// The service's clock at `now`, in milliseconds.
    pub(super) fn time(&self, now: Instant) -> Option<u64> {
        let (at, ms) = self.clock?;
        let since = now.saturating_duration_since(at).as_millis();
        Some(ms.saturating_add(u64::try_from(since).unwrap_or(u64::MAX)))
    }

    /// What a game in `mode` must be told now, each once.
    pub(super) fn due(&mut self, mode: Mode, now: Instant) -> Vec<Notice> {
        let Some(t) = self.time(now).filter(|_| self.mode == Some(mode)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for a in &self.announcements {
            let shown = self.shown.get(&a.id).is_some_and(|end| t < millis(*end));
            if t < millis(a.until) && !shown {
                self.shown.insert(a.id, a.until);
                out.push(Notice {
                    announcement: Some((a.id, a.until)),
                    ..Notice::new(a.priority, &a.text, true)
                });
            }
        }
        for c in self.canceled.drain(..) {
            let text = format!("{} was canceled.", c.label);
            out.push(Notice::new(c.priority, &text, false));
        }
        for r in &mut self.countdowns {
            let (c, ends) = (&r.c, millis(r.c.ends));
            if t >= ends {
                if r.told && !r.over && t - ends <= LATE_MS {
                    let up = || format!("{}: time is up.", c.label);
                    let text = c.done.clone().unwrap_or_else(up);
                    out.push(Notice::new(c.priority, &text, true));
                }
                r.over = true;
                continue;
            }
            let left = (ends - t).div_ceil(1000);
            let reminder = c.reminders.iter().copied().filter(|s| {
                let at = ends.saturating_sub(millis(*s));
                r.past < at && at <= t && t - at <= LATE_MS
            });
            if r.tell {
                out.push(Notice::new(c.priority, &remaining(c, left), !r.told));
                (r.tell, r.told) = (false, true);
            } else if let Some(s) = reminder.min() {
                // A second counts near the end; before that the round time reads better.
                let left = if s > 60 { s } else { left };
                out.push(Notice::new(c.priority, &remaining(c, left), s <= 60));
            }
            r.past = r.past.max(t);
        }
        out
    }

    /// Every countdown for `mode`, soonest first; `None` before the service said
    /// which ones run.
    pub(super) fn list(&self, mode: Mode, now: Instant) -> Option<Vec<String>> {
        let t = self.time(now).filter(|_| self.mode == Some(mode))?;
        let mut all: Vec<_> = self.countdowns.iter().map(|r| &r.c).collect();
        all.retain(|c| t < millis(c.ends));
        all.sort_by_key(|c| c.ends);
        let line = |c: &&Countdown| remaining(c, (millis(c.ends) - t).div_ceil(1000));
        Some(all.iter().map(line).collect())
    }
}

fn fits(text: &str) -> bool {
    (1..=TEXT_BYTES).contains(&text.len())
}

fn millis(seconds: u64) -> u64 {
    seconds.saturating_mul(1000)
}

fn remaining(c: &Countdown, left: u64) -> String {
    format!("{} in {}", c.label, span(left))
}

/// `2 days 3 hours`, `10 minutes`, `1 minute 30 seconds`: the largest unit and
/// the one below it.
pub(super) fn span(seconds: u64) -> String {
    let units = [
        (seconds / 86400, "day"),
        (seconds / 3600 % 24, "hour"),
        (seconds / 60 % 60, "minute"),
        (seconds % 60, "second"),
    ];
    let first = units.iter().position(|(n, _)| *n > 0).unwrap_or(3);
    let words = units[first..].iter().take(2).enumerate();
    words
        .filter(|(i, (n, _))| *i == 0 || *n > 0)
        .map(|(_, (n, unit))| format!("{n} {unit}{}", if *n == 1 { "" } else { "s" }))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use Mode::{Hardcore, Softcore};

    /// The service's clock when the test starts; this PC's is never asked.
    const T0: u64 = 1_900_000_000;

    struct Rig {
        n: Notices,
        start: Instant,
    }

    fn rig() -> Rig {
        Rig {
            n: Notices::default(),
            start: Instant::now(),
        }
    }

    fn countdown(id: u64, label: &str, ends_in: u64) -> Value {
        json!({"id": id, "rev": 1, "priority": "important", "label": label, "ends": T0 + ends_in,
            "reminders": [600, 60, 10], "done": null})
    }

    fn announcement(id: u64, priority: &str, until_in: u64) -> Value {
        json!({"id": id, "rev": 1, "kind": "announcement", "priority": priority,
            "text": format!("News {id}"), "starts": T0, "until": T0 + until_in})
    }

    impl Rig {
        fn at(&self, s: f64) -> Instant {
            self.start + Duration::from_secs_f64(s)
        }
        /// An answer `s` seconds in, with what the service has active then.
        fn sync(&mut self, s: f64, mode: Mode, notices: Value, countdowns: Value) {
            let now_ms = T0 * 1000 + (s * 1000.0) as u64;
            let active =
                json!({"now_ms": now_ms, "notices": notices, "countdowns": countdowns, "on": true});
            let active = serde_json::from_value(active).unwrap();
            let at = self.at(s);
            self.n.update(mode, active, at, at);
        }
        fn poll(&mut self, s: f64) -> Vec<(String, bool)> {
            let at = self.at(s);
            let line = |n: Notice| {
                let text = n.body["text"].as_str().unwrap().to_owned();
                (text, n.body["banner"].as_bool().unwrap())
            };
            self.n.due(Softcore, at).into_iter().map(line).collect()
        }
        /// Polls every second from `from` to `to`.
        fn play(&mut self, from: u64, to: u64) -> Vec<(String, bool)> {
            (from..=to).flat_map(|s| self.poll(s as f64)).collect()
        }
    }

    fn lines(want: &[(&str, bool)]) -> Vec<(String, bool)> {
        want.iter().map(|(t, b)| ((*t).to_owned(), *b)).collect()
    }

    /// One answer, then an outage: first sight, each reminder once, and zero.
    #[test]
    fn a_countdown_runs_on_without_the_service() {
        let mut r = rig();
        r.sync(
            0.0,
            Softcore,
            json!([]),
            json!([countdown(1, "Reset", 700)]),
        );
        let want = [
            ("Reset in 11 minutes 40 seconds", true),
            ("Reset in 10 minutes", false),
            ("Reset in 1 minute", true),
            ("Reset in 10 seconds", true),
            ("Reset: time is up.", true),
        ];
        assert_eq!(r.play(0, 900), lines(&want));
    }

    #[test]
    fn a_missed_reminder_is_skipped_and_a_late_one_says_the_true_time() {
        let mut r = rig();
        r.sync(
            0.0,
            Softcore,
            json!([]),
            json!([countdown(1, "Reset", 700)]),
        );
        r.poll(0.0);
        // A long load: 600 s and 60 s passed more than 10 s ago.
        assert_eq!(r.poll(110.5), []);
        assert_eq!(r.poll(651.0), []);
        assert_eq!(r.poll(694.0), lines(&[("Reset in 6 seconds", true)]));
        assert_eq!(r.poll(695.0), []);
        // The end a little late, too.
        assert_eq!(r.poll(709.0), lines(&[("Reset: time is up.", true)]));
        assert_eq!(r.poll(710.0), []);
    }

    /// In the menu nothing polls or syncs, so the old end may no longer be true.
    #[test]
    fn an_end_passed_in_the_menu_is_not_told() {
        for moved in [false, true] {
            let mut r = rig();
            r.sync(
                0.0,
                Softcore,
                json!([]),
                json!([countdown(1, "Reset", 700)]),
            );
            r.poll(0.0);
            assert_eq!(r.poll(1000.0), [], "before the next game's first sync");
            let now = if moved {
                json!([countdown(1, "Reset", 1601)])
            } else {
                json!([])
            };
            r.sync(1001.0, Softcore, json!([]), now);
            let want: &[_] = if moved {
                &[("Reset in 10 minutes", false)]
            } else {
                &[]
            };
            assert_eq!(r.poll(1001.0), lines(want));
        }
    }

    #[test]
    fn a_moved_countdown_says_so_once_and_a_reworded_one_does_not() {
        let mut r = rig();
        r.sync(
            0.0,
            Softcore,
            json!([]),
            json!([countdown(1, "Reset", 700)]),
        );
        r.play(0, 101);
        // Later: the reminders come again for the new end.
        r.sync(
            102.0,
            Softcore,
            json!([]),
            json!([countdown(1, "Reset", 762)]),
        );
        let moved = [
            ("Reset in 11 minutes", false),
            ("Reset in 10 minutes", false),
        ];
        assert_eq!(r.play(102, 200), lines(&moved));
        let mut reworded = countdown(1, "Restart", 762);
        reworded["done"] = json!("Restarting now.");
        r.sync(201.0, Softcore, json!([]), json!([reworded]));
        let rest = [
            ("Restart in 1 minute", true),
            ("Restart in 10 seconds", true),
            ("Restarting now.", true),
        ];
        assert_eq!(r.play(201, 800), lines(&rest));
    }

    #[test]
    fn a_canceled_countdown_is_one_line_and_a_finished_one_is_not_canceled() {
        let mut r = rig();
        let both = json!([countdown(1, "Reset", 700), countdown(2, "Race", 30)]);
        r.sync(0.0, Softcore, json!([]), both);
        r.poll(0.0);
        r.poll(21.0);
        // "Race" leaves the answer half a second early: it still ends on time.
        r.sync(29.5, Softcore, json!([]), json!([]));
        assert_eq!(r.poll(29.6), lines(&[("Reset was canceled.", false)]));
        assert_eq!(r.play(30, 800), lines(&[("Race: time is up.", true)]));
    }

    #[test]
    fn joining_late_tells_the_time_left_and_never_an_end_not_seen_coming() {
        let mut r = rig();
        let both = json!([countdown(1, "Reset", 700), countdown(2, "Race", 200)]);
        r.sync(195.0, Softcore, json!([]), both);
        // The game asks only after "Race" is over.
        let got = r.play(201, 639);
        assert_eq!(got, lines(&[("Reset in 8 minutes 19 seconds", true)]));
    }

    /// Only the service's clock counts, taken halfway through the request.
    #[test]
    fn the_clock_is_the_services() {
        let mut r = rig();
        let active = json!({"now_ms": (T0 + 100) * 1000, "notices": [],
            "countdowns": [countdown(1, "Reset", 700)]});
        let (sent, got) = (r.at(0.0), r.at(4.0));
        r.n.update(Softcore, serde_json::from_value(active).unwrap(), sent, got);
        assert_eq!(r.n.time(r.at(4.0)), Some((T0 + 102) * 1000));
        assert_eq!(
            r.poll(4.0),
            lines(&[("Reset in 9 minutes 58 seconds", true)])
        );
        // The next answer sets the clock back: nothing is told twice.
        assert_eq!(r.poll(542.0), lines(&[("Reset in 1 minute", true)]));
        r.sync(
            638.0,
            Softcore,
            json!([]),
            json!([countdown(1, "Reset", 700)]),
        );
        assert_eq!(r.poll(640.0), []);
    }

    #[test]
    fn several_countdowns_run_beside_each_other_and_list_soonest_first() {
        let mut r = rig();
        assert_eq!(r.n.list(Softcore, r.start), None, "not known yet");
        let two = json!([countdown(1, "Season end", 90_000), countdown(2, "Race", 65)]);
        r.sync(0.0, Softcore, json!([]), two);
        assert_eq!(r.poll(0.0).len(), 2);
        let list = |r: &Rig, s: f64| r.n.list(Softcore, r.at(s)).unwrap();
        assert_eq!(
            list(&r, 1.0),
            ["Race in 1 minute 4 seconds", "Season end in 1 day"]
        );
        assert_eq!(r.poll(5.0), lines(&[("Race in 1 minute", true)]));
        assert_eq!(list(&r, 65.0), ["Season end in 1 day"]);
        r.sync(66.0, Softcore, json!([]), json!([]));
        assert!(list(&r, 66.0).is_empty());
    }

    #[test]
    fn an_announcement_shows_once_while_it_is_active() {
        let mut r = rig();
        let news = json!([announcement(1, "info", 60), announcement(2, "urgent", 60)]);
        r.sync(0.0, Softcore, news.clone(), json!([]));
        assert_eq!(r.poll(0.0), lines(&[("News 1", false), ("News 2", true)]));
        r.sync(5.0, Softcore, news, json!([]));
        assert_eq!(r.poll(5.0), []);
        // Over, or taken back, before the game asked.
        let more = json!([announcement(3, "info", 20), announcement(4, "info", 90)]);
        r.sync(10.0, Softcore, more, json!([]));
        r.sync(
            15.0,
            Softcore,
            json!([announcement(3, "info", 20)]),
            json!([]),
        );
        assert_eq!(r.poll(20.0), []);
    }

    /// A character of the other mode: its notices only, and nothing "canceled".
    #[test]
    fn the_other_modes_countdowns_go_quietly() {
        let mut r = rig();
        r.sync(
            0.0,
            Hardcore,
            json!([]),
            json!([countdown(1, "Reset", 700)]),
        );
        assert_eq!(r.poll(0.0), [], "answered for hardcore");
        assert_eq!(r.n.due(Hardcore, r.start).len(), 1);
        r.sync(5.0, Softcore, json!([]), json!([]));
        assert_eq!(r.play(5, 800), []);
    }

    #[test]
    fn a_span_names_two_units_at_most() {
        for (s, want) in [
            (0, "0 seconds"),
            (1, "1 second"),
            (60, "1 minute"),
            (90, "1 minute 30 seconds"),
            (3600, "1 hour"),
            (3605, "1 hour"),
            (183_600, "2 days 3 hours"),
        ] {
            assert_eq!(span(s), want);
        }
    }
}
