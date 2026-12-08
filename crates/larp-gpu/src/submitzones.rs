//! The submit path's zones in the profiler (builds that are its client,
//! `larp_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".
//!
//! With `LARP_CARD_TIMES` set the same places are also timed without a
//! profiler ([`report`], printed with the frame line): the time each place
//! takes on its own (what is entered inside it is not in it), by whether the
//! thread is one that makes the title's `ExecuteCommandLists` or another, and
//! each outermost call over `LARP_SUBMIT_SLOW_MS` (5 by default) is logged
//! with the places its time went to. A diagnostic: it changes nothing the
//! layer does.

use larp_tracy::Zone;
use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
    /// Barrier recording inside a send: the transitions a list names.
    Barriers,
    /// The `ExecuteCommandLists` itself, inside a [`Kind::Host`] call.
    Execute,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    timed: bool,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    let timed = clock::on();
    if timed {
        clock::enter(place as usize);
    }
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, timed };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, timed }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let timed = clock::on();
    if timed {
        clock::enter(Place::Lock as usize);
    }
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, timed };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, timed }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.timed {
            clock::leave();
        }
        if !larp_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    if clock::on() {
        clock::to(place as usize);
    }
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
#[must_use]
pub(crate) struct Within {
    _zone: Zone,
    timed: bool,
}

impl Drop for Within {
    fn drop(&mut self) {
        if self.timed {
            clock::leave();
        }
    }
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Within {
    use larp_tracy::location as at;
    let timed = clock::on();
    if timed {
        clock::enter(PLACES + kind as usize);
    }
    if !larp_tracy::connected() {
        return Within { _zone: Zone::off(), timed };
    }
    let zone = Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
        Kind::Barriers => at!("record: barriers"),
        Kind::Execute => at!("record: ExecuteCommandLists"),
    });
    Within { _zone: zone, timed }
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

/// How many [`Place`]s there are, and so where the [`Kind`]s start in the
/// timing tables.
const PLACES: usize = Place::FrameWait as usize + 1;
const SLOTS: usize = PLACES + 5;

/// What a place or kind is called in the report.
const NAMES: [&str; SLOTS] = [
    "lock",
    "plan_card_order",
    "late_blocked",
    "sweep",
    "make_waiting",
    "write-watch ask",
    "steps",
    "preludes",
    "flushes",
    "snapshots",
    "pieces_send",
    "texture_send",
    "small_send",
    "card_before",
    "execute+signal",
    "after the send",
    "waited-for submission",
    "queue call itself",
    "join the line",
    "wait under 256 lists",
    "land",
    "release_held",
    "present",
    "queue Signal",
    "queue Wait",
    "frame event wait",
    "WAIT landings/card",
    "WAIT submission lock",
    "host call",
    "record: barriers",
    "record: ExecuteCommandLists",
];

/// The place's time without a profiler (`LARP_CARD_TIMES`): each place's time
/// on its own, summed per window by the kind of thread, and the outermost
/// calls that took long.
mod clock {
    use super::*;

    pub(super) fn on() -> bool {
        crate::cardzones::times()
    }

    /// Calls over this many milliseconds are logged one by one.
    fn slow_ns() -> u64 {
        static SLOW: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        *SLOW.get_or_init(|| {
            let ms = std::env::var("LARP_SUBMIT_SLOW_MS").ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(5.0);
            (ms.max(0.0) * 1e6) as u64
        })
    }

    /// Per class (0 other threads, 1 threads that made a title queue's
    /// `ExecuteCommandLists`): ns and entries per slot; outermost calls
    /// (count, ns, over the limit, the longest ns).
    struct Sums {
        ns: [[AtomicU64; SLOTS]; 2],
        entries: [[AtomicU64; SLOTS]; 2],
        outer: [[AtomicU64; 4]; 2],
    }
    #[allow(clippy::declare_interior_mutable_const)]
    const Z: AtomicU64 = AtomicU64::new(0);
    #[allow(clippy::declare_interior_mutable_const)]
    const ROW: [AtomicU64; SLOTS] = [Z; SLOTS];
    #[allow(clippy::declare_interior_mutable_const)]
    const OUTER_ROW: [AtomicU64; 4] = [Z; 4];
    static SUMS: Sums = Sums { ns: [ROW; 2], entries: [ROW; 2], outer: [OUTER_ROW; 2] };
    /// Calls logged one by one, so a long run's log does not fill with them.
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    const LOG_LIMIT: u32 = 4000;

    struct Clock {
        depth: u32,
        cur: Option<usize>,
        since: Option<Instant>,
        stack: Vec<Option<usize>>,
        ns: [u64; SLOTS],
        entries: [u64; SLOTS],
        start: Option<Instant>,
        first: usize,
        title: bool,
    }

    thread_local! {
        static CLOCK: RefCell<Clock> = const {
            RefCell::new(Clock {
                depth: 0,
                cur: None,
                since: None,
                stack: Vec::new(),
                ns: [0; SLOTS],
                entries: [0; SLOTS],
                start: None,
                first: 0,
                title: false,
            })
        };
    }

    impl Clock {
        /// Charges what ran since the last change to the slot it was in.
        fn charge(&mut self, now: Instant) {
            if let (Some(slot), Some(since)) = (self.cur, self.since) {
                self.ns[slot] += now.saturating_duration_since(since).as_nanos() as u64;
            }
            self.since = Some(now);
        }
    }

    /// A class's summed ns of a slot (the tests).
    #[cfg(test)]
    pub(super) fn class_ns(class: usize, slot: usize) -> u64 {
        SUMS.ns[class][slot].load(Ordering::Relaxed)
    }

    pub(super) fn enter(slot: usize) {
        CLOCK.with(|c| {
            let mut c = c.borrow_mut();
            let now = Instant::now();
            if c.depth == 0 {
                c.ns = [0; SLOTS];
                c.entries = [0; SLOTS];
                c.stack.clear();
                c.cur = None;
                c.since = None;
                c.start = Some(now);
                c.first = slot;
            }
            if slot == Place::Queue as usize {
                c.title = true;
            }
            c.charge(now);
            let prev = c.cur;
            c.stack.push(prev);
            c.cur = Some(slot);
            c.entries[slot] += 1;
            c.depth += 1;
        });
    }

    pub(super) fn to(slot: usize) {
        CLOCK.with(|c| {
            let mut c = c.borrow_mut();
            if c.depth == 0 {
                return;
            }
            let now = Instant::now();
            c.charge(now);
            c.cur = Some(slot);
            c.entries[slot] += 1;
        });
    }

    pub(super) fn leave() {
        CLOCK.with(|c| {
            let mut c = c.borrow_mut();
            if c.depth == 0 {
                return;
            }
            let now = Instant::now();
            c.charge(now);
            c.cur = c.stack.pop().flatten();
            c.depth -= 1;
            if c.depth == 0 {
                finish(&mut c, now);
            }
        });
    }

    /// The outermost call ended: into the window's sums, and into the log
    /// if it took long.
    fn finish(c: &mut Clock, now: Instant) {
        let class = usize::from(c.title);
        let total = c.start.map_or(0, |s| now.saturating_duration_since(s).as_nanos() as u64);
        for i in 0..SLOTS {
            if c.ns[i] != 0 {
                SUMS.ns[class][i].fetch_add(c.ns[i], Ordering::Relaxed);
            }
            if c.entries[i] != 0 {
                SUMS.entries[class][i].fetch_add(c.entries[i], Ordering::Relaxed);
            }
        }
        // The title's wait for its frame event is not work.
        if c.first == Place::FrameWait as usize {
            return;
        }
        let outer = &SUMS.outer[class];
        outer[0].fetch_add(1, Ordering::Relaxed);
        outer[1].fetch_add(total, Ordering::Relaxed);
        let slow = slow_ns();
        if total < slow {
            return;
        }
        outer[2].fetch_add(1, Ordering::Relaxed);
        outer[3].fetch_max(total, Ordering::Relaxed);
        if LOGGED.fetch_add(1, Ordering::Relaxed) >= LOG_LIMIT {
            return;
        }
        let mut parts: Vec<(usize, u64)> = (0..SLOTS).filter(|&i| c.ns[i] >= 200_000).map(|i| (i, c.ns[i])).collect();
        parts.sort_by_key(|p| std::cmp::Reverse(p.1));
        let parts: Vec<String> = parts
            .iter()
            .map(|&(i, ns)| format!("{} {:.2} ({}x)", NAMES[i], ns as f64 / 1e6, c.entries[i]))
            .collect();
        let thread = std::thread::current();
        tracing::info!(
            "submit: a call of {} took {:.1} ms on thread {:?}{}; where it went (ms, entries): {}",
            NAMES[c.first],
            total as f64 / 1e6,
            thread.name().unwrap_or("?"),
            if c.title { " (makes the title's ExecuteCommandLists)" } else { "" },
            parts.join(", ")
        );
    }

    /// Behind the frame line (`LARP_CARD_TIMES`): where the layer's time went
    /// this window, then the window starts over.
    pub(super) fn report(frames: f64) {
        if frames <= 0.0 {
            return;
        }
        let mut lines = Vec::new();
        for (class, label, top) in [(1usize, "threads that make the title's ExecuteCommandLists", 16usize), (0, "other threads", 8)] {
            let mut rows: Vec<(usize, f64, f64)> = (0..SLOTS)
                .map(|i| {
                    (
                        i,
                        SUMS.ns[class][i].swap(0, Ordering::Relaxed) as f64 / 1e6 / frames,
                        SUMS.entries[class][i].swap(0, Ordering::Relaxed) as f64 / frames,
                    )
                })
                .filter(|r| r.1 >= 0.005)
                .collect();
            rows.sort_by(|a, b| b.1.total_cmp(&a.1));
            let rows: Vec<String> = rows.iter().take(top).map(|r| format!("{} {:.2} ({:.1})", NAMES[r.0], r.1, r.2)).collect();
            let outer = &SUMS.outer[class];
            let calls = outer[0].swap(0, Ordering::Relaxed);
            let ns = outer[1].swap(0, Ordering::Relaxed);
            let slow = outer[2].swap(0, Ordering::Relaxed);
            let longest = outer[3].swap(0, Ordering::Relaxed);
            lines.push(format!(
                "{label}: outermost calls {:.1} a frame, {:.2} ms a frame in them, {slow} over the limit, the longest {:.1} ms; each place's own time as ms a frame (entries a frame): {}",
                calls as f64 / frames,
                ns as f64 / 1e6 / frames,
                longest as f64 / 1e6,
                rows.join(", ")
            ));
        }
        tracing::info!("submit: where the layer's time goes (LARP_CARD_TIMES), per frame over {frames:.0} frames: {}", lines.join(" | "));
    }
}

/// Behind the frame line with `LARP_CARD_TIMES`: [`clock`]'s sums.
pub(crate) fn report(frames: f64) {
    if clock::on() {
        clock::report(frames);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Each place gets the time it ran on its own; what is entered inside
    /// one is not counted in it.
    #[test]
    fn places_get_their_own_time() {
        let ms = |slot: usize| clock::class_ns(1, slot) as f64 / 1e6;
        let before = [Place::Queue as usize, Place::Lock as usize, Place::Plan as usize].map(|s| ms(s));
        clock::enter(Place::Queue as usize);
        std::thread::sleep(Duration::from_millis(20));
        clock::enter(Place::Lock as usize);
        std::thread::sleep(Duration::from_millis(30));
        clock::to(Place::Plan as usize);
        std::thread::sleep(Duration::from_millis(10));
        clock::leave();
        std::thread::sleep(Duration::from_millis(5));
        clock::leave();
        let got = [Place::Queue as usize, Place::Lock as usize, Place::Plan as usize].map(|s| ms(s));
        let d: Vec<f64> = got.iter().zip(before).map(|(a, b)| a - b).collect();
        assert!((25.0..45.0).contains(&d[0]), "queue {d:?}");
        assert!((30.0..50.0).contains(&d[1]), "lock {d:?}");
        assert!((10.0..30.0).contains(&d[2]), "plan {d:?}");
    }
}
