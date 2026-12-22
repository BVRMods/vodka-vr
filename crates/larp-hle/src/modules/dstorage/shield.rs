//! Each primary has 30 ms of processor time at +2 in a rolling 100 ms.
//! A 60 ms wall limit backs up the coarse thread clock. Check before
//! each unpack and landing. A single step can overrun, charged in full.
//! File reads, recovery and scheduler locks are outside these scopes.

use super::{Destination, Job, set_worker_priority};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, GetThreadTimes, OpenThread, SetThreadPriority,
    THREAD_SET_INFORMATION, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
};

const CPU_LIMIT: Duration = Duration::from_millis(30);
const WALL_LIMIT: Duration = Duration::from_millis(60);
const WINDOW: Duration = Duration::from_millis(100);

pub(super) fn eligible(burst: bool, reader: usize, job: &Job) -> bool {
    !burst && reader < 2 && (job.class >= 2 || job.aged || matches!(job.into, Some(Destination::Buffer(_))))
}

#[derive(Default)]
struct Budget {
    cpu: Duration,
    wall: Duration,
    charges: VecDeque<(Instant, Duration, Duration)>,
}

impl Budget {
    fn available(&mut self, now: Instant) -> bool {
        while let Some(&(end, cpu, wall)) = self.charges.front() {
            if now - end < WINDOW { break; }
            self.charges.pop_front();
            self.cpu -= cpu;
            self.wall -= wall;
        }
        self.cpu < CPU_LIMIT && self.wall < WALL_LIMIT
    }

    fn charge(&mut self, end: Instant, cpu: Duration, wall: Duration) {
        // Keep the whole step until its end leaves the window.
        self.cpu += cpu;
        self.wall += wall;
        self.charges.push_back((end, cpu, wall));
    }
}

thread_local! {
    static BUDGET: RefCell<Budget> = RefCell::new(Budget::default());
}

// Windows reports kernel and user time in 100 ns units. Do not convert
// cycle counts to seconds using a frequency that changes with boost.
fn processor_time() -> Option<Duration> {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own thread and four writable FILETIMEs.
    let ok = unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user) };
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    (ok != 0).then(|| Duration::from_nanos((ticks(kernel) + ticks(user)) * 100))
}

fn restore() {
    if set_worker_priority(THREAD_PRIORITY_NORMAL, false) { return; }
    // SAFETY: retry with an independent handle to this reader only.
    unsafe {
        let thread = OpenThread(THREAD_SET_INFORMATION, 0, GetCurrentThreadId());
        if thread.is_null() || SetThreadPriority(thread, THREAD_PRIORITY_NORMAL) == 0 {
            tracing::error!("dstorage: reader priority restoration failed on both handles");
        }
        if !thread.is_null() { CloseHandle(thread); }
    }
}

pub(super) struct Guard {
    high: Option<(Instant, Option<Duration>)>,
    raised: bool,
    refused: bool,
    // Restoration and accounting must run on this same worker.
    _local: std::marker::PhantomData<*mut ()>,
}

pub(super) fn raise() -> Guard {
    let now = Instant::now();
    let available = BUDGET.with_borrow_mut(|budget| budget.available(now));
    let high = if available && set_worker_priority(THREAD_PRIORITY_HIGHEST, false) {
        Some((now, processor_time()))
    } else {
        None
    };
    Guard {
        high,
        refused: !available,
        raised: high.is_some() || set_worker_priority(THREAD_PRIORITY_ABOVE_NORMAL, false),
        _local: std::marker::PhantomData,
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.raised { restore(); }
        if let Some((start, before)) = self.high {
            let end = Instant::now();
            let wall = end - start;
            let cpu = before.zip(processor_time()).and_then(|(a, b)| b.checked_sub(a)).unwrap_or(wall);
            let expired = BUDGET.with_borrow_mut(|budget| {
                budget.charge(end, cpu, wall);
                budget.cpu >= CPU_LIMIT || budget.wall >= WALL_LIMIT
            });
            super::score::shield(Some((cpu, wall, expired)));
        } else if self.refused {
            super::score::shield(None);
        }
    }
}

#[inline]
pub(super) fn during<T>(enabled: bool, task: impl FnOnce() -> T) -> T {
    let _guard = enabled.then(raise);
    task()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shield_restores_normal_on_an_error_and_unwind() {
        std::thread::spawn(|| {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
            assert!(set_worker_priority(THREAD_PRIORITY_NORMAL, false));
            // SAFETY: the pseudo-handle denotes the isolated test thread.
            let priority = || unsafe { GetThreadPriority(GetCurrentThread()) };
            let fail = || -> Result<(), ()> {
                let _guard = raise();
                assert!(priority() >= THREAD_PRIORITY_ABOVE_NORMAL);
                Err(())
            };
            assert_eq!(fail(), Err(()));
            assert_eq!(priority(), THREAD_PRIORITY_NORMAL);
            let unwind = std::panic::catch_unwind(|| {
                let _guard = raise();
                panic!("exercise cleanup");
            });
            assert!(unwind.is_err());
            assert_eq!(priority(), THREAD_PRIORITY_NORMAL);
            BUDGET.with_borrow_mut(|b| b.charge(Instant::now(), CPU_LIMIT, CPU_LIMIT));
            assert_eq!(during(true, priority), THREAD_PRIORITY_ABOVE_NORMAL);
            assert_eq!(during(false, priority), THREAD_PRIORITY_NORMAL);
        }).join().unwrap();
    }

    #[test]
    fn processor_budget_excludes_waits_but_retains_overruns_for_a_full_window() {
        let mut b = Budget::default();
        let at = Instant::now();
        let ms = Duration::from_millis;
        b.charge(at + ms(40), ms(5), ms(40));
        assert!(b.available(at + ms(80)));
        b.charge(at + ms(100), ms(26), ms(26));
        assert!(!b.available(at + ms(110)));
        assert!(b.available(at + ms(140)));
        assert_eq!(b.cpu, ms(26));
        assert!(b.available(at + ms(200)));
        assert_eq!(b.cpu, Duration::ZERO);
    }

    #[test]
    fn cpu_and_wall_can_each_exhaust_the_allowance_before_landing() {
        let now = Instant::now();
        for (cpu, wall) in [(CPU_LIMIT, CPU_LIMIT), (Duration::ZERO, WALL_LIMIT)] {
            let mut b = Budget::default();
            b.charge(now, cpu, wall);
            assert!(!b.available(now));
            assert!(b.available(now + WINDOW));
        }
    }
}
