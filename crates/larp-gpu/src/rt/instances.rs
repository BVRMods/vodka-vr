//! Whether what the title's top levels name is there.
//!
//! The title's address of a bottom level never reaches the card: the instance
//! pass ([`INSTANCES`]) puts the address of our structure in its place, or
//! leaves the instance out. So a fault in a ray query over memory that is
//! nobody's can come from here only if the table of our structures is wrong.
//! Both are counted and said, half a minute apart at least: the instances
//! left out, and the entries of the table that start outside the buffer
//! their record holds. Nothing is changed by what is found.

use super::*;

const EVERY_US: u64 = 30_000_000;

/// What was counted since it was last said.
pub(super) struct Tally {
    count: AtomicU64,
    first: AtomicU64,
    /// When it was last said (0: never).
    said: AtomicU64,
}

impl Tally {
    const fn new() -> Tally {
        Tally { count: AtomicU64::new(0), first: AtomicU64::new(0), said: AtomicU64::new(0) }
    }

    pub(super) fn add(&self, count: u64, first: u64) {
        if count != 0 && self.count.fetch_add(count, Ordering::Relaxed) == 0 {
            self.first.store(first, Ordering::Relaxed);
        }
    }

    /// The count and the first address, if there is something to say at `now`
    /// (`ending`: the run ends, and nothing is said later).
    fn take(&self, now: u64, ending: bool) -> Option<(u64, u64)> {
        let said = self.said.load(Ordering::Relaxed);
        if self.count.load(Ordering::Relaxed) == 0 || (!ending && said != 0 && now.saturating_sub(said) < EVERY_US) {
            return None;
        }
        self.said.compare_exchange(said, now.max(1), Ordering::Relaxed, Ordering::Relaxed).ok()?;
        let first = self.first.load(Ordering::Relaxed);
        let count = self.count.swap(0, Ordering::Relaxed);
        (count != 0).then_some((count, first))
    }
}

/// Entries of the table that start outside the buffer their record holds.
pub(super) static OUTSIDE: Tally = Tally::new();
/// Instances that named a structure we do not have.
static UNNAMED: Tally = Tally::new();

/// The instance pass's dwords in the counts buffer: the instances left out
/// since the start, whether an address is stored, and that address.
const AT: usize = larp_shader::emit::sites::RT_COUNTS as usize;

/// Reads what the passes that have run counted and says what is due. Takes no
/// lock, so also for a report of a failure (`ending`).
pub(crate) fn look(ending: bool) {
    let Some(ready) = made() else { return };
    static SEEN: AtomicU64 = AtomicU64::new(0);
    // SAFETY: dwords of the counts buffer's mapping, held for good; shaders
    // may write them meanwhile (a count may be one behind).
    let [left_out, stored, low, high] =
        [0, 1, 2, 3].map(|i| u64::from(unsafe { (ready.counts_data as *const u32).add(AT + i).read_volatile() }));
    let new = left_out.saturating_sub(SEEN.fetch_max(left_out, Ordering::Relaxed));
    UNNAMED.add(new, if stored != 0 { low | high << 32 } else { 0 });
    if stored != 0 {
        // SAFETY: as above. The next one left out stores its address again.
        unsafe { (ready.counts_data as *mut u32).add(AT + 1).write_volatile(0) };
    }
    let now = crate::host::now_us();
    if let Some((n, first)) = OUTSIDE.take(now, ending) {
        tracing::warn!(
            "host ray tracing: {n} bottom levels given to top levels start outside the buffer that holds them, the \
             first at {first:#x}"
        );
    }
    if let Some((n, first)) = UNNAMED.take(now, ending) {
        tracing::info!(
            "host ray tracing: {n} instances named a bottom level that is not built and were left out, the first \
             {first:#x} ({})",
            whereabouts(first)
        );
    }
}

fn whereabouts(at: u64) -> &'static str {
    if at == 0 {
        return "its address was not read";
    }
    if crate::pager::meets_window(at, 1) {
        return "in streamed memory";
    }
    match BLOCKS.try_lock() {
        Ok(b) => match b.by_gpu.range(..=at).next_back() {
            Some((&base, block)) if at < base + block.len => "in structure memory of the title's",
            _ => "in no live buffer",
        },
        Err(_) => "its buffers are being changed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tally_is_said_with_its_first_address_and_half_a_minute_apart() {
        let t = Tally::new();
        assert_eq!(t.take(5, true), None);
        t.add(0, 0x10);
        assert_eq!(t.take(5, true), None);
        t.add(3, 0x20);
        t.add(2, 0x30);
        assert_eq!(t.take(5, false), Some((5, 0x20)));
        t.add(1, 0x40);
        assert_eq!(t.take(EVERY_US, false), None);
        t.add(1, 0x50);
        assert_eq!(t.take(5 + EVERY_US, false), Some((2, 0x40)));
        // The run ends: what is left is said at once.
        t.add(1, 0x60);
        assert_eq!(t.take(6 + EVERY_US, true), Some((1, 0x60)));
        assert_eq!(t.take(7 + EVERY_US, true), None);
    }
}
