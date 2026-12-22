//! Sample the title's motion rule at its own decision point, before the
//! result is capped by a texture class or disappears into a streaming job.

use larp_hle::modules::dstorage::score;
use std::sync::OnceLock;

static MOTION: OnceLock<usize> = OnceLock::new();

fn driving(state: usize) -> (bool, bool) {
    // SAFETY: the exact build's mapped motion globals, naturally aligned.
    unsafe {
        let vehicle = ((state + 0x1d) as *const u8).read_volatile() == 1;
        let active = vehicle && ((state + 0x10) as *const f32).read_volatile()
            >= ((state + 0x30) as *const f32).read_volatile();
        (vehicle, active)
    }
}

pub(super) fn frame() {
    if score::enabled() && let Some(&motion) = MOTION.get() {
        let (vehicle, active) = driving(motion);
        score::frame(vehicle, active, super::camera().map(|c| c.matrix[3]));
    }
}

fn title(wanted: u8, large: bool, side: bool) -> u8 {
    if !large { 0 } else if side { 1 } else { wanted.min(2) }
}

extern "system" fn choose(wanted: u8, current: u8, object: usize) -> u8 {
    if wanted <= current { return wanted; }
    let Some(&state) = MOTION.get() else { return wanted };
    if !driving(state).1 { return wanted; }
    // SAFETY: the title accesses this field only for a rising band at
    // speed with a non-null object. Unordered compares take the large arm.
    let large = object != 0 && unsafe {
        let value = ((object + 0xc8) as *const f32).read_unaligned();
        value >= 7.0 || value.is_nan()
    };
    // SAFETY: the mapped motion state's direction flag.
    let side = large && unsafe { ((state + 0x20) as *const u8).read_volatile() != 0 };
    let answer = title(wanted, large, side);
    score::held(wanted - answer);
    answer
}

pub(super) fn install(hash: &str, base: usize) {
    if std::env::var("LARP_STREAM_SCORE").as_deref() != Ok("1") { return; }
    let Some((f, m)) = larp_game::hooks::hooks(hash).and_then(|h| h.stream_speed.zip(h.mip_counts)) else {
        tracing::warn!("stream score: unknown motion rule");
        return;
    };
    // SAFETY: build matched, before title startup. replace compares the
    // complete entry before writing. The callers consume the result in AL.
    match unsafe { larp_loader::replace(base + f.rva, f.entry, choose as *const () as usize) } {
        Ok(()) => {
            let _ = MOTION.set(base + m.motion);
            score::enable();
        }
        Err(e) => tracing::warn!("stream score: motion rule unchanged: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_preserves_lower_bands_and_limits_rising_bands() {
        assert_eq!(title(1, true, false), 1);
        assert_eq!(title(3, false, false), 0);
        assert_eq!(title(3, true, false), 2);
        assert_eq!(title(3, true, true), 1);
    }
}
