//! Preserve ray distances at resolve, before the title recycles their storage.
//! Scene binding and copy based on @hodenbaer's #4029 (#4000). The water
//! prepass UAV identity follows larp-more-better's surface guide.
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use crate::host::HostList;
use super::{Noted, convert};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Scene,
    Water,
    WaterFallback,
}

pub(crate) fn enabled() -> bool {
    static NEW: OnceLock<bool> = OnceLock::new();
    *NEW.get_or_init(|| !super::hit_off() && !std::env::var("LARP_RR_HIT").is_ok_and(|s| s.trim().eq_ignore_ascii_case("old")))
}

pub(super) static REFUSED: AtomicU64 = AtomicU64::new(0);
pub(super) static NO_SIZE: AtomicU64 = AtomicU64::new(0);
pub(super) static BUSY: AtomicU64 = AtomicU64::new(0);

struct Slot {
    size: [u32; 2],
    format: DXGI_FORMAT,
    texture: ID3D12Resource,
}
// SAFETY: immutable metadata and a free-threaded D3D resource. Both
// recording lists retain the Arc through retirement before another write.
unsafe impl Send for Slot {}
unsafe impl Sync for Slot {}

#[derive(Default)]
pub(super) struct Pool(Vec<Arc<Slot>>);

fn idle<T>(slots: &mut [Arc<T>]) -> Option<usize> {
    slots.iter_mut().position(|s| Arc::get_mut(s).is_some())
}

// Never shrink the working set just because the pressure level changed.
// Keep three warm slots for the normal frames in flight. Only an unused
// fourth slot may be trimmed, and never the one reserved for this frame.
fn reuse<T>(slots: &mut Vec<Arc<T>>, pressure: u32) -> Option<Arc<T>> {
    let index = idle(slots)?;
    let slot = slots[index].clone();
    if pressure >= 3 && slots.len() > 3 && let Some(i) = idle(slots) {
        slots.swap_remove(i);
    }
    Some(slot)
}

impl Pool {
    pub(super) fn output(&mut self, list: &HostList, size: [u32; 2]) -> Option<ID3D12Resource> {
        let slot = self.reserve(size, DXGI_FORMAT_R16G16_FLOAT)?;
        let texture = slot.texture.clone();
        list.hold(Box::new(slot));
        Some(texture)
    }

    fn reserve(&mut self, size: [u32; 2], format: DXGI_FORMAT) -> Option<Arc<Slot>> {
        // Keep busy slots charged even across resizes. Do not grow past
        // four live allocations or wait for a list to retire.
        self.0.retain(|s| (s.size == size && s.format == format) || Arc::strong_count(s) > 1);
        let pressure = crate::cardmem::pressure_level();
        if let Some(slot) = reuse(&mut self.0, pressure) {
            return Some(slot);
        }
        if pressure != 0 {
            return None;
        }
        if self.0.len() >= 4 {
            BUSY.fetch_add(1, Relaxed);
            return None;
        }
        let bytes = u64::from(size[0]) * u64::from(size[1]) * 8;
        if crate::cardmem::pressure_figures(crate::cardmem::figures())
            .is_some_and(|m| m.used.saturating_add(bytes) > m.target())
        {
            return None;
        }
        let texture = convert::create_texture(&crate::host::host()?.device, size, format).ok()?;
        let slot = Arc::new(Slot { size, format, texture });
        self.0.push(slot.clone());
        Some(slot)
    }
}

#[derive(Default)]
struct Copies {
    first: u64,
    pools: [Pool; 2],
    ready: [Option<(u64, Source, Arc<Slot>)>; 2],
    water: Option<(u64, Noted)>,
}

static COPIES: Mutex<Option<Copies>> = Mutex::new(None);

pub(crate) fn release() {
    let old = COPIES.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(old);
}

pub(super) fn cut(frame: u64) {
    let mut guard = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let copies = guard.get_or_insert_with(Copies::default);
    copies.first = frame;
    for entry in &mut copies.ready {
        let _ = entry.take_if(|(at, ..)| *at < frame);
    }
}

pub(crate) fn water_prepass(frame: u64, resource: Option<usize>) {
    let water = resource.and_then(Noted::of).map(|n| (frame, n));
    let mut guard = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let copies = guard.get_or_insert_with(Copies::default);
    if frame >= copies.first && copies.water.as_ref().is_none_or(|(at, _)| *at <= frame) {
        copies.water = water;
    }
}

pub(crate) fn water_source(upscale: u64) -> Option<usize> {
    let guard = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let (frame, noted) = guard.as_ref()?.water.as_ref()?;
    (*frame == upscale).then_some(noted.resource)
}

/// The format to keep distances of `format` in, red the distance.
fn kept_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_FLOAT => Some(DXGI_FORMAT_R16_FLOAT),
        _ => None,
    }
}

fn traced_size(words: &[u32], texture: [u32; 2]) -> Option<[u32; 2]> {
    let [w, h] = [*words.first()?, *words.get(1)?].map(f32::from_bits);
    let size = [w.round() as u32, h.round() as u32];
    (w.is_finite() && h.is_finite() && size.iter().zip(texture).all(|(&n, limit)| n > 0 && n <= limit)).then_some(size)
}

fn fits(size: [u32; 2], render: [u32; 2]) -> bool {
    size == render || size == render.map(|n| n.div_ceil(2)) || size == render.map(|n| n / 2)
}

pub(crate) fn keep(list: &HostList, frame: u64, kind: Source, resource: Option<usize>, words: &[u32]) {
    let mut guard = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let copies = guard.get_or_insert_with(Copies::default);
    let i = usize::from(kind != Source::Scene);
    if frame < copies.first || !newer(&copies.ready[i], frame, kind) {
        return;
    }
    if let Some(slot) = record(list, copies, i, frame, resource, words) {
        list.hold(Box::new(slot.clone()));
        copies.ready[i] = Some((frame, kind, slot));
    } else {
        REFUSED.fetch_add(1, Relaxed);
    }
}

fn record(list: &HostList, copies: &mut Copies, i: usize, frame: u64, resource: Option<usize>, words: &[u32]) -> Option<Arc<Slot>> {
    use crate::barriers::{ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, around, holds, record_textures};
    if list.compute || !crate::queues::told_by_list() {
        return None;
    }
    let held = crate::resource::held_texture(resource?)?;
    let this = held.get();
    let source = crate::resource::host_copy_made(this)?;
    // SAFETY: the host copy pins the texture.
    let desc = unsafe { source.texture.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1 {
        return None;
    }
    let format = kept_format(desc.Format)?;
    if i == 1 {
        let (at, noted) = copies.water.as_ref()?;
        if *at != frame || format != DXGI_FORMAT_R16G16_FLOAT || noted.copy.upgrade()?.texture != source.texture {
            return None;
        }
    }
    let Some(size) = traced_size(words, [u32::try_from(desc.Width).ok()?, desc.Height]) else {
        NO_SIZE.fetch_add(1, Relaxed);
        return None;
    };
    let (mut to, mut back) = (Vec::new(), Vec::new());
    if source.rest().is_none() {
        let layout = list.layout_of_now(&source, 0)?;
        if !holds(layout, ACCESS_COPY_SOURCE) {
            let [mut enter, mut leave] = around(&source.texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE);
            if holds(layout, ACCESS_SHADER_RESOURCE) {
                enter.access[0] = ACCESS_SHADER_RESOURCE;
                leave.access[1] = ACCESS_SHADER_RESOURCE;
            }
            to.push(enter);
            back.push(leave);
        }
    }
    // All fallible source checks are complete. If only the pool and
    // ready entry own the matching slot, it can become this frame's
    // copy directly, even with a one-slot pool under pressure.
    let slot = if let Some((_, _, cached)) = copies.ready[i].take_if(|(_, _, s)| {
        s.size == size && s.format == format && Arc::strong_count(s) == 2
    }) {
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        cached
    } else {
        copies.pools[i].reserve(size, format)?
    };
    let copy = &slot.texture;
    list.note_gpu_work();
    list.flush_pending_barriers();
    if source.rest().is_some() {
        list.uses(this, &source, ACCESS_COPY_SOURCE);
        list.flush_pending_barriers();
    }
    record_textures(&list.list, &to);
    const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
    let place = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer; the location never releases it.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let region = D3D12_BOX { left: 0, top: 0, front: 0, right: size[0], bottom: size[1], back: 1 };
    // SAFETY: the source can be copied from here; the copy rests in `REST` and goes back to it.
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(copy, REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
        list.list.CopyTextureRegion(&place(copy), 0, 0, 0, &place(&source.texture), Some(&region));
        list.list.ResourceBarrier(&[crate::host::transition(copy, D3D12_RESOURCE_STATE_COPY_DEST, REST)]);
    }
    record_textures(&list.list, &back);
    if source.rest().is_some() {
        const SHADER_READ: u32 = 0x40 | 0x80;
        list.uses(this, &source, SHADER_READ);
        list.flush_pending_barriers();
    }
    list.keep(copy);
    list.keep(&source.texture);
    Some(slot)
}

fn newer<T>(entry: &Option<(u64, Source, T)>, frame: u64, kind: Source) -> bool {
    entry.as_ref().is_none_or(|(at, source, _)| {
        frame > *at || (frame == *at && !(kind == Source::WaterFallback && *source == Source::Water))
    })
}

fn recent<T>(entry: &Option<(u64, Source, T)>, frame: u64, limit: u64) -> Option<(u64, &T)> {
    let (at, _, value) = entry.as_ref()?;
    (frame.checked_sub(*at)? <= limit).then_some((*at, value))
}

/// Distances estimate the current ray length, even when translation is
/// behind. Keep the camera pair tied to the actual NGX evaluations.
pub(super) fn latest(list: &HostList, frame: u64, render: [u32; 2]) -> [Option<(u64, ID3D12Resource)>; 2] {
    let guard = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(copies) = guard.as_ref() else { return [None, None] };
    copies.ready.each_ref().map(|entry| {
        let (at, slot) = recent(entry, frame, super::fresh_frames())?;
        if list.compute || !fits(slot.size, render) {
            return None;
        }
        list.hold(Box::new(Arc::clone(slot)));
        Some((at, slot.texture.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_resolve_survives_a_present_and_is_never_relabelled() {
        let recorded = 11;
        let copy = Some((recorded, Source::Scene, 42));
        assert_eq!(recent(&copy, 10, 4), None); // early gather cannot consume it
        assert_eq!(recent(&copy, 11, 4), Some((11, &42)));
        assert_eq!(recent(&copy, 12, 4), Some((11, &42)));
        assert_eq!(recent(&copy, 15, 4), Some((11, &42)));
        assert_eq!(recent(&copy, 16, 4), None);
        assert!(!newer(&copy, 10, Source::Scene));
        assert!(!newer(&Some((11, Source::Water, ())), 11, Source::WaterFallback));
        assert!(newer(&Some((11, Source::Water, ())), 12, Source::WaterFallback));
    }

    #[test]
    fn traced_grid_must_be_in_bounds_and_match_this_render() {
        let size = [1920, 1080];
        for grid in [size, [960, 540]] {
            assert_eq!(traced_size(&grid.map(|n| (n as f32).to_bits()), size), Some(grid));
            assert!(fits(grid, size));
            assert!(!fits(grid, [1280, 720]));
        }
        assert!(fits([641, 361], [1281, 721]));
        assert_eq!(traced_size(&[], size), None);
        for w in [0., -1., 1921., f32::NAN, f32::INFINITY] {
            assert_eq!(traced_size(&[w.to_bits(), 540f32.to_bits()], size), None);
        }
    }

    #[test]
    fn pressure_only_trims_a_spare_and_never_revokes_an_idle_slot() {
        let mut slots: Vec<_> = (0..4).map(Arc::new).collect();
        let busy = slots[0].clone();
        for level in [0, 1, 2, 1, 2] {
            let slot = reuse(&mut slots, level).unwrap();
            assert_ne!(slot, busy);
            assert_eq!(slots.len(), 4);
        }
        for level in [3, 4, 1, 3, 0] {
            let slot = reuse(&mut slots, level).unwrap();
            assert_ne!(slot, busy);
            assert_eq!(slots.len(), 3);
        }
        let _in_flight = slots.clone();
        assert!(reuse(&mut slots, 3).is_none());
        assert_eq!(slots.len(), 3);
    }

    #[test]
    fn a_slot_waits_for_both_lists_even_after_wrap() {
        let mut slots = [Arc::new(())];
        let producer = slots[0].clone();
        let consumer = producer.clone();
        assert_eq!(idle(&mut slots), None);
        drop(producer);
        assert_eq!(idle(&mut slots), None);
        drop(consumer);
        assert_eq!(idle(&mut slots), Some(0));
    }
}
