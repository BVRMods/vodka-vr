//! The host's command allocators, shared by the lists a thread records one
//! after another in a frame.
//!
//! D3D12's rules: an allocator backs any number of lists, but only one of
//! them may be recording at a time; it may be reset only once the card
//! runs no list recorded from it; a list may be reset onto any allocator of
//! its type once it is closed, its earlier submission still running or
//! not. Its memory grows with what is recorded and is reused, not given
//! back, at its reset.
//!
//! Under Wine, vkd3d-proton retains command buffers across resets. RADV
//! can keep each buffer's peak allocation in VRAM. Over a long session,
//! heavy lists eventually grow every allocator in the pool. Release an
//! idle allocator after [`RETIRE_AFTER_WINE`] resets to return that memory,
//! at most once per frame. Native Windows keeps allocators indefinitely.
//! `LARP_ALLOCATOR_RESETS` overrides either default, with zero disabling
//! retirement.
//!
//! So an allocator is taken by a thread for the frame (`crate::queue`'s
//! presents) it is taken in, and every list that thread opens in that frame
//! records from it while no other list is recording from it (a second list
//! the thread has open at the same time takes a second allocator). Each
//! list opened on it holds a [`Lease`] until its recording is done with:
//! the list is opened again (its submission has finished by then), given
//! back once its flight has landed, or dropped. When the frame has moved on
//! and every lease is back, the allocator is reset and kept for the next
//! thread that needs one. The lists the card may still run hold their
//! leases, and only those: that is what keeps an allocator from being reset
//! under them, whichever thread recorded, submitted or landed them.
//!
//! A [`Carrier`] is an open list that several threads record into one after
//! another. D3D12 asks for one writer at a time, not for one thread, so it
//! owns its list and lease together and goes from thread to thread as a
//! value. Its allocator comes from the frame's allocators for carriers,
//! which belong to no thread: one that is parked or ends keeps none of them
//! from being reset.

use std::cell::RefCell;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

/// The kinds of allocator: direct lists, copy queue lists, and compute queue lists.
pub(crate) const DIRECT: usize = 0;
pub(crate) const COPY: usize = 1;
pub(crate) const COMPUTE: usize = 2;
const KINDS: [D3D12_COMMAND_LIST_TYPE; 3] = [
    D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_COMMAND_LIST_TYPE_COPY,
    D3D12_COMMAND_LIST_TYPE_COMPUTE,
];

/// One allocator and what it is used for.
struct Pooled {
    allocator: ID3D12CommandAllocator,
    kind: usize,
    /// Where it goes back to.
    home: &'static Home,
    /// An exclusive native recording. Check busy allocators without
    /// acquiring their lease-state locks.
    recording: AtomicBool,
    /// Its resets since it was made ([`retire_after`]).
    resets: AtomicU32,
    state: Mutex<State>,
}

// SAFETY: D3D12 allocators may be used from any thread; every use of this
// one (a list opened on it, its reset) is claimed under `state` first, so
// two threads never use it at once.
unsafe impl Send for Pooled {}
// SAFETY: as above.
unsafe impl Sync for Pooled {}

#[derive(Default)]
struct State {
    /// Leases out: lists recorded from it since its reset whose recording
    /// is not done with.
    leases: u32,
    /// In a thread's or the carriers' allocators for the frame ([`Taken`]):
    /// lists may still be opened on it.
    taken: bool,
    /// The last frame a list was opened on it, for the counts.
    frame: u64,
}

impl Drop for Pooled {
    fn drop(&mut self) {
        COUNTS[ALIVE].fetch_sub(1, Relaxed);
    }
}

/// What a list holds of the allocator it was opened on, until its recording
/// is done with: dropped, it gives the allocator back.
pub(crate) struct Lease {
    pooled: Arc<Pooled>,
    /// The list is recording (opened and not closed yet).
    recording: AtomicBool,
}

impl Lease {
    /// The list was closed: the allocator may take another list.
    pub(crate) fn closed(&self) {
        if self.recording.swap(false, Relaxed) {
            self.pooled.recording.store(false, Release);
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = lock(&self.pooled);
        if *self.recording.get_mut() {
            self.pooled.recording.store(false, Release);
        }
        state.leases -= 1;
        if state.leases == 0 && !state.taken {
            drop(state);
            free(self.pooled.clone());
        }
    }
}

fn lock(pooled: &Pooled) -> std::sync::MutexGuard<'_, State> {
    pooled.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// The allocators of one device.
struct Home {
    /// Reset, with no list recorded from them, by kind.
    free: Mutex<[Vec<Arc<Pooled>>; 3]>,
    /// The carriers' for the frame. Never held over an allocator's making or
    /// reset. A [`State`] may be locked under it, never the other way round.
    carriers: Mutex<Taken>,
}

impl Home {
    const fn new() -> Self {
        Home { free: Mutex::new([const { Vec::new() }; 3]), carriers: Mutex::new(Taken::at(0)) }
    }

    fn free(&self) -> MutexGuard<'_, [Vec<Arc<Pooled>>; 3]> {
        self.free.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The host device's.
static HOME: Home = Home::new();

/// About fifteen seconds for an allocator reset every frame at 40 FPS.
const RETIRE_AFTER_WINE: u32 = 600;

fn retirement_limit(asked: Option<&str>, wine: bool) -> u32 {
    asked.and_then(|s| s.trim().parse().ok()).unwrap_or(if wine { RETIRE_AFTER_WINE } else { 0 })
}

/// A zero limit disables retirement.
fn retire_after() -> u32 {
    static AFTER: OnceLock<u32> = OnceLock::new();
    *AFTER.get_or_init(|| {
        let asked = std::env::var("LARP_ALLOCATOR_RESETS").ok();
        let after = retirement_limit(asked.as_deref(), crate::host::on_wine());
        if after != 0 {
            tracing::info!(
                "command allocators: each is released after {after} resets, one a frame at most, so the host driver \
                 gives back the command buffers it keeps for it (LARP_ALLOCATOR_RESETS; 0 keeps them for good)"
            );
        }
        after
    })
}

/// The frame an allocator was last retired in: one a frame at most, so the
/// release of its command buffers is no hitch.
static RETIRED_AT: AtomicU64 = AtomicU64::new(u64::MAX);

fn claim_retirement(last: &AtomicU64, frame: u64) -> bool {
    // A delayed thread with an older frame must not reopen the current one.
    last.fetch_update(Relaxed, Relaxed, |prev| (prev == u64::MAX || prev < frame).then_some(frame)).is_ok()
}

/// Whether `pooled`, with no lease and no thread, is to be released now
/// rather than reset and kept.
fn retires(pooled: &Pooled) -> bool {
    let after = retire_after();
    if after == 0 {
        return false;
    }
    // Only free() can reach this allocator here. A due allocator that
    // misses this frame's slot stays due without growing the counter.
    let resets = pooled.resets.load(Relaxed);
    if resets < after {
        pooled.resets.store(resets + 1, Relaxed);
        return false;
    }
    claim_retirement(&RETIRED_AT, crate::queue::presented())
}

/// Resets an allocator no lease and no thread holds and keeps it for reuse,
/// or lets it go where it is due ([`retires`]).
/// (Nothing else can reach it: no thread takes it, no list is on it.)
fn free(pooled: Arc<Pooled>) {
    if retires(&pooled) {
        // Every list recorded from it has landed (no lease is out), which is
        // all D3D12 asks before an allocator's release. The last reference
        // goes with `pooled` here or with the lease that called.
        COUNTS[RETIRED].fetch_add(1, Relaxed);
        return;
    }
    // SAFETY: every list recorded from it since its reset gave its lease
    // back: none is recording, and none the card may still run.
    if let Err(e) = unsafe { pooled.allocator.Reset() } {
        crate::host::fail(format_args!("a command allocator did not reset ({e})"));
    }
    COUNTS[RESET].fetch_add(1, Relaxed);
    let kind = pooled.kind;
    let home = pooled.home;
    home.free()[kind].push(pooled);
}

/// The allocators of a thread, or of the carriers, for the frame, by kind.
struct Taken {
    frame: u64,
    by_kind: [Vec<Arc<Pooled>>; 3],
}

fn drain_preserving_capacity<T>(items: &mut Vec<T>, mut consume: impl FnMut(T)) {
    for item in items.drain(..) {
        consume(item);
    }
}

#[cfg(test)]
mod tests {
    use super::carrier::{Carrier, Landing, Recorded};
    use super::*;

    #[test]
    fn retirement_defaults_to_wine_and_respects_explicit_limits() {
        assert_eq!(retirement_limit(None, false), 0);
        assert_eq!(retirement_limit(None, true), 600);
        assert_eq!(retirement_limit(Some(" 0 "), true), 0);
        assert_eq!(retirement_limit(Some("12"), false), 12);
        assert_eq!(retirement_limit(Some("invalid"), true), 600);
    }

    #[test]
    fn retirement_allows_one_release_per_frame_even_with_late_callers() {
        let last = AtomicU64::new(u64::MAX);
        assert!(claim_retirement(&last, 0));
        assert!(!claim_retirement(&last, 0));
        assert!(claim_retirement(&last, 2));
        assert!(!claim_retirement(&last, 1));
        assert!(!claim_retirement(&last, 2));
        assert!(claim_retirement(&last, 3));
    }

    /// A device without hardware, a queue and its fence, and allocators of its
    /// own: the host device's pool is not touched.
    struct Bench {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        fence: ID3D12Fence,
        home: &'static Home,
    }

    impl Bench {
        fn new() -> Option<Self> {
            use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
            use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
            // SAFETY: plain creation of a standalone software device.
            let made = unsafe {
                CreateDXGIFactory1::<IDXGIFactory4>().and_then(|f| f.EnumWarpAdapter::<IDXGIAdapter>()).and_then(|adapter| {
                    let mut device: Option<ID3D12Device> = None;
                    D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
                    let device = device.unwrap();
                    Ok(Bench {
                        queue: device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?,
                        fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                        device,
                        home: Box::leak(Box::new(Home::new())),
                    })
                })
            };
            made.inspect_err(|e| eprintln!("no software device here, not tested: {e}")).ok()
        }

        fn list(&self) -> ID3D12GraphicsCommandList {
            closed_list(DIRECT, &self.device).unwrap()
        }

        fn claim(&self, frame: u64) -> Arc<Pooled> {
            // SAFETY: plain object creation.
            carriers_claim(self.home, frame, DIRECT, || unsafe { self.device.CreateCommandAllocator(KINDS[DIRECT]) }).unwrap()
        }

        fn open(&self, frame: u64) -> Carrier {
            Carrier::open_on(self.claim(frame), self.list()).unwrap()
        }

        fn send(&self, landing: &Landing, batch: Vec<Recorded>, value: u64) {
            landing.send(batch, |lists| {
                use windows::core::Interface;
                let lists: Vec<_> = lists.iter().map(|l| Some(l.cast::<ID3D12CommandList>().unwrap())).collect();
                // SAFETY: closed lists of this device, kept by `landing`.
                unsafe {
                    self.queue.ExecuteCommandLists(&lists);
                    self.queue.Signal(&self.fence, value).unwrap();
                }
                value
            });
        }

        fn completed(&self) -> u64 {
            // SAFETY: a plain query.
            unsafe { self.fence.GetCompletedValue() }
        }

        fn wait(&self, value: u64) {
            // SAFETY: no event: the call blocks until the value is reached.
            unsafe { self.fence.SetEventOnCompletion(value, Default::default()) }.unwrap();
        }

        fn kept(&self) -> usize {
            self.home.free()[DIRECT].len()
        }

        /// The frame after `frame`, in which nothing is opened.
        fn end(&self, frame: u64) {
            let past = std::mem::replace(&mut *self.home.carriers.lock().unwrap(), Taken::at(frame + 1));
            drop(past);
        }
    }

    #[test]
    fn carrier_moves_between_threads_and_its_allocator_waits_for_the_fence() {
        let Some(b) = Bench::new() else { return };
        let landing = Landing::new();
        // SAFETY: plain object creation. The queue stands here until it is set.
        let gate: ID3D12Fence = unsafe { b.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        unsafe { b.queue.Wait(&gate, 1) }.unwrap();

        // Opened, recorded twice and closed by four threads, each ending
        // before the next begins.
        let carrier = std::thread::scope(|s| s.spawn(|| b.open(1)).join().unwrap());
        let allocator = Arc::downgrade(carrier.pooled());
        let mut carrier = carrier;
        for _ in 0..2 {
            carrier = std::thread::scope(|s| {
                s.spawn(move || {
                    let recorder = carrier.record().expect("the writer before has ended");
                    // SAFETY: an open list, no descriptors needed.
                    unsafe { recorder.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST) };
                    drop(recorder);
                    carrier
                }).join().unwrap()
            });
        }
        let recorded = std::thread::scope(|s| s.spawn(move || carrier.close().unwrap()).join().unwrap());
        b.send(&landing, vec![recorded], 1);

        // The frame is over, the thread that opened it gone; the card is not
        // done.
        b.end(1);
        assert!(landing.landed(b.completed()).is_empty());
        assert!(landing.landed(u64::MAX).is_empty(), "a removed device has finished nothing");
        assert_eq!(b.kept(), 0, "not reset under the card");
        assert_eq!(lock(&allocator.upgrade().unwrap()).leases, 1);

        // SAFETY: lets the queue go on.
        unsafe { gate.Signal(1) }.unwrap();
        b.wait(1);
        let lists = landing.landed(b.completed());
        assert_eq!((lists.len(), b.kept()), (1, 1));
        // Both are used again, by any thread.
        let again = b.claim(2);
        assert!(std::ptr::eq(Arc::as_ptr(&again), allocator.as_ptr()));
        let carrier = Carrier::open_on(again, lists.into_iter().next().unwrap()).unwrap();
        assert!(carrier.record().is_some());
    }

    #[test]
    fn carrier_has_one_writer_at_a_time() {
        let Some(b) = Bench::new() else { return };
        let carrier = b.open(1);
        let first = carrier.record().unwrap();
        assert!(carrier.record().is_none());
        std::thread::scope(|s| assert!(s.spawn(|| carrier.record().is_none()).join().unwrap()));
        drop(first);

        let (inside, most, turns) = (AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0));
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let mut mine = 0;
                    while mine < 200 {
                        let Some(recorder) = carrier.record() else {
                            std::thread::yield_now();
                            continue;
                        };
                        most.fetch_max(inside.fetch_add(1, Relaxed) + 1, Relaxed);
                        // SAFETY: an open list this thread alone records into.
                        unsafe { recorder.OMSetStencilRef(mine) };
                        inside.fetch_sub(1, Relaxed);
                        turns.fetch_add(1, Relaxed);
                        mine += 1;
                    }
                });
            }
        });
        assert_eq!((most.into_inner(), turns.into_inner()), (1, 800));
        assert!(carrier.close().is_ok(), "the recording is whole");
    }

    #[test]
    fn carriers_open_together_never_share_an_allocator_but_follow_on_one() {
        let Some(b) = Bench::new() else { return };
        let (one, two) = (b.open(5), b.open(5));
        let (first, second) = (Arc::as_ptr(one.pooled()), Arc::as_ptr(two.pooled()));
        assert_ne!(first, second);
        let one = one.close().unwrap();
        let three = b.open(5);
        assert_eq!(Arc::as_ptr(three.pooled()), first, "closed: its allocator takes the next of the frame");
        // A thread still at the frame before uses this frame's as well.
        drop(three);
        let late = b.open(4);
        assert_eq!(Arc::as_ptr(late.pooled()), first);
        assert_eq!(b.home.carriers.lock().unwrap().frame, 5);
        // Over the frame's end: still leased, so in no pool, then given back.
        b.end(5);
        assert_eq!(b.kept(), 0);
        drop((one, late));
        assert_eq!(b.kept(), 1);
        drop(two);
        assert_eq!(b.kept(), 2);
    }

    #[test]
    fn carrier_dropped_open_closes_its_list_and_gives_the_allocator_back() {
        let Some(b) = Bench::new() else { return };
        let list = b.list();
        let carrier = Carrier::open_on(b.claim(1), list.clone()).unwrap();
        b.end(1);
        assert_eq!(b.kept(), 0);
        drop(carrier);
        assert_eq!(b.kept(), 1);
        // Only a closed list can be opened.
        let carrier = Carrier::open_on(b.claim(2), list).unwrap();
        drop(carrier.close().unwrap());
        b.end(2);
        assert_eq!(b.kept(), 1);
    }

    /// Carriers opened, recorded, closed, sent and landed by threads that pass
    /// them on, over many frames: at the end every allocator made is back once.
    #[test]
    fn carriers_passed_between_threads_leak_no_allocator() {
        let Some(b) = Bench::new() else { return };
        let (b, landing) = (&b, &Landing::new());
        let made = &AtomicU32::new(0);
        const FRAMES: u64 = 40;
        let (opened, opens) = std::sync::mpsc::channel::<Carrier>();
        let (closed, closes) = std::sync::mpsc::channel::<Recorded>();
        std::thread::scope(|s| {
            for _ in 0..3 {
                let opened = opened.clone();
                s.spawn(move || {
                    for frame in 1..=FRAMES {
                        for i in 0..3 {
                            let pooled = carriers_claim(b.home, frame, DIRECT, || {
                                made.fetch_add(1, Relaxed);
                                // SAFETY: plain object creation.
                                unsafe { b.device.CreateCommandAllocator(KINDS[DIRECT]) }
                            });
                            let carrier = Carrier::open_on(pooled.unwrap(), b.list()).unwrap();
                            // Some are let go of in the middle.
                            if (frame + i) % 7 != 0 {
                                opened.send(carrier).unwrap();
                            }
                        }
                    }
                });
            }
            drop(opened);
            s.spawn(move || {
                for carrier in opens {
                    // SAFETY: an open list this thread alone records into.
                    unsafe { carrier.record().unwrap().OMSetStencilRef(1) };
                    closed.send(carrier.close().unwrap()).unwrap();
                }
            });
            s.spawn(move || {
                let mut value = 0;
                while let Ok(first) = closes.recv() {
                    value += 1;
                    let batch = std::iter::once(first).chain(closes.try_iter().take(3)).collect();
                    b.send(landing, batch, value);
                    landing.landed(b.completed());
                }
                b.wait(value);
                landing.landed(b.completed());
            });
        });
        assert!(landing.landed(b.completed()).is_empty());
        b.end(FRAMES);
        let kept = b.home.free();
        assert_eq!(kept[DIRECT].len(), made.load(Relaxed) as usize);
        let mut seen = std::collections::HashSet::new();
        for p in &kept[DIRECT] {
            assert!(seen.insert(Arc::as_ptr(p)), "given back twice");
            assert_eq!(Arc::strong_count(p), 1);
            assert!(!p.recording.load(Relaxed));
            let state = lock(p);
            assert_eq!((state.leases, state.taken), (0, false));
        }
    }

    /// The leases of the lists there are already: opened on one thread's
    /// allocators, closed on a second, let go on a third after the first ended.
    #[test]
    fn thread_lease_still_outlives_its_thread_and_returns_once() {
        let Some(b) = Bench::new() else { return };
        let b = &b;
        let lease = std::thread::scope(|s| {
            s.spawn(|| {
                let mut mine = Taken::at(1);
                // SAFETY: plain object creation.
                let make = || unsafe { b.device.CreateCommandAllocator(KINDS[DIRECT]) };
                let p = take_from(b.home, DIRECT, true, make).unwrap();
                assert!(claim(&p, 1));
                mine.by_kind[DIRECT].push(p.clone());
                let list = b.list();
                // SAFETY: a closed list, onto an allocator claimed for it.
                let (lease, ()) = record_on(p, |a| unsafe { list.Reset(a, None) }).unwrap();
                assert!(mine.claimed(DIRECT, 1).is_none(), "one list records on it at a time");
                // SAFETY: the open list.
                unsafe { list.Close() }.unwrap();
                std::thread::scope(|s| s.spawn(|| lease.closed()).join().unwrap());
                let next = mine.claimed(DIRECT, 1).expect("closed elsewhere: free for the next");
                drop(Lease { pooled: next, recording: AtomicBool::new(true) });
                lease
            }).join().unwrap()
        });
        assert_eq!(b.kept(), 0, "its thread ended, its list may still run");
        std::thread::scope(|s| s.spawn(move || drop(lease)).join().unwrap());
        assert_eq!(b.kept(), 1);
    }

    #[test]
    fn draining_allocators_keeps_the_per_kind_vector_allocation() {
        let mut allocators = Vec::with_capacity(8);
        allocators.extend([1, 2, 3]);
        let allocation = allocators.as_ptr();
        let capacity = allocators.capacity();
        let mut released = Vec::new();

        drain_preserving_capacity(&mut allocators, |allocator| released.push(allocator));

        assert_eq!(released, [1, 2, 3]);
        assert!(allocators.is_empty());
        assert_eq!(allocators.as_ptr(), allocation);
        assert_eq!(allocators.capacity(), capacity);
    }
}

impl Taken {
    const fn at(frame: u64) -> Self {
        Taken { frame, by_kind: [const { Vec::new() }; 3] }
    }

    /// One of them no list is recording on, claimed.
    fn claimed(&self, kind: usize, frame: u64) -> Option<Arc<Pooled>> {
        self.by_kind[kind].iter().rev().find(|p| claim(p, frame)).cloned()
    }

    /// The frame moved on (or the thread ends): its allocators take no
    /// more lists, and those with no lease out are reset.
    fn let_go(&mut self) {
        for kind in &mut self.by_kind {
            drain_preserving_capacity(kind, |pooled| {
                let mut state = lock(&pooled);
                state.taken = false;
                if state.leases == 0 {
                    drop(state);
                    free(pooled);
                }
            });
        }
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.let_go();
    }
}

thread_local! {
    static TAKEN: RefCell<Taken> = const { RefCell::new(Taken::at(0)) };
}

/// Opens a list on an allocator of `kind` of this thread's (`with` resets a
/// list onto it, or makes one on it): the lease it holds, and what `with`
/// gave.
fn open_with<T>(
    kind: usize,
    with: impl FnOnce(&ID3D12CommandAllocator) -> windows::core::Result<T>,
) -> windows::core::Result<(Lease, T)> {
    let frame = crate::queue::presented();
    let pooled = TAKEN
        .try_with(|taken| -> windows::core::Result<Arc<Pooled>> {
            let mut taken = taken.borrow_mut();
            if taken.frame != frame {
                taken.let_go();
                taken.frame = frame;
            }
            match taken.claimed(kind, frame) {
                Some(p) => Ok(p),
                None => {
                    let p = take(kind, true)?;
                    claim(&p, frame);
                    taken.by_kind[kind].push(p.clone());
                    Ok(p)
                }
            }
        })
        .unwrap_or_else(|_| {
            // The thread is ending: one allocator for this list alone.
            let p = take(kind, false)?;
            claim(&p, frame);
            Ok(p)
        })?;
    record_on(pooled, with)
}

/// The lease of a list that `with` opens on the claimed `pooled`.
fn record_on<T>(
    pooled: Arc<Pooled>,
    with: impl FnOnce(&ID3D12CommandAllocator) -> windows::core::Result<T>,
) -> windows::core::Result<(Lease, T)> {
    let lease = Lease { pooled, recording: AtomicBool::new(true) };
    COUNTS[LISTS].fetch_add(1, Relaxed);
    let made = with(&lease.pooled.allocator)?;
    Ok((lease, made))
}

/// Claims `pooled` for a list to record on, if none is recording on it.
fn claim(pooled: &Pooled, frame: u64) -> bool {
    if pooled.recording.load(Relaxed) || pooled.recording.swap(true, Acquire) {
        return false;
    }
    let mut state = lock(pooled);
    state.leases += 1;
    if state.frame != frame {
        state.frame = frame;
        COUNTS[USED].fetch_add(1, Relaxed);
    }
    true
}

/// A reset allocator of `kind`, kept or made, taken by a thread (`taken`)
/// or by one list alone.
fn take(kind: usize, taken: bool) -> windows::core::Result<Arc<Pooled>> {
    take_from(&HOME, kind, taken, || make_allocator(kind))
}

fn make_allocator(kind: usize) -> windows::core::Result<ID3D12CommandAllocator> {
    let Some(host) = crate::host::host() else {
        return Err(windows::core::Error::empty());
    };
    crate::made::at(if kind == COPY { "copy command allocator" } else { "command allocator" }, 0);
    // SAFETY: plain object creation.
    unsafe { host.device.CreateCommandAllocator(KINDS[kind]) }
}

fn take_from(
    home: &'static Home,
    kind: usize,
    taken: bool,
    make: impl FnOnce() -> windows::core::Result<ID3D12CommandAllocator>,
) -> windows::core::Result<Arc<Pooled>> {
    let kept = home.free()[kind].pop();
    let pooled = match kept {
        Some(p) => p,
        None => {
            let allocator = make()?;
            COUNTS[ALIVE].fetch_add(1, Relaxed);
            Arc::new(Pooled {
                allocator,
                kind,
                home,
                recording: AtomicBool::new(false),
                resets: AtomicU32::new(0),
                state: Mutex::default(),
            })
        }
    };
    lock(&pooled).taken = taken;
    Ok(pooled)
}

// Nothing opens a carrier yet: merging title lists into one host list needs
// the host list split first. Until then only the tests do, on a device of
// their own.
#[allow(dead_code)]
pub(crate) mod carrier {
    use super::*;

    /// An open list and the lease of its allocator. Whoever has the value has
    /// the list: it may be opened, recorded into and closed on different
    /// threads. Dropped open, it closes the list first, so that its allocator
    /// is never reset under a recording.
    pub(crate) struct Carrier {
        /// None once closed ([`Self::close`]).
        open: Option<Recorded>,
        /// A thread records into it ([`Self::record`]).
        writing: AtomicBool,
    }

    /// The right to record into a [`Carrier`], one at a time. It stays on the
    /// thread that took it.
    pub(crate) struct Recorder<'a> {
        carrier: &'a Carrier,
        _thread: std::marker::PhantomData<*const ()>,
    }

    /// A closed carrier. The list can only be had to send it
    /// ([`Landing::send`]), which keeps the lease until the card is done;
    /// dropped instead, it was never sent and its allocator goes back at once.
    pub(crate) struct Recorded {
        list: ID3D12GraphicsCommandList,
        lease: Lease,
    }

    /// What was sent to one host queue and has not landed, each with the value
    /// of that queue's fence from which the card is done with it.
    pub(crate) struct Landing(Mutex<Vec<(u64, Recorded)>>);

    impl Carrier {
        /// Opens `list`, closed and of `kind`. Its earlier submission need not
        /// have finished.
        pub(crate) fn open(kind: usize, list: ID3D12GraphicsCommandList) -> windows::core::Result<Self> {
            let pooled = carriers_claim(&HOME, crate::queue::presented(), kind, || make_allocator(kind))?;
            Self::open_on(pooled, list)
        }

        pub(super) fn open_on(pooled: Arc<Pooled>, list: ID3D12GraphicsCommandList) -> windows::core::Result<Self> {
            // SAFETY: a closed list of ours, onto an allocator of its type that
            // was claimed for it: no other list is recording on it.
            let (lease, ()) = record_on(pooled, |allocator| unsafe { list.Reset(allocator, None) })?;
            Ok(Carrier { open: Some(Recorded { list, lease }), writing: AtomicBool::new(false) })
        }

        /// The right to record, or none while another holder has it.
        pub(crate) fn record(&self) -> Option<Recorder<'_>> {
            // Acquire and the Release at the end order one writer's commands
            // and its state after those of the writer before it.
            // (Made only on success: dropping one gives the right up.)
            (!self.writing.swap(true, Acquire))
                .then(|| Recorder { carrier: self, _thread: std::marker::PhantomData })
        }

        #[cfg(test)]
        pub(super) fn pooled(&self) -> &Arc<Pooled> {
            &self.open.as_ref().unwrap().lease.pooled
        }

        /// Closes the list; its allocator may take the next carrier of the
        /// frame. No [`Recorder`] can be left: each borrows the carrier.
        pub(crate) fn close(mut self) -> windows::core::Result<Recorded> {
            let recorded = self.open.take().expect("a carrier is closed once");
            recorded.close_list()?;
            Ok(recorded)
        }
    }

    impl Drop for Carrier {
        fn drop(&mut self) {
            if let Some(recorded) = self.open.take() {
                // Nothing of it is run, so an invalid recording is no matter.
                let _ = recorded.close_list();
            }
        }
    }

    impl Recorded {
        /// A list that fails to close records no more either.
        fn close_list(&self) -> windows::core::Result<()> {
            // SAFETY: an open list with no writer (the caller owns the carrier).
            let closed = unsafe { self.list.Close() };
            self.lease.closed();
            closed
        }
    }

    impl std::ops::Deref for Recorder<'_> {
        type Target = ID3D12GraphicsCommandList;

        fn deref(&self) -> &Self::Target {
            &self.carrier.open.as_ref().expect("open while a recorder borrows it").list
        }
    }

    impl Drop for Recorder<'_> {
        fn drop(&mut self) {
            self.carrier.writing.store(false, Release);
        }
    }

    impl Landing {
        pub(crate) const fn new() -> Self {
            Landing(Mutex::new(Vec::new()))
        }

        fn line(&self) -> MutexGuard<'_, Vec<(u64, Recorded)>> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// Sends `batch` in order: `submit` gives its lists to the queue and
        /// says the fence value it signals behind them.
        pub(crate) fn send(&self, batch: Vec<Recorded>, submit: impl FnOnce(&[&ID3D12GraphicsCommandList]) -> u64) {
            let lists: smallvec::SmallVec<[_; 8]> = batch.iter().map(|r| &r.list).collect();
            let after = submit(&lists);
            drop(lists);
            self.line().extend(batch.into_iter().map(|r| (after, r)));
        }

        /// Gives back what the fence, now at `completed`, says has run: the
        /// allocators to their pool, the closed lists to the caller to open
        /// again. A removed device reads as `u64::MAX`, which says nothing.
        pub(crate) fn landed(&self, completed: u64) -> Vec<ID3D12GraphicsCommandList> {
            if completed == u64::MAX {
                return Vec::new();
            }
            let done: Vec<_> = self.line().extract_if(.., |(after, _)| *after <= completed).collect();
            // An allocator's reset is the driver's: not under the lock.
            done.into_iter().map(|(_, Recorded { list, lease })| {
                drop(lease);
                list
            }).collect()
        }
    }
}

/// An allocator of `kind` for a carrier opened in `frame`, claimed: one of the
/// carriers' no list is recording on, else another.
fn carriers_claim(
    home: &'static Home,
    frame: u64,
    kind: usize,
    make: impl FnOnce() -> windows::core::Result<ID3D12CommandAllocator>,
) -> windows::core::Result<Arc<Pooled>> {
    let carriers = || home.carriers.lock().unwrap_or_else(|e| e.into_inner());
    let (found, _past) = {
        let mut now = carriers();
        // A thread that read the frame before another moved it on does not
        // move it back.
        let past = (frame > now.frame).then(|| std::mem::replace(&mut *now, Taken::at(frame)));
        (now.claimed(kind, now.frame), past)
    };
    // (`_past` lets the earlier frame's go here, with the lock given up.)
    if let Some(found) = found {
        return Ok(found);
    }
    let pooled = take_from(home, kind, true, make)?;
    claim(&pooled, frame);
    carriers().by_kind[kind].push(pooled.clone());
    Ok(pooled)
}

/// Opens the closed list `list`, of `kind`, for recording on one of this
/// thread's allocators: the lease it holds until its recording is done
/// with. The list's earlier submission need not have finished.
pub(crate) fn open(kind: usize, list: &ID3D12GraphicsCommandList) -> windows::core::Result<Lease> {
    // SAFETY: a closed list of ours, onto an allocator of its type no other
    // list is recording on.
    open_with(kind, |allocator| unsafe { list.Reset(allocator, None) }).map(|(lease, ())| lease)
}

/// A new list of `kind`, open for recording on one of this thread's
/// allocators, and its lease.
pub(crate) fn create(kind: usize, device: &ID3D12Device) -> windows::core::Result<(Lease, ID3D12GraphicsCommandList)> {
    // SAFETY: plain object creation, on an allocator of its type no other
    // list is recording on.
    open_with(kind, |allocator| unsafe { device.CreateCommandList(0, KINDS[kind], allocator, None) })
}

/// A new list of `kind`, closed, on no allocator ([`open`] opens it).
pub(crate) fn closed_list(kind: usize, device: &ID3D12Device) -> windows::core::Result<ID3D12GraphicsCommandList> {
    use windows::core::Interface;
    // SAFETY: plain object creation.
    unsafe { device.cast::<ID3D12Device4>()?.CreateCommandList1(0, KINDS[kind], D3D12_COMMAND_LIST_FLAG_NONE) }
}

const USED: usize = 0;
const RESET: usize = 1;
const LISTS: usize = 2;
const SKIPPED: usize = 3;
const ALIVE: usize = 4;
const RETIRED: usize = 5;
/// Since the last report: allocators a list was opened on in a frame
/// (counted once a frame each), allocator resets, lists opened on them,
/// host lists a submission did not send as they held nothing
/// ([`skipped`]); allocators alive; and, since the start, allocators
/// released for their age ([`retires`]).
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// A submission did not send a host list: it was given back with nothing
/// recorded since (a title list submitted again with no reset).
pub(crate) fn skipped() {
    COUNTS[SKIPPED].fetch_add(1, Relaxed);
}

/// Since the last report (diagnostics): host lists sent that hold no work
/// by `crate::host::HostList::untouched` (no draw, dispatch, copy, clear,
/// texture state or bottom-of-pipe write; barriers on no texture and state
/// alone do not count).
#[cfg(feature = "diagnostics")]
static UNTOUCHED: AtomicU64 = AtomicU64::new(0);

/// A host list with no work by that measure was sent (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn sent_untouched() {
    UNTOUCHED.fetch_add(1, Relaxed);
}

/// The report's line, per frame (every build, beside the host objects
/// made).
pub(crate) fn log(frames: f64) {
    let [used, reset, lists, skipped] = [USED, RESET, LISTS, SKIPPED].map(|i| COUNTS[i].swap(0, Relaxed));
    let free = HOME.free().iter().map(Vec::len).sum::<usize>();
    #[cfg(feature = "diagnostics")]
    let untouched = format!(
        "; host lists sent that hold no work (no draw, dispatch, copy, clear, texture state or bottom-of-pipe write) {:.1}",
        UNTOUCHED.swap(0, Relaxed) as f64 / frames
    );
    #[cfg(not(feature = "diagnostics"))]
    let untouched = "";
    tracing::debug!(
        "command allocators a frame: {:.1} recorded into, {:.1} lists opened on them ({:.1} an allocator), {:.1} reset; \
         {} alive, {free} of them reset and free, {} released for their age since the start; host lists not sent as \
         they held nothing {:.1}{untouched}",
        used as f64 / frames,
        lists as f64 / frames,
        lists as f64 / used.max(1) as f64,
        reset as f64 / frames,
        COUNTS[ALIVE].load(Relaxed),
        COUNTS[RETIRED].load(Relaxed),
        skipped as f64 / frames,
    );
}
