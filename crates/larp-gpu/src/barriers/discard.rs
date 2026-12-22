//! Targets the title takes into use only to read them.
//!
//! The title takes some targets out of the undefined layout, with the discard
//! flag, straight into a layout its shaders read. The console's discard of a
//! compressed target leaves its metadata saying cleared, so those reads give
//! zero. D3D12 leaves the contents undefined, and where the alias pool's
//! members share memory (`crate::poolheap`) they are what other targets last
//! wrote there. The focus ability's composite is thought to read two such
//! targets while nothing is highlighted, and to show that as blocks over the
//! picture.
//!
//! Which targets those are nobody has seen, so nothing is done unless asked:
//! `LARP_DISCARD_ZERO=log` names each kind of target taken so and says whether
//! it would be picked ([`left`]), `LARP_DISCARD_ZERO=1` also clears the picked
//! to zero between the two layouts. What other lists still need of the memory
//! is not known while one is recorded. There the discard flag stands alone,
//! as it does for every write to shared memory.
//!
//! The rule follows Ki4o112's #1174, which took it from LarpCity.

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_STATE_RENDER_TARGET,
};

use super::{
    ACCESS_COPY_SOURCE, ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE, ALL_SUBRESOURCES, BARRIER_FLAG_DISCARD,
    LAYOUT_DIRECT_GENERIC_READ, LAYOUT_GENERIC_READ, LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED,
    SYNC_ALL, SYNC_RENDER_TARGET, SYNC_SPLIT, Texture, TextureRecord, resolve_subresource_layout, subresources_overlap,
    written_layout,
};
use std::sync::{Arc, Mutex};

use crate::host::HostList;
use crate::resource::HostTexture;

const TARGET: u32 = 1;
const DEPTH: u32 = 2;
/// The direct queue's own shader read layout.
const LAYOUT_DIRECT_SHADER_RESOURCE: u32 = 21;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Log,
    Clear,
}

/// `LARP_DISCARD_ZERO`: off unless `log` or `1`.
pub(super) fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LARP_DISCARD_ZERO").as_deref().map(str::trim) {
        Ok("1") => Mode::Clear,
        Ok("log") => Mode::Log,
        _ => Mode::Off,
    })
}

/// Whether title entry `r` discards what its texture held and does not hand
/// it on to be written.
pub(super) fn unwritten(r: &TextureRecord) -> bool {
    r.layout[0] == LAYOUT_UNDEFINED
        && r.flags & BARRIER_FLAG_DISCARD != 0
        && r.layout[1] != LAYOUT_UNDEFINED
        && !written_layout(r.layout[1])
}

/// Whether entry `t` hands its texture to shaders that read it, and to
/// nothing that may write it. Copies read where shaders do ([`super::side`]).
fn read_by_shaders(t: &Texture) -> bool {
    matches!(
        t.layout[1],
        LAYOUT_SHADER_RESOURCE | LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ | LAYOUT_DIRECT_SHADER_RESOURCE
    ) && t.access[1] & ACCESS_SHADER_RESOURCE != 0
        && t.access[1] & !(ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE) == 0
        && t.sync.iter().all(|s| s & SYNC_SPLIT == 0)
}

fn typeless(format: u32) -> bool {
    matches!(
        format,
        0 | 1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97
    )
}

/// Whether range `sub` names the one subresource of a texture that has one.
fn whole(sub: [u32; 6]) -> bool {
    if sub[1] == 0 {
        return sub[0] == ALL_SUBRESOURCES || sub[0] == 0;
    }
    sub[0] == 0 && sub[2] == 0 && sub[3] != 0 && sub[4] == 0 && sub[5] != 0
}

/// Why the target of entry `t` is not of the kind to clear.
fn left(compute: bool, t: &Texture, shape: [u32; 3], d: &D3D12_RESOURCE_DESC) -> Option<&'static str> {
    let flags = d.Flags.0 as u32;
    Some(if !read_by_shaders(t) {
        "not taken into use for shaders to read"
    } else if compute {
        "on a compute list, which cannot clear a target"
    } else if flags & TARGET == 0 || flags & DEPTH != 0 {
        "no colour target"
    } else if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || shape != [1; 3] || d.SampleDesc.Count > 1 {
        "not a plain 2D target of one level, slice, plane and sample"
    } else if typeless(d.Format.0 as u32) {
        "of no format of its own"
    } else if d.Width < 1280 || d.Height < 720 || d.Width <= u64::from(d.Height) {
        "not the size of a screen"
    } else if !whole(t.sub) {
        "named by a range it does not have"
    } else {
        return None;
    })
}

/// A pool texture as a barrier entry of this list names it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Said {
    /// The host texture (the title may make several at one address).
    pub(crate) texture: usize,
    pub(crate) shape: [u32; 3],
    pub(crate) sub: [u32; 6],
    /// The layout the entry leaves it in.
    pub(crate) layout: u32,
}

/// The first of `touched` that has a subresource no later entry gave up.
fn in_use(touched: &[Said]) -> Option<&Said> {
    touched.iter().find(|e| {
        (0..e.shape.iter().product::<u32>()).any(|i| {
            let entries = touched.iter().filter(|o| o.texture == e.texture).map(|o| (o.sub, o.layout));
            resolve_subresource_layout(e.shape, LAYOUT_UNDEFINED, entries, i).is_some_and(|l| l != LAYOUT_UNDEFINED)
        })
    })
}

/// An entry's place in the call's textures, and the title's texture it names.
pub(super) type Pick = (usize, usize);

/// Leaves of `picks` those to clear, and logs what became of each. `at` gives
/// an entry's host texture.
pub(super) fn pick<'a>(
    list: &HostList, textures: &[Texture], picks: &mut Vec<Pick>, at: impl Fn(usize) -> &'a Arc<HostTexture>,
) {
    let clearing = mode() == Mode::Clear;
    let mut kinds = smallvec::SmallVec::<[Kind; 4]>::new();
    picks.retain(|&(i, resource)| {
        let kind = judge(list, textures, i, resource, &at);
        let picked = kind.left.is_none();
        kinds.push(kind);
        picked
    });
    say(&kinds, picks.len() as u32, clearing);
    if !clearing {
        picks.clear();
    }
}

fn judge<'a>(
    list: &HostList, textures: &[Texture], i: usize, resource: usize, at: &impl Fn(usize) -> &'a Arc<HostTexture>,
) -> Kind {
    let (t, copy) = (&textures[i], at(i));
    // SAFETY: a plain query on a live resource.
    let d = unsafe { copy.texture.GetDesc() };
    let sharers = if copy.shares_pool() {
        crate::poolheap::sharers::of(resource, copy.alias_at())
    } else {
        Err("made with memory of its own")
    };
    let why = || {
        left(list.compute, t, copy.shape(), &d).or_else(|| (!alone(textures, i)).then_some("named twice by one call"))
    };
    let left = why().or_else(|| match &sharers {
        Err(why) => Some(*why),
        Ok(sharers) => {
            let wanted = |address: usize| address == copy.alias_at() || sharers.contains(&address);
            let mut touched = list.pool_touches(wanted);
            let others = (0..textures.len()).filter(|&j| j != i).map(|j| (at(j), &textures[j]));
            let others = others.filter(|(c, _)| c.shares_pool() && wanted(c.alias_at()));
            touched.extend(others.map(|(c, o)| c.said(o.sub, o.layout[1])));
            let own = copy.said(t.sub, 0).texture;
            in_use(&touched).map(|e| match e.texture == own {
                true => "this list used it and has not given it up",
                false => "this list has a texture sharing its memory in use",
            })
        }
    });
    Kind {
        size: [d.Width, u64::from(d.Height)],
        shape: copy.shape(),
        format: d.Format.0 as u32,
        flags: d.Flags.0 as u32,
        samples: d.SampleDesc.Count,
        to: [t.layout[1], t.access[1]],
        shared: sharers.is_ok(),
        left,
    }
}

/// A target taken from no layout into one it is not written in, as the log
/// tells them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Kind {
    size: [u64; 2],
    /// Levels, slices, planes.
    shape: [u32; 3],
    format: u32,
    flags: u32,
    samples: u32,
    /// The host layout and access it goes to.
    to: [u32; 2],
    shared: bool,
    /// Why it is not picked.
    left: Option<&'static str>,
}

/// The most kinds named in a run.
const MOST_KINDS: usize = 96;
/// The frames one line of counts covers.
const WINDOW: u64 = 120;

struct Tally {
    kinds: Vec<Kind>,
    /// The first and last frame of the window, the picks in the last one, the
    /// most in one and those in all. No frame yet if `first` is 0.
    first: u64,
    last: u64,
    now: u32,
    most: u32,
    all: u32,
}

impl Tally {
    const NEW: Tally = Tally { kinds: Vec::new(), first: 0, last: 0, now: 0, most: 0, all: 0 };

    /// Whether `kind` is to be named: once, and not past the most.
    fn new_kind(&mut self, kind: Kind) -> bool {
        let new = self.kinds.len() < MOST_KINDS && !self.kinds.contains(&kind);
        if new {
            self.kinds.push(kind);
        }
        new
    }

    /// Counts `picks` recorded in `frame` (from 1). The frames, most picks in
    /// one and picks in all of the window this ends, if it ends one. A window
    /// ends with the last frame that had a candidate.
    fn count(&mut self, frame: u64, picks: u32) -> Option<(u64, u32, u32)> {
        let frame = frame.max(self.last);
        let ended = (self.first != 0 && frame - self.first >= WINDOW)
            .then(|| (self.last - self.first + 1, self.most, self.all));
        if self.first == 0 || ended.is_some() {
            (self.first, self.last, self.now, self.most, self.all) = (frame, frame, 0, 0, 0);
        }
        if frame != self.last {
            (self.last, self.now) = (frame, 0);
        }
        self.now += picks;
        self.most = self.most.max(self.now);
        self.all += picks;
        ended
    }
}

fn say(kinds: &[Kind], picks: u32, clearing: bool) {
    static TALLY: Mutex<Tally> = Mutex::new(Tally::NEW);
    let frame = crate::frame::current().max(1);
    let mut tally = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    for &kind in kinds {
        if tally.new_kind(kind) {
            let Kind { size: [width, height], shape, format, flags, samples, to: [layout, access], shared, left } = kind;
            tracing::info!(
                frame, width, height, format, flags, samples, ?shape, layout, access, shared, clearing,
                "discarded target: undefined to a layout it is only read in, {}", left.unwrap_or("picked")
            );
            if tally.kinds.len() == MOST_KINDS {
                tracing::info!("discarded target: more kinds than these are not named");
            }
        }
    }
    if let Some((frames, most, all)) = tally.count(frame, picks) {
        let average = f64::from(all) / frames as f64;
        tracing::info!(frame, frames, most, average, clearing, "discarded targets: picks a frame");
    }
}

/// Whether no other entry of the call names a subresource of entry `i`'s.
fn alone(textures: &[Texture], i: usize) -> bool {
    let t = &textures[i];
    textures
        .iter()
        .enumerate()
        .all(|(j, o)| i == j || o.resource != t.resource || !subresources_overlap(o.sub, t.sub))
}

/// The call's entries with each of `picks` taken to RENDER_TARGET, and the
/// entries that take those on to where the title said.
fn batches(textures: &[Texture], picks: &[Pick]) -> (Vec<Texture>, Vec<Texture>) {
    let mut first = textures.to_vec();
    let then = picks
        .iter()
        .map(|&(i, _)| {
            let t = &mut first[i];
            let then = Texture {
                sync: [SYNC_RENDER_TARGET, t.sync[1]],
                access: [ACCESS_RENDER_TARGET, t.access[1]],
                layout: [LAYOUT_RENDER_TARGET, t.layout[1]],
                flags: 0,
                ..*t
            };
            // The title may have named no earlier work here, since it never
            // writes the texture. The clear does, and the memory may still
            // be in use by whatever had it before.
            t.sync = [SYNC_ALL, SYNC_RENDER_TARGET];
            t.access[1] = ACCESS_RENDER_TARGET;
            t.layout[1] = LAYOUT_RENDER_TARGET;
            then
        })
        .collect();
    (first, then)
}

/// Records the call's barriers with the textures of `picks` cleared to zero
/// on the way.
pub(super) fn record<'a>(
    list: &HostList, globals: &[super::Global], textures: &[Texture], picks: &[Pick],
    at: impl Fn(usize) -> &'a Arc<HostTexture>,
) {
    // Neither a depth texture nor a twin is written. What the list still has
    // pending goes first, and it can no longer be folded away.
    list.note_gpu_barrier_work();
    let (first, then) = batches(textures, picks);
    super::record(&list.list7, globals, &first);
    for &(i, resource) in picks {
        clear(list, resource, at(i));
    }
    super::record(&list.list7, &[], &then);
}

fn clear(list: &HostList, resource: usize, copy: &Arc<HostTexture>) {
    let Some(host) = crate::host::host() else { return };
    // Diagnostics: the texture is in this layout for the one command.
    #[cfg(feature = "diagnostics")]
    let said = super::marks(list).stated.insert(resource, Some(LAYOUT_RENDER_TARGET));
    // To the layer it is a clear like the title's own, so that no copy of
    // the texture made earlier passes for what it holds now.
    list.note_gpu_work();
    list.bump_indirect_epoch();
    list.uses(resource as crate::object::This, copy, D3D12_RESOURCE_STATE_RENDER_TARGET.0 as u32);
    #[cfg(feature = "diagnostics")]
    if let Some(said) = said {
        super::marks(list).stated.insert(resource, said);
    }
    // Its one subresource, in its own format ([`left`]).
    let rtv = host.rtv(0, Some(&copy.texture), None);
    // SAFETY: an open direct list and a fresh view of a live target the
    // barrier before this left in RENDER_TARGET.
    unsafe { list.list.ClearRenderTargetView(rtv, &[0.0; 4], None) };
}

/// On a list of the software device: the target reads zero behind the clear,
/// its neighbour in the call is untouched, and each list that clears names
/// the target as written, also when it did nothing else to it.
#[cfg(all(test, windows))]
pub(crate) fn check_clear(host: &crate::host::Host) {
    use super::{ACCESS_COMMON, ACCESS_NO_ACCESS, LAYOUT_COMMON, SYNC_ALL_SHADING, SYNC_COPY, SYNC_NONE, WHOLE};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::core::Interface;

    const TITLES: [usize; 2] = [0x5150, 0x5160];
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 1280,
        Height: 720,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let copies = [0x10000, 0x20000].map(|at| {
        let mut made: Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> = None;
        // SAFETY: plain object creation.
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
                .unwrap();
        }
        Arc::new(HostTexture::pooled_for_test(made.unwrap(), at))
    });
    let footprint = D3D12_SUBRESOURCE_FOOTPRINT { Format: desc.Format, Width: 1280, Height: 720, Depth: 1, RowPitch: 5120 };
    let size = u64::from(footprint.RowPitch * footprint.Height);
    let readbacks = [(); 2].map(|()| host.read_back_buffer(crate::hostmem::Pool::Diagnostics, size).unwrap());
    let to = |i: usize, before: [u32; 3], after: [u32; 3], flags| Texture {
        sync: [before[0], after[0]],
        access: [before[1], after[1]],
        layout: [before[2], after[2]],
        resource: copies[i].texture.as_raw(),
        sub: WHOLE,
        flags,
    };
    let common = [SYNC_ALL, ACCESS_COMMON, LAYOUT_COMMON];
    let target = [SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET, LAYOUT_RENDER_TARGET];
    let read = [SYNC_ALL_SHADING | SYNC_COPY, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, LAYOUT_GENERIC_READ];
    let undefined = [SYNC_NONE, ACCESS_NO_ACCESS, LAYOUT_UNDEFINED];
    for _ in 0..2 {
        let list = host.new_list().unwrap();
        list.note_gpu_work();
        super::record(&list.list7, &[], &[to(0, common, target, 0), to(1, common, target, 0)]);
        for copy in &copies {
            // SAFETY: an open list and a live target in RENDER_TARGET.
            unsafe { list.list.ClearRenderTargetView(host.rtv(0, Some(&copy.texture), None), &[1.0; 4], None) };
        }
        super::record(&list.list7, &[], &[to(0, target, common, 0), to(1, target, common, 0)]);
        list.for_each_wrote(|_, _| panic!("nothing is noted yet"));
        list.close();
        host.execute(&[&list]);

        let list = host.new_list().unwrap();
        let call = [to(1, common, read, 0), to(0, undefined, read, BARRIER_FLAG_DISCARD)];
        let at = |i: usize| &copies[1 - i];
        record(&list, &[], &call, &[(1, TITLES[0])], at);
        let mut wrote = Vec::new();
        list.for_each_wrote(|resource, copy| wrote.push((resource, copy.alias_at())));
        assert_eq!(wrote, [(TITLES[0], 0x10000)]);
        // The next read is another use, so nothing kept from before serves it.
        assert!(list.uses(TITLES[0] as crate::object::This, &copies[0], 0x80));
        for (copy, readback) in copies.iter().zip(&readbacks) {
            // SAFETY: an open list, live resources and a footprint of the
            // whole texture inside the buffer. The locations only borrow.
            unsafe {
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&copy.texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let into = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: footprint },
                    },
                };
                list.list.CopyTextureRegion(&into, 0, 0, 0, &from, None);
            }
        }
        super::record(&list.list7, &[], &[to(0, read, common, 0), to(1, read, common, 0)]);
        list.close();
        host.execute(&[&list]);
        for (readback, byte) in readbacks.iter().zip([0u8, 0xff]) {
            // SAFETY: the synchronous execute is over, and the map is `size` long.
            unsafe {
                host.device.GetDeviceRemovedReason().unwrap();
                let mut mapped = std::ptr::null_mut();
                readback.Map(0, None, Some(&mut mapped)).unwrap();
                let bytes = std::slice::from_raw_parts(mapped.cast::<u8>(), size as usize);
                assert!(bytes.iter().all(|&b| b == byte), "expected {byte:#x}");
                readback.Unmap(0, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        ACCESS_COMMON, ACCESS_COPY_DEST, ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS, LAYOUT_COMMON, LAYOUT_COPY_DEST,
        LAYOUT_COPY_SOURCE, LAYOUT_DEPTH_STENCIL_READ, LAYOUT_DISPLAYED, LAYOUT_RESOLVE_SOURCE,
        LAYOUT_UNORDERED_ACCESS, SYNC_NONE, SYNC_PIXEL_SHADING, WHOLE, side,
    };
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_FLAGS};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

    fn title(layout: [u32; 2], access: u32, flags: u32) -> TextureRecord {
        TextureRecord {
            sync: [SYNC_NONE, SYNC_PIXEL_SHADING],
            access: [ACCESS_NO_ACCESS, access],
            layout,
            resource: 0,
            sub: WHOLE,
            flags,
            _pad: 0,
        }
    }

    /// As the title's entry goes to the host.
    fn hosted(r: &TextureRecord) -> Texture {
        let [before, after] = [0, 1].map(|i| side(r.layout[i], r.access[i], r.sync[i], false));
        Texture {
            sync: [before.2, after.2],
            access: [before.1, after.1],
            layout: [before.0, after.0],
            resource: r.resource as *mut core::ffi::c_void,
            sub: r.sub,
            flags: r.flags,
        }
    }

    fn entry(resource: usize, sub: [u32; 6]) -> Texture {
        let r = title([LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE], ACCESS_SHADER_RESOURCE, BARRIER_FLAG_DISCARD);
        hosted(&TextureRecord { resource, sub, ..r })
    }

    fn screen() -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1920,
            Height: 1080,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT(10),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAGS(5),
            ..Default::default()
        }
    }

    #[test]
    fn only_a_discard_into_a_shaders_read_is_picked() {
        let picked = |layout, access| {
            let r = title([LAYOUT_UNDEFINED, layout], access, BARRIER_FLAG_DISCARD);
            unwritten(&r) && read_by_shaders(&hosted(&r))
        };
        for layout in [LAYOUT_SHADER_RESOURCE, LAYOUT_GENERIC_READ, LAYOUT_DIRECT_GENERIC_READ, 21] {
            assert!(picked(layout, ACCESS_SHADER_RESOURCE));
            for access in [
                ACCESS_NO_ACCESS, ACCESS_COMMON, ACCESS_COPY_SOURCE, ACCESS_UNORDERED_ACCESS,
                ACCESS_SHADER_RESOURCE | ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS,
            ] {
                assert!(!picked(layout, access), "{layout} {access:#x}");
            }
        }
        // Layouts that hold writes too, that no shader reads, and written ones.
        for layout in [
            LAYOUT_COMMON, 18, 24, LAYOUT_DISPLAYED, LAYOUT_COPY_SOURCE, LAYOUT_RESOLVE_SOURCE, LAYOUT_DEPTH_STENCIL_READ,
            LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS, LAYOUT_COPY_DEST, LAYOUT_UNDEFINED,
        ] {
            assert!(!picked(layout, ACCESS_SHADER_RESOURCE), "{layout}");
        }
        // Without the flag the title may be keeping bytes. With a layout
        // before, it keeps them.
        assert!(!unwritten(&title([LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE], ACCESS_SHADER_RESOURCE, 0)));
        let kept = title([LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE], ACCESS_SHADER_RESOURCE, BARRIER_FLAG_DISCARD);
        assert!(!unwritten(&kept));
        let mut split = entry(1, WHOLE);
        split.sync[1] |= SYNC_SPLIT;
        assert!(!read_by_shaders(&split));
    }

    #[test]
    fn only_a_screen_sized_plain_target_is_picked() {
        let t = entry(1, WHOLE);
        let d = screen();
        assert_eq!(left(false, &t, [1; 3], &d), None);
        assert_eq!(left(false, &t, [1; 3], &D3D12_RESOURCE_DESC { Width: 1280, Height: 720, ..d }), None);
        assert!(left(true, &t, [1; 3], &d).is_some());
        for shape in [[2, 1, 1], [1, 2, 1], [1, 1, 2]] {
            assert!(left(false, &t, shape, &d).is_some());
        }
        for other in [
            D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAGS(4), ..d },
            D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAGS(3), ..d },
            D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..d },
            D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 }, ..d },
            D3D12_RESOURCE_DESC { Format: DXGI_FORMAT(9), ..d },
            D3D12_RESOURCE_DESC { Width: 1024, Height: 1024, ..d },
            D3D12_RESOURCE_DESC { Width: 2048, Height: 2048, ..d },
            D3D12_RESOURCE_DESC { Width: 960, Height: 540, ..d },
        ] {
            assert!(left(false, &t, [1; 3], &other).is_some(), "{other:?}");
        }
        // The same subresource said in other ways, and ones it does not have.
        for sub in [[0; 6], [0, 1, 0, 1, 0, 1]] {
            assert_eq!(left(false, &entry(1, sub), [1; 3], &d), None);
        }
        for sub in [[1, 0, 0, 0, 0, 0], [0, 1, 0, 1, 1, 1], [0, 1, 0, 1, 0, 0], [0, 1, 1, 1, 0, 1], [1, 1, 0, 1, 0, 1]] {
            assert!(left(false, &entry(1, sub), [1; 3], &d).is_some(), "{sub:?}");
        }
    }

    #[test]
    fn a_texture_the_list_used_is_in_use_until_every_part_is_given_up() {
        let said = |texture, layout| Said { texture, shape: [1; 3], sub: WHOLE, layout };
        let used = |touched: &[Said]| in_use(touched).map(|e| e.texture);
        assert_eq!(used(&[]), None);
        // Used with no entry of this list (`HostList::pool_touches` says that
        // as the common layout), drawn or read.
        for layout in [LAYOUT_COMMON, LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ] {
            assert_eq!(used(&[said(2, layout)]), Some(2));
            assert_eq!(used(&[said(2, layout), said(2, LAYOUT_UNDEFINED)]), None);
            assert_eq!(used(&[said(2, LAYOUT_UNDEFINED), said(2, layout)]), Some(2));
            assert_eq!(used(&[said(2, layout), said(3, layout), said(2, LAYOUT_UNDEFINED)]), Some(3));
        }
        // One level given up leaves the other in use.
        let two = Said { shape: [2, 1, 1], ..said(2, LAYOUT_GENERIC_READ) };
        let level = |m| Said { sub: [m, 1, 0, 1, 0, 1], layout: LAYOUT_UNDEFINED, ..two };
        assert_eq!(used(&[two, level(0)]), Some(2));
        assert_eq!(used(&[two, level(0), level(1)]), None);
    }

    #[test]
    fn a_kind_is_named_once_and_picks_are_counted_by_the_frame() {
        let kind = |format| Kind {
            size: [1920, 1080], shape: [1; 3], format, flags: 5, samples: 1, to: [LAYOUT_GENERIC_READ, 0], shared: true,
            left: None,
        };
        let mut tally = Tally::NEW;
        assert!(tally.new_kind(kind(10)) && !tally.new_kind(kind(10)));
        assert!(tally.new_kind(Kind { shared: false, left: Some("why"), ..kind(10) }));
        assert_eq!((100..300).filter(|&f| tally.new_kind(kind(f))).count(), MOST_KINDS - 2);
        assert_eq!(tally.kinds.len(), MOST_KINDS);

        assert_eq!(tally.count(5, 2), None);
        assert_eq!(tally.count(5, 1), None);
        assert_eq!(tally.count(6, 0), None);
        // Another thread that read the frame's number earlier.
        assert_eq!(tally.count(5, 1), None);
        assert_eq!(tally.count(14, 2), None);
        // Then none for long: those frames are not in the average.
        assert_eq!(tally.count(9000, 4), Some((10, 3, 6)));
        assert_eq!(tally.count(9000 + WINDOW, 0), Some((1, 4, 4)));
    }

    #[test]
    fn the_clear_waits_for_the_memory_and_ends_where_the_title_said() {
        let other = Texture { layout: [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ], flags: 0, ..entry(1, WHOLE) };
        let picked = entry(2, WHOLE);
        let (first, then) = batches(&[other, picked], &[(1, 0)]);
        assert_eq!((first.len(), then.len()), (2, 1));
        assert_eq!((first[0].layout, first[0].sync), (other.layout, other.sync));
        assert_eq!(first[1].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!((first[1].sync, first[1].access), (
            [SYNC_ALL, SYNC_RENDER_TARGET], [ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET],
        ));
        assert_eq!(first[1].flags, BARRIER_FLAG_DISCARD);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ]);
        assert_eq!((then[0].sync, then[0].access), (
            [SYNC_RENDER_TARGET, picked.sync[1]], [ACCESS_RENDER_TARGET, picked.access[1]],
        ));
        assert_eq!((then[0].flags, then[0].resource as usize), (0, 2));
    }

    #[test]
    fn an_entry_another_one_overlaps_is_left_as_stated() {
        let mip = |m| [m, 1, 0, 1, 0, 1];
        assert!(!alone(&[entry(1, WHOLE), entry(1, mip(0))], 0));
        assert!(alone(&[entry(1, mip(0)), entry(1, mip(1)), entry(2, WHOLE)], 0));
    }
}
