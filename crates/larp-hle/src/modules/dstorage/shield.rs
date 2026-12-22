//! Two primary readers, each allowed 30 ms at +2 in a rolling 100 ms.
//! Charge wall time (including I/O and preemption) as a conservative upper
//! bound on CPU. A one-shot timer covers a single long decode or landing.
//! Neither the timer nor the ledger ever accesses the scheduler.

use super::{Destination, Job, set_worker_priority};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::Threading::{
    CloseThreadpoolTimer, CreateThreadpoolTimer, GetCurrentThreadId, OpenThread,
    PTP_CALLBACK_INSTANCE, PTP_TIMER, SetThreadPriority, SetThreadpoolTimer, THREAD_SET_INFORMATION,
    THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
    WaitForThreadpoolTimerCallbacks,
};

const LIMIT: Duration = Duration::from_millis(30);
const WINDOW: Duration = Duration::from_millis(100);

pub(super) fn eligible(burst: bool, reader: usize, job: &Job) -> bool {
    !burst && reader < 2 && (job.class >= 2 || job.aged || matches!(job.into, Some(Destination::Buffer(_))))
}

#[derive(Default)]
struct Budget {
    spent: Duration,
    charges: VecDeque<(Instant, Duration)>,
}

impl Budget {
    fn remaining(&mut self, now: Instant) -> Duration {
        while let Some(&(end, cost)) = self.charges.front() {
            if now - end < WINDOW { break; }
            self.charges.pop_front();
            self.spent -= cost;
        }
        LIMIT.saturating_sub(self.spent)
    }

    fn charge(&mut self, start: Instant, end: Instant) {
        // Keep the full charge until the last instant leaves the window.
        let cost = end - start;
        self.spent += cost;
        self.charges.push_back((end, cost));
    }
}

struct Target {
    thread: HANDLE,
    armed: Mutex<bool>,
}

unsafe extern "system" fn expire(_: PTP_CALLBACK_INSTANCE, context: *mut c_void, _: PTP_TIMER) {
    // SAFETY: a stable Box until disarm drains the callback. The handle
    // denotes the worker, never the thread executing this callback.
    let target = unsafe { &*context.cast::<Target>() };
    let armed = target.armed.lock().unwrap_or_else(|e| e.into_inner());
    if *armed {
        // SAFETY: the worker closes its handle only after draining callbacks.
        unsafe { SetThreadPriority(target.thread, THREAD_PRIORITY_ABOVE_NORMAL) };
    }
}

struct Timer {
    target: Box<Target>,
    timer: PTP_TIMER,
}

impl Timer {
    fn new() -> Option<Self> {
        // SAFETY: open our own thread with only the right to set priority.
        let thread = unsafe { OpenThread(THREAD_SET_INFORMATION, 0, GetCurrentThreadId()) };
        if thread.is_null() { return None; }
        let target = Box::new(Target { thread, armed: Mutex::new(false) });
        // SAFETY: the allocation outlives the timer and all callbacks.
        let timer = unsafe { CreateThreadpoolTimer(Some(expire), (&raw const *target).cast_mut().cast(), std::ptr::null()) };
        if timer == 0 {
            // SAFETY: no callback can have been scheduled.
            unsafe { CloseHandle(thread) };
            return None;
        }
        Some(Self { target, timer })
    }

    fn arm(&self, left: Duration) {
        *self.target.armed.lock().unwrap_or_else(|e| e.into_inner()) = true;
        let due = -(left.as_nanos().div_ceil(100) as i64);
        let time = FILETIME { dwLowDateTime: due as u32, dwHighDateTime: (due >> 32) as u32 };
        // SAFETY: relative one-shot deadline in negative 100 ns ticks.
        unsafe { SetThreadpoolTimer(self.timer, &time, 0, 0) };
    }

    fn restore(&self) {
        if !set_worker_priority(THREAD_PRIORITY_NORMAL, false) {
            // SAFETY: independent open of this reader, valid until drop.
            if unsafe { SetThreadPriority(self.target.thread, THREAD_PRIORITY_NORMAL) } == 0 {
                tracing::error!("dstorage: reader priority restoration failed on both handles");
            }
        }
    }

    fn disarm(&self) {
        // Serialize with a callback already demoting us. No callback may
        // reinstate +1 after we return to base, even across a retry sleep.
        *self.target.armed.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.restore();
        // SAFETY: cancel then drain before reuse or freeing the target.
        unsafe {
            SetThreadpoolTimer(self.timer, std::ptr::null(), 0, 0);
            WaitForThreadpoolTimerCallbacks(self.timer, 1);
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // Final backstop for teardown during a failed raise.
        if *self.target.armed.lock().unwrap_or_else(|e| e.into_inner()) {
            self.disarm();
        }
        // SAFETY: disarmed, all callbacks complete, both handles owned.
        unsafe {
            CloseThreadpoolTimer(self.timer);
            CloseHandle(self.target.thread);
        }
    }
}

struct Reader {
    budget: Budget,
    timer: Option<Timer>,
    started: Option<Instant>,
    active: bool,
}

impl Reader {
    fn raise(&mut self) {
        let Some(timer) = &self.timer else { return };
        let now = Instant::now();
        let left = self.budget.remaining(now);
        if left >= Duration::from_micros(100)
            && set_worker_priority(THREAD_PRIORITY_HIGHEST, false)
        {
            self.started = Some(now);
            timer.arm(left);
            self.active = true;
        } else {
            self.active = set_worker_priority(THREAD_PRIORITY_ABOVE_NORMAL, false);
        }
    }

    fn lower(&mut self) -> bool {
        if !std::mem::take(&mut self.active) { return false; }
        if let Some(start) = self.started.take() {
            self.timer.as_ref().unwrap().disarm();
            self.budget.charge(start, Instant::now());
        } else {
            self.timer.as_ref().unwrap().restore();
        }
        true
    }
}

thread_local! {
    static READER: RefCell<Reader> = RefCell::new(Reader {
        budget: Budget::default(), timer: Timer::new(), started: None, active: false,
    });
}

pub(super) struct Guard(std::marker::PhantomData<*mut ()>);

pub(super) fn raise() -> Guard {
    READER.with_borrow_mut(Reader::raise);
    Guard(std::marker::PhantomData)
}

impl Drop for Guard {
    fn drop(&mut self) {
        READER.with_borrow_mut(Reader::lower);
    }
}

pub(super) fn retry_wait(delay: Duration) {
    let resume = super::scheduling().shield && READER.with_borrow_mut(Reader::lower);
    std::thread::sleep(delay);
    if resume { READER.with_borrow_mut(Reader::raise); }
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
        }).join().unwrap();
    }

    #[test]
    fn sliding_budget_charges_overruns_and_never_resets_at_a_clock_boundary() {
        let mut b = Budget::default();
        let at = Instant::now();
        let ms = Duration::from_millis;
        b.charge(at, at + ms(20));
        assert_eq!(b.remaining(at + ms(80)), ms(10));
        b.charge(at + ms(90), at + ms(102));
        assert_eq!(b.remaining(at + ms(115)), Duration::ZERO);
        assert_eq!(b.remaining(at + ms(120)), ms(18));
        assert_eq!(b.remaining(at + ms(202)), LIMIT);
    }
}
