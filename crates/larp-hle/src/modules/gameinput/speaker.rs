//! The pad's side of its speaker: the headphone jack, the output report's
//! audio fields and the samples waiting for the player. Nothing plays there
//! yet, so the reports leave the speaker as it is and the title's sounds stay
//! on the main output.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The output report's audio fields (SDL's `DS5EffectsState_t`): the
/// enable bits for the speaker's volume (0x20) and the audio control
/// (0x80) in byte 0, the speaker's volume (byte 5), and the output path
/// (bits 4-5 of byte 7): 3, the right channel on the speaker.
const ENABLE_SPEAKER_VOLUME: u8 = 0x20;
const ENABLE_AUDIO_CONTROL: u8 = 0x80;
/// The PS5's volume, and the loudest the pad takes.
pub(super) const SPEAKER_VOLUME: u8 = 0x64;
const PATH_SPEAKER: u8 = 0x30;

/// The samples waiting for the player.
static RING: Mutex<VecDeque<f32>> = Mutex::new(VecDeque::new());

fn lock() -> MutexGuard<'static, VecDeque<f32>> {
    RING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the pad's audio streams to it now.
pub(super) fn route(_streaming: bool) {}

/// The pad's reader: whether the pad took the path to its speaker.
pub(super) fn path_set(_on: bool) {}

/// Whether headphones are in the pad's jack: the PS5 then leaves its speaker
/// off, and the sounds stay on the main output.
/// 0: not known (no report of the pad's yet), 1: none, 2: plugged in.
static HEADPHONES: AtomicU8 = AtomicU8::new(0);

/// Whether headphones are in the pad's jack, once the pad has said.
pub(super) fn headphones_now() -> Option<bool> {
    match HEADPHONES.load(Ordering::Acquire) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// The pad's reader: whether headphones are in its jack; `None` once the pad
/// is gone.
pub(super) fn headphones(plugged: Option<bool>) {
    let state = plugged.map_or(0, |plugged| 1 + u8::from(plugged));
    let before = HEADPHONES.swap(state, Ordering::AcqRel);
    // Told when they are plugged in or out, not for every pad without them.
    if before != state && (before == 2 || state == 2) {
        tracing::info!(plugged = state == 2, "controller speaker: headphones in the controller (its speaker is off while they are)");
    }
}

/// Whether the mute button mutes the speaker.
pub(super) fn mute_button() -> bool {
    false
}

/// Whether the speaker is muted.
pub(super) fn muted() -> bool {
    false
}

/// The mute button went down.
pub(super) fn mute_pressed() {}

/// The mute button's light in the report, after `before`: lit while `muted`,
/// put out once after that, and otherwise not touched.
pub(super) fn mute_light(before: Option<bool>, muted: bool) -> Option<bool> {
    if muted { Some(true) } else { (before == Some(true)).then_some(false) }
}

/// Whether the speaker is playing (the report then carries its fields).
fn routed() -> bool {
    false
}

/// What the report says of the pad's audio.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Audio {
    /// Nothing: the pad's audio as it is.
    Untouched,
    /// The speaker's volume, and the output path to the speaker.
    Speaker,
    /// The output path back to the pad's own (headphones), once the speaker
    /// is done with.
    Restored,
}

/// The report's audio for now, after `before`: the speaker while it plays,
/// its path given back once when it stops (or on the way out, `ending`), and
/// otherwise nothing.
pub(super) fn audio(before: Audio, ending: bool) -> Audio {
    if !ending && routed() {
        Audio::Speaker
    } else if before == Audio::Speaker {
        Audio::Restored
    } else {
        Audio::Untouched
    }
}

/// The speaker's volume in the report.
pub(super) fn volume() -> u8 {
    SPEAKER_VOLUME
}

/// The report's audio fields for `audio`, in `e`: the part of the output
/// report both transports share. `volume` is the speaker's.
pub(super) fn set_report(e: &mut [u8], audio: Audio, volume: u8) {
    match audio {
        Audio::Untouched => {}
        Audio::Speaker => {
            e[0] |= ENABLE_AUDIO_CONTROL | ENABLE_SPEAKER_VOLUME;
            e[5] = volume;
            e[7] = (e[7] & !0x30) | PATH_SPEAKER;
        }
        Audio::Restored => {
            e[0] |= ENABLE_AUDIO_CONTROL;
            e[7] &= !0x30;
        }
    }
}

/// Tells the log of the first sounds.
pub(super) fn tell_first_sounds() {}

/// Samples over full and gaps since the last call.
pub(super) fn trouble() -> (u32, u32) {
    (0, 0)
}

/// Fills `out` with the oldest samples, as far as there are: how many.
pub(super) fn drain_into(out: &mut [f32]) -> usize {
    let mut ring = lock();
    let n = out.len().min(ring.len());
    for (slot, s) in out.iter_mut().zip(ring.drain(..n)) {
        *slot = s;
    }
    n
}

/// Samples waiting.
pub(super) fn queued() -> usize {
    lock().len()
}

#[cfg(test)]
pub(super) fn push_for_test(samples: &[f32]) {
    lock().extend(samples);
}

/// Whether nothing waiting is louder than `floor`.
pub(super) fn silent(floor: f32) -> bool {
    lock().iter().all(|s| s.abs() <= floor)
}

/// Drops the oldest samples so that `n` fewer wait (the mixer's clock ahead
/// of the pad's).
pub(super) fn drop_oldest(n: usize) {
    let mut ring = lock();
    let over = n.min(ring.len());
    ring.drain(..over);
}

/// Whether there is a speaker to play on.
pub(super) fn available() -> bool {
    false
}

/// How many frames to take when both streams come from the same mixer
/// frames: together, and one alone only while the other has none.
pub(super) fn together(haptics: usize, speaker: usize) -> usize {
    match (haptics, speaker) {
        (n, 0) | (0, n) => n,
        (h, s) => h.min(s),
    }
}

/// Puts `samples` on channel 2, the pad's speaker, of `out` (interleaved,
/// `channels` channels).
pub(super) fn interleave(samples: &[f32], channels: usize, out: &mut [f32]) {
    if channels < 4 {
        return;
    }
    for (&s, o) in samples.iter().zip(out.chunks_exact_mut(channels)) {
        o[1] = s;
    }
}
