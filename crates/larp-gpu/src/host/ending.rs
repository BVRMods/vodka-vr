//! The one thread that ends the run on a host GPU failure.
//!
//! A removed device fails many threads within moments. The first one here
//! writes the report ([`claim`]); any other stays here, with what it holds,
//! until the process ends. So no thread ends the run while another still
//! collects, and each list in the report stays alive.
//!
//! The report can stand: in a driver, at a log nobody reads, at a lock of a
//! thread that stays here. A thread started with the device ([`prepare`])
//! ends the process if it takes too long, and does nothing else: no log, no
//! lock, no clean-up. What failed is in the crash log by then ([`claim`]
//! writes it first).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::Thread;
use std::time::Duration;

/// What a report may take: the driver's data, the log and the crash log.
const REPORT: Duration = Duration::from_secs(10);

#[derive(PartialEq, Debug)]
enum Turn {
    First,
    /// The thread that reports failed again in its report.
    Again,
    Later,
}

/// The thread that reports (0: none yet). It never changes again.
struct Owner(AtomicU32);

impl Owner {
    fn turn(&self, thread: u32) -> Turn {
        match self.0.compare_exchange(0, thread, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Turn::First,
            Err(owner) if owner == thread => Turn::Again,
            Err(_) => Turn::Later,
        }
    }
}

/// Held by the only thread that ends the run.
pub(super) struct Claim {
    /// The end is certain even if the report stands: a call may be made that
    /// is known to do so.
    pub(super) bounded: bool,
    /// What the crash log has of it.
    pub(super) saved: String,
}

/// Makes this thread the one that reports `what`, before anything more is
/// asked of the driver, or keeps it here until the process ends.
#[cold]
pub(super) fn claim(what: &str) -> Claim {
    static OWNER: Owner = Owner(AtomicU32::new(0));
    match OWNER.turn(super::thread_id()) {
        Turn::First => {}
        Turn::Again => terminate(),
        Turn::Later => loop {
            std::thread::sleep(Duration::from_secs(60));
        },
    }
    let bounded = prepare();
    ARMED.store(true, Ordering::Release);
    if let Some(Some(thread)) = DEADLINE.get() {
        thread.unpark();
    }
    super::HOST_FAILING.store(true, Ordering::Release);
    super::save_failure(what);
    Claim { bounded, saved: what.to_owned() }
}

static ARMED: AtomicBool = AtomicBool::new(false);
static DEADLINE: OnceLock<Option<Thread>> = OnceLock::new();

/// Starts the thread that bounds a report, once; whether it is there. Done
/// with the device: a driver that stands may hold what a new thread needs to
/// begin.
pub(super) fn prepare() -> bool {
    DEADLINE
        .get_or_init(|| {
            let mut limit = REPORT;
            if super::vkd3d_reports_faults().is_some() {
                limit += super::VKD3D_REPORT;
            }
            // (`crate::aftermath::wait_dump`, at its longest.)
            if cfg!(feature = "aftermath") {
                limit += Duration::from_secs(30);
            }
            std::thread::Builder::new()
                .name("larp-gpu-end".into())
                .stack_size(64 << 10)
                .spawn(move || end_after(&ARMED, limit, || terminate()))
                .map(|thread| thread.thread().clone())
                .ok()
        })
        .is_some()
}

fn end_after(armed: &AtomicBool, limit: Duration, end: impl FnOnce()) {
    while !armed.load(Ordering::Acquire) {
        std::thread::park();
    }
    std::thread::sleep(limit);
    end();
}

/// Ends the process at once, as [`super::ON_FAILURE`] does after its report.
fn terminate() -> ! {
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
    use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    // SAFETY: ends our own process.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), DXGI_ERROR_DEVICE_REMOVED.0 as u32) };
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    #[test]
    fn one_thread_reports_and_it_never_waits_for_itself() {
        let owner = Owner(AtomicU32::new(0));
        assert_eq!(owner.turn(7), Turn::First);
        assert_eq!(owner.turn(8), Turn::Later);
        assert_eq!(owner.turn(7), Turn::Again);
        assert_eq!(owner.turn(9), Turn::Later);
        // At the same moment too.
        let owner = Owner(AtomicU32::new(0));
        let first = std::thread::scope(|s| {
            let turns: Vec<_> = (1..=16).map(|id| s.spawn({ let owner = &owner; move || owner.turn(id) })).collect();
            turns.into_iter().map(|t| t.join().unwrap()).filter(|t| *t == Turn::First).count()
        });
        assert_eq!(first, 1);
    }

    #[test]
    fn the_end_comes_in_time_whatever_the_report_does_and_never_unasked() {
        static ON: AtomicBool = AtomicBool::new(false);
        let (send, ended) = mpsc::channel();
        let limit = Duration::from_millis(50);
        let thread = std::thread::spawn(move || end_after(&ON, limit, || send.send(Instant::now()).unwrap()));
        // Woken without a failure: goes on waiting.
        thread.thread().unpark();
        assert!(ended.recv_timeout(Duration::from_millis(150)).is_err());
        let armed = Instant::now();
        ON.store(true, Ordering::Release);
        thread.thread().unpark();
        // Nothing here lets it go: it ends by itself.
        assert!(ended.recv_timeout(Duration::from_secs(5)).unwrap() - armed >= limit);
        thread.join().unwrap();
    }
}
