use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};

use super::{FlightReport, HostList};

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

fn bound() -> Option<Duration> {
    static SECONDS: OnceLock<u64> = OnceLock::new();
    let seconds = *SECONDS.get_or_init(|| {
        std::env::var("LARP_CARD_WAIT_BOUND_S")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(30)
    });
    (seconds != 0).then(|| Duration::from_secs(seconds))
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
fn report(awaited: Awaited, elapsed: Duration, own: &[&HostList]) {
    let Some(host) = super::host() else { return };
    let [graphics, compute] = &host.fences;
    // SAFETY: plain queries of our fences.
    let reached = [graphics, compute, &host.copy_fence].map(|f| unsafe { f.GetCompletedValue() });
    let [graphics, compute] = &host.signalled;
    let sent = [graphics, compute, &host.copy_sent].map(|v| v.load(Relaxed));
    let waited = super::try_snapshot(&host.waited, |w| *w);
    tracing::warn!(
        "{}",
        describe(awaited, elapsed.as_secs(), reached, sent, waited)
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
    s: u64,
    reached: [u64; 3],
    sent: [u64; 3],
    waited: Option<[u64; 2]>,
) -> String {
    use std::fmt::Write;
    let queue = crate::queues::name(awaited.queue);
    let mut text = format!(
        "card wait: {} not finished after {s} s; it waits for the {queue} queue",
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

/// Waits in one-second slices so removal and a stuck GPU are recognized
/// before the title's own watchdog times out. `own`: the lists waited for,
/// where the caller has them (else the line of flights does).
pub(super) fn wait(event: HANDLE, awaited: Awaited, own: &[&HostList], on_slow: impl FnOnce()) {
    let what = awaited.what;
    let mut said = 0;
    let mode = mode();
    let start = Instant::now();
    let bound = bound();
    let mut on_slow = Some(on_slow);
    loop {
        let slice = if mode == Mode::Watchdog {
            1000
        } else {
            INFINITE
        };
        // SAFETY: the caller owns this event for the duration of the wait.
        let result = unsafe { WaitForSingleObject(event, slice) };
        if result == WAIT_OBJECT_0 {
            let elapsed = start.elapsed();
            if elapsed >= Duration::from_secs(1) {
                tracing::warn!(what, ms = elapsed.as_millis() as u64, "card wait ended");
            }
            return;
        }
        if result != WAIT_TIMEOUT {
            super::fail(format_args!(
                "card wait for {what} failed ({:#x})",
                result.0
            ));
        }
        if let Some(host) = super::host() {
            super::fail_if_removed(host, own, || {
                format!("host GPU device removed while waiting for {what}")
            });
        }
        let elapsed = start.elapsed();
        let ends = bound.is_some_and(|bound| elapsed >= bound);
        let due = reports_due(elapsed.as_secs());
        if due > said || ends {
            said = due;
            report(awaited, elapsed, own);
        }
        if ends {
            let context = format!(
                "card wait for {what} exceeded LARP_CARD_WAIT_BOUND_S after {} s, submissions started {}, finished {}",
                elapsed.as_secs(),
                super::started(),
                super::finished(),
            );
            crate::stall::say(&context);
            match super::host() {
                Some(host) => super::fail_in_flight(super::ending::claim(&context), host, context, None, own),
                None => super::fail(format_args!("{context}")),
            }
        }
        if elapsed >= Duration::from_secs(5)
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

    #[test]
    fn the_line_has_each_queue_reached_and_wanted() {
        let relay = Awaited {
            what: "the relay",
            queue: COMPUTE,
            value: Some(88),
        };
        let text = describe(relay, 20, [120, 87, 9], [124, 90, 9], Some([88, 121]));
        for part in [
            "card wait: the relay not finished after 20 s; it waits for the compute queue to reach 88;",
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
