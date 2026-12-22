use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};

use super::{FlightReport, Host, HostList};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Report,
    Watchdog,
}

pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(
        || match std::env::var("LARP_CARD_WAIT").as_deref().map(str::trim) {
            Ok("0" | "off") => Mode::Off,
            Ok("report") => Mode::Report,
            _ => Mode::Watchdog,
        },
    )
}

/// The seconds a wait may stand (`LARP_CARD_WAIT_BOUND_S`, 30; 0: no end).
fn bound() -> Option<u64> {
    static SECONDS: OnceLock<u64> = OnceLock::new();
    let seconds = *SECONDS.get_or_init(|| {
        std::env::var("LARP_CARD_WAIT_BOUND_S")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(30)
    });
    (seconds != 0).then_some(seconds)
}

/// What a wait for the card waits for.
#[derive(Clone, Copy)]
pub(super) struct Awaited {
    pub(super) what: &'static str,
    /// The host queue the work is on.
    pub(super) queue: usize,
    /// The value of that queue's fence; `None`: a fence of the wait's own.
    pub(super) value: Option<u64>,
}

impl Awaited {
    /// Work of the layer's on the graphics queue, with a fence of its own.
    pub(super) const fn own_fence(what: &'static str) -> Self {
        Self {
            what,
            queue: crate::queues::GRAPHICS,
            value: None,
        }
    }
}

/// How many of the reports of a wait (at 5, 20 and 30 s) are due after `s`.
fn reports_due(s: u64) -> usize {
    [5, 20, 30].iter().filter(|&&at| s >= at).count()
}

/// Where a wait that does not end stands: what each queue's fence has
/// reached of what was sent, what each host queue was last told to wait for
/// on the other, and the pipelines of the oldest unfinished submission of
/// each. Two queues that stand behind each other and a shader that does not
/// end look the same without it. A thread that stands may hold any lock:
/// they are only tried, and what is locked is said to be.
fn report(host: &Host, awaited: Awaited, id: u64, s: u64, own: &[&HostList]) {
    let [graphics, compute] = &host.fences;
    // SAFETY: plain queries of our fences.
    let reached = [graphics, compute, &host.copy_fence].map(|f| unsafe { f.GetCompletedValue() });
    let [graphics, compute] = &host.signalled;
    let sent = [graphics, compute, &host.copy_sent].map(|v| v.load(Relaxed));
    let waited = super::try_snapshot(&host.waited, |w| *w);
    tracing::warn!(
        "{}",
        describe(awaited, id, s, reached, sent, waited)
    );
    if !own.is_empty() {
        for (n, list) in own.iter().take(LISTS).enumerate() {
            let pipelines = names(list.record.try_pipelines().as_deref());
            tracing::warn!(
                "card wait: the submission waited for, list {} of {}: pipelines {pipelines}",
                n + 1,
                own.len()
            );
        }
        return;
    }
    let Some(flights) = super::line_snapshot(0) else {
        tracing::warn!(
            "card wait: the unfinished submissions cannot be read (another thread holds their line)"
        );
        return;
    };
    let oldest = oldest_unfinished(&flights, [reached[0], reached[1]]);
    if oldest.is_empty() {
        tracing::warn!("card wait: no unfinished submission in the line");
    }
    for f in oldest {
        for list in f.lists.iter().take(LISTS) {
            tracing::warn!(
                "card wait: oldest unfinished on the {} queue: submission {} (fence {}), list {} of {}: pipelines {}",
                crate::queues::name(f.queue),
                f.number,
                f.fence,
                list.order + 1,
                f.total,
                names(list.pipelines.as_deref()),
            );
        }
    }
}

/// Lists of a submission, and pipelines of a list, named at most.
const LISTS: usize = 16;
const NAMES: usize = 48;

fn names(pipelines: Option<&[Arc<str>]>) -> String {
    let Some(all) = pipelines else {
        return "unavailable (locked)".into();
    };
    let mut text = all[..all.len().min(NAMES)].join(", ");
    if all.len() > NAMES {
        text.push_str(&format!(" and {} more", all.len() - NAMES));
    }
    if text.is_empty() { "none".into() } else { text }
}

/// The first flight of each host queue that its fence has not reached.
fn oldest_unfinished(flights: &[FlightReport], reached: [u64; 2]) -> Vec<&FlightReport> {
    (0..2)
        .filter_map(|queue| {
            flights
                .iter()
                .find(|f| f.queue == queue && f.fence > reached[queue])
        })
        .collect()
}

fn describe(
    awaited: Awaited,
    id: u64,
    s: u64,
    reached: [u64; 3],
    sent: [u64; 3],
    waited: Option<[u64; 2]>,
) -> String {
    use std::fmt::Write;
    let queue = crate::queues::name(awaited.queue);
    let mut text = format!(
        "card wait {id}: {} not finished after {s} s; it waits for the {queue} queue",
        awaited.what
    );
    match awaited.value {
        Some(value) => _ = write!(text, " to reach {value}"),
        None => text.push_str(" (a fence of its own)"),
    }
    for (name, (reached, sent)) in ["graphics", "compute", "copy"]
        .iter()
        .zip(reached.into_iter().zip(sent))
    {
        match reached {
            u64::MAX => _ = write!(text, "; {name} queue removed, {sent} wanted"),
            _ => _ = write!(text, "; {name} queue reached {reached} of {sent} wanted"),
        }
    }
    match waited {
        Some([graphics, compute]) => {
            _ = write!(
                text,
                "; last cross-queue waits: graphics for compute {graphics}, compute for graphics {compute}"
            );
        }
        None => text.push_str("; last cross-queue waits: cannot be read (locked)"),
    }
    _ = write!(
        text,
        "; submissions started {}, finished {}",
        super::started(),
        super::finished()
    );
    text
}

/// What a wait does after a slice that did not end it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Next {
    Wait,
    /// The bound is reached: say so, then look once more without waiting.
    LastLook,
    End,
}

/// The time a wait has stood, counted in slices waited in full: a PC that
/// slept or a process that was stopped does not use it up.
#[derive(Default)]
struct Stood {
    /// Slices in all, and those since a host queue last finished something.
    all: u64,
    still: u64,
    reached: Option<[u64; 2]>,
    last_look: bool,
}

impl Stood {
    /// A slice of a second that took longer than this was not only waited.
    const GAP: Duration = Duration::from_secs(3);

    fn slice(&mut self, took: Duration, reached: [u64; 2], bound: Option<u64>) -> Next {
        let looked = std::mem::take(&mut self.last_look);
        let moved = self.reached.replace(reached).is_some_and(|before| before != reached);
        if moved || took >= Self::GAP {
            self.still = 0;
            return Next::Wait;
        }
        if looked {
            return Next::End;
        }
        self.all += 1;
        self.still += 1;
        self.last_look = bound.is_some_and(|bound| self.still >= bound);
        if self.last_look { Next::LastLook } else { Next::Wait }
    }
}

/// Waits in one-second slices so removal and a stuck GPU are recognized
/// before the title's own watchdog times out. `own`: the lists waited for,
/// where the caller has them (else the line of flights does).
///
/// The run ends here only after [`bound`] seconds in which neither host queue
/// finished anything, and only if a last look, after everything that is said
/// about it, still finds the wait unfinished.
pub(super) fn wait(event: HANDLE, awaited: Awaited, own: &[&HostList], on_slow: impl FnOnce()) {
    // Tells the launcher which wait has ended (0: this one was not said).
    static SAID: AtomicU64 = AtomicU64::new(0);
    let what = awaited.what;
    let (mut id, mut said) = (0, 0);
    let mode = mode();
    let start = Instant::now();
    let bound = bound();
    let mut on_slow = Some(on_slow);
    let mut stood = Stood::default();
    loop {
        let slice = match mode {
            Mode::Watchdog if stood.last_look => 0,
            Mode::Watchdog => 1000,
            _ => INFINITE,
        };
        let began = Instant::now();
        // SAFETY: the caller owns this event for the duration of the wait.
        let result = unsafe { WaitForSingleObject(event, slice) };
        let took = began.elapsed();
        if result == WAIT_OBJECT_0 {
            let elapsed = start.elapsed();
            if elapsed >= Duration::from_secs(1) {
                tracing::warn!(what, wait = id, ms = elapsed.as_millis() as u64, "card wait ended");
            }
            return;
        }
        if result != WAIT_TIMEOUT {
            super::fail(format_args!(
                "card wait for {what} failed ({:#x})",
                result.0
            ));
        }
        let Some(host) = super::host() else { continue };
        super::fail_if_removed(host, own, || {
            format!("host GPU device removed while waiting for {what}")
        });
        // SAFETY: plain queries of our fences.
        let reached = host.fences.each_ref().map(|f| unsafe { f.GetCompletedValue() });
        let next = stood.slice(took, reached, bound);
        let context = || {
            format!(
                "card wait for {what} exceeded LARP_CARD_WAIT_BOUND_S after {} s, submissions started {}, finished {}",
                stood.all,
                super::started(),
                super::finished(),
            )
        };
        if next == Next::End {
            let context = context();
            super::fail_in_flight(super::ending::claim(&context), host, context, None, own);
        }
        let due = reports_due(stood.all);
        if due > said || next == Next::LastLook {
            said = due;
            if id == 0 {
                id = SAID.fetch_add(1, Relaxed) + 1;
            }
            report(host, awaited, id, stood.all, own);
        }
        if next == Next::LastLook {
            crate::stall::say(&context());
        }
        if stood.all >= 5
            && let Some(on_slow) = on_slow.take()
        {
            on_slow();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queues::{COMPUTE, GRAPHICS};

    #[test]
    fn a_wait_is_said_at_5_20_and_30_s() {
        let mut said = 0;
        let mut at = Vec::new();
        for s in 0..=40 {
            if reports_due(s) > said {
                said = reports_due(s);
                at.push(s);
            }
        }
        assert_eq!(at, [5, 20, 30]);
    }

    const SECOND: Duration = Duration::from_millis(1005);

    /// Slices until something other than waiting on is asked for.
    fn stand(stood: &mut Stood, reached: [u64; 2]) -> (u64, Next) {
        (1..=100)
            .map(|n| (n, stood.slice(SECOND, reached, Some(30))))
            .find(|(_, next)| *next != Next::Wait)
            .unwrap()
    }

    #[test]
    fn a_wait_ends_the_run_only_after_a_last_look() {
        let mut stood = Stood::default();
        assert_eq!(stand(&mut stood, [7, 3]), (30, Next::LastLook));
        assert!(stood.last_look);
        assert_eq!(stood.slice(Duration::ZERO, [7, 3], Some(30)), Next::End);
        // The card finished something while the lines were written.
        let mut stood = Stood::default();
        stand(&mut stood, [7, 3]);
        assert_eq!(stood.slice(Duration::ZERO, [8, 3], Some(30)), Next::Wait);
        assert!(!stood.last_look);
        assert_eq!(stand(&mut stood, [8, 3]), (30, Next::LastLook));
        // No bound: waits for ever.
        let mut stood = Stood::default();
        assert!((0..100).all(|_| stood.slice(SECOND, [7, 3], None) == Next::Wait));
        assert_eq!(stood.all, 100);
    }

    #[test]
    fn sleep_and_progress_give_a_wait_its_whole_time_again() {
        for (took, reached) in [(Duration::from_secs(8 * 3600), [7, 3]), (SECOND, [7, 4])] {
            let mut stood = Stood::default();
            for _ in 0..29 {
                assert_eq!(stood.slice(SECOND, [7, 3], Some(30)), Next::Wait);
            }
            assert_eq!(stood.slice(took, reached, Some(30)), Next::Wait);
            assert_eq!(stand(&mut stood, reached), (30, Next::LastLook));
        }
        // Slept through the last look.
        let mut stood = Stood::default();
        stand(&mut stood, [7, 3]);
        assert_eq!(stood.slice(Duration::from_secs(60), [7, 3], Some(30)), Next::Wait);
        assert!(!stood.last_look);
    }

    #[test]
    fn the_line_has_each_queue_reached_and_wanted() {
        let relay = Awaited {
            what: "the relay",
            queue: COMPUTE,
            value: Some(88),
        };
        let text = describe(relay, 3, 20, [120, 87, 9], [124, 90, 9], Some([88, 121]));
        for part in [
            "card wait 3: the relay not finished after 20 s; it waits for the compute queue to reach 88;",
            "graphics queue reached 120 of 124 wanted",
            "compute queue reached 87 of 90 wanted",
            "copy queue reached 9 of 9 wanted",
            "graphics for compute 88, compute for graphics 121",
            "submissions started ",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        let text = describe(
            Awaited::own_fence("card copies fetched"),
            4,
            5,
            [u64::MAX, 1, 2],
            [3, 1, 2],
            None,
        );
        assert!(
            text.contains("the graphics queue (a fence of its own)"),
            "{text}"
        );
        assert!(text.contains("graphics queue removed, 3 wanted"), "{text}");
        assert!(text.contains("cannot be read (locked)"), "{text}");
    }

    #[test]
    fn the_oldest_unfinished_submission_of_each_queue_is_named() {
        let flight = |number, queue, fence| FlightReport {
            number,
            queue,
            fence,
            total: 0,
            lists: Vec::new(),
        };
        let line = [
            flight(1, GRAPHICS, 10),
            flight(2, COMPUTE, 5),
            flight(3, GRAPHICS, 11),
            flight(4, COMPUTE, 6),
        ];
        let numbers = |reached| {
            oldest_unfinished(&line, reached)
                .iter()
                .map(|f| f.number)
                .collect::<Vec<_>>()
        };
        assert_eq!(numbers([9, 4]), [1, 2]);
        assert_eq!(numbers([10, 5]), [3, 4]);
        assert_eq!(numbers([11, 5]), [4]);
        assert!(numbers([11, 6]).is_empty());
        assert!(numbers([u64::MAX, u64::MAX]).is_empty());
    }

    #[test]
    fn long_pipeline_lists_are_cut_and_locked_ones_are_said() {
        let all: Vec<Arc<str>> = (0..NAMES + 3).map(|i| i.to_string().into()).collect();
        assert!(names(Some(&all)).ends_with(" and 3 more"));
        assert_eq!(names(Some(&all[..2])), "0, 1");
        assert_eq!(names(Some(&[])), "none");
        assert_eq!(names(None), "unavailable (locked)");
    }
}
