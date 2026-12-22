// Ported from larp-more-better v0.8.1 (GPL-3.0-or-later); the raw reflections are Beer by Foxhound's.
use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use crate::barriers::{
    self, ACCESS_COPY_SOURCE, ACCESS_INDIRECT_ARGUMENT, ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, Buffer,
    SYNC_COMPUTE_SHADING, SYNC_COPY, SYNC_EXECUTE_INDIRECT,
};
use crate::host::{HostList, host, root_param_constants, root_param_descriptor};

use super::{hit, state};

/// What the card found of one indirect dispatch: how many records it was to run, 0 where none of
/// them had groups in all three dimensions, and the number of the [`Gate`] that asked.
#[derive(Clone)]
pub(crate) struct Count {
    read: ID3D12Resource,
    at: u64,
    serial: u32,
}

impl Count {
    // The caller waits for the submission's fence before reading the allocated words.
    pub(super) fn nonempty(&self) -> Option<bool> {
        let range = D3D12_RANGE { Begin: self.at as usize, End: (self.at + SLOT) as usize };
        let mut mapped = std::ptr::null_mut();
        // SAFETY: a readback buffer that holds the slot. Unmapped with nothing written.
        unsafe {
            self.read.Map(0, Some(&range), Some(&mut mapped)).ok()?;
            let words = (!mapped.is_null())
                .then(|| mapped.cast::<u8>().add(self.at as usize).cast::<[u32; 4]>().read_unaligned());
            self.read.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            words.filter(|words| words[2] == self.serial).map(|words| words[0] != 0)
        }
    }
}

/// Bytes of one [`Count`]: the count, the zero above it that makes a predicate of both, the
/// serial, and nothing.
const SLOT: u64 = 16;
/// Counts under way at a time. A frame has some ten; one overtaken all the same is told by its
/// serial and says nothing.
const SLOTS: u32 = 4096;

/// Whether any of the records an ExecuteIndirect is about to run has work, from the very words it
/// reads. For both compilers [`crate::indirect::make_pass`] may find.
const SOURCE: &str = r#"
cbuffer Ask : register(b0) {
    uint records;
    uint stride_words;
    uint has_count;
    uint slot;
    uint serial;
};
StructuredBuffer<uint> args : register(t0);
StructuredBuffer<uint> count : register(t1);
RWStructuredBuffer<uint> found : register(u0);
[numthreads(1, 1, 1)]
void main() {
    uint n = records;
    if (has_count != 0u) {
        n = min(n, count[0]);
    }
    uint ran = 0u;
    for (uint i = 0u; i < n && ran == 0u; i++) {
        uint at = i * stride_words;
        if (args[at] != 0u && args[at + 1u] != 0u && args[at + 2u] != 0u) {
            ran = n;
        }
    }
    found[slot * 4u] = ran;
    found[slot * 4u + 1u] = 0u;
    found[slot * 4u + 2u] = serial;
    found[slot * 4u + 3u] = 0u;
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// [`SLOTS`] of [`SLOT`] bytes on the card. Always in the common state: a list promotes it.
    found: ID3D12Resource,
    read: ID3D12Resource,
    next: AtomicU32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass() -> Result<&'static Pass, &'static str> {
    static PASS: OnceLock<Result<Pass, &'static str>> = OnceLock::new();
    PASS.get_or_init(|| {
        let device = &host().ok_or("no device for the raw indirect predicate")?.device;
        let root = crate::host::root_signature_from_params(device, &[
            root_param_constants(0, 5),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
        ]).map_err(|_| "no root signature for the raw indirect predicate")?;
        let pso = crate::indirect::make_pass(device, SOURCE, &root)
            .map_err(|_| "no pipeline for the raw indirect predicate")?;
        let bytes = u64::from(SLOTS) * SLOT;
        let found = hit::make_buffer(
            device, bytes, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON,
        )?;
        let read = hit::make_buffer(
            device, bytes, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        Ok(Pass { root, pso, found, read, next: AtomicU32::new(0) })
    }).as_ref().map_err(|why| *why)
}

thread_local! {
    static CONDITION: RefCell<Option<Count>> = const { RefCell::new(None) };
    static PREDICATE: RefCell<Option<(ID3D12Resource, u64)>> = const { RefCell::new(None) };
}

pub(crate) fn condition() -> Option<Count> {
    CONDITION.with(|value| value.borrow().clone())
}

/// Records `work` so that the card runs it also where the dispatch around it had nothing to do.
pub(super) fn unpredicated(list: &HostList, work: impl FnOnce()) {
    let predicate = PREDICATE.with(|held| held.borrow().clone());
    if predicate.is_some() {
        // SAFETY: an open list.
        unsafe { list.list.SetPredication(None::<&ID3D12Resource>, 0, D3D12_PREDICATION_OP_EQUAL_ZERO) };
    }
    work();
    if let Some((predicate, at)) = &predicate {
        // SAFETY: the predicate [`Gate::run`] set, kept for good.
        unsafe { list.list.SetPredication(predicate, *at, D3D12_PREDICATION_OP_EQUAL_ZERO) };
    }
}

fn role_supported(role: Option<state::Role>, wine: bool) -> bool {
    use state::Role::*;
    match role {
        // vkd3d-proton predicates dispatches but can execute a predicated copy.
        Some(Prepass | Cull) => !wine,
        Some(Resolve | Sibling | Water | Alpha) => true,
        _ => false,
    }
}

/// Made before the first dispatch that asks.
pub(super) fn warm() -> Result<(), &'static str> {
    pass().map(|_| ())
}

pub(crate) fn supported(program: u64) -> bool {
    state::boot_mode() && role_supported(state::role_of(program), crate::vendor::runs_under_wine())
}

/// The records an ExecuteIndirect runs, as it reads them: behind any clamp of ours.
pub(crate) struct Asked<'a> {
    pub(crate) args: (&'a ID3D12Resource, u64),
    pub(crate) stride: u32,
    /// The most it runs.
    pub(crate) records: u32,
    /// Where the card says how many.
    pub(crate) count: Option<(&'a ID3D12Resource, u64)>,
}

pub(crate) struct Gate {
    found: ID3D12Resource,
    at: u64,
    count: Count,
    predicated: bool,
}

impl Gate {
    /// The count for the dispatch itself: the one the passes behind it are told of.
    pub(crate) fn count(&self) -> (&ID3D12Resource, u64) {
        (&self.found, self.at)
    }

    /// Records `run`, which the card skips where the dispatch had nothing to do. Where it cannot
    /// skip a copy ([`supported`]) all of it runs, and only [`condition`] tells.
    pub(crate) fn run(self, list: &HostList, run: impl FnOnce()) {
        let prior = CONDITION.replace(Some(self.count));
        if self.predicated {
            // D3D12 suppresses dispatches and copies when this comparison is true.
            // SAFETY: an open list; the buffer lives for good.
            unsafe { list.list.SetPredication(&self.found, self.at, D3D12_PREDICATION_OP_EQUAL_ZERO) };
            let outer = PREDICATE.replace(Some((self.found, self.at)));
            run();
            PREDICATE.replace(outer);
            // SAFETY: as above.
            unsafe { list.list.SetPredication(None::<&ID3D12Resource>, 0, D3D12_PREDICATION_OP_EQUAL_ZERO) };
        } else {
            run();
        }
        CONDITION.replace(prior);
    }
}

/// Has the card look, ahead of the dispatch, whether any record of `asked` has groups to run.
/// Binds a compute pipeline and root signature of its own: the title's are to be bound after it.
pub(crate) fn prepare(list: &HostList, asked: &Asked<'_>, predicated: bool) -> Result<Gate, &'static str> {
    let bytes = u64::from(asked.stride) * u64::from(asked.records);
    if asked.stride < 12 || !asked.stride.is_multiple_of(4) || !holds(asked.args, bytes) {
        return Err("the raw indirect argument range is invalid");
    }
    if asked.count.is_some_and(|count| !holds(count, 4)) {
        return Err("the raw indirect count range is invalid");
    }
    let pass = pass()?;
    let serial = pass.next.fetch_add(1, Relaxed).wrapping_add(1);
    let slot = serial % SLOTS;
    let at = u64::from(slot) * SLOT;
    let count = asked.count.unwrap_or(asked.args);
    let constants = [asked.records, asked.stride / 4, u32::from(asked.count.is_some()), slot, serial];
    let sources = |sync, access, found: Buffer| {
        let one = |source| Buffer::whole(sync, access, source);
        let all = [found, one(asked.args.0), one(count.0)];
        barriers::record_buffers(list, if asked.args.0 == count.0 { &all[..2] } else { &all });
    };
    let used = [SYNC_COPY | SYNC_EXECUTE_INDIRECT, ACCESS_COPY_SOURCE | ACCESS_INDIRECT_ARGUMENT];

    barriers::flush(list);
    list.mark_work();
    sources(
        [SYNC_EXECUTE_INDIRECT, SYNC_COMPUTE_SHADING], [ACCESS_INDIRECT_ARGUMENT, ACCESS_SHADER_RESOURCE],
        // Behind another gate of this list, whose slot is not this one's.
        Buffer::whole([used[0], SYNC_COMPUTE_SHADING], [used[1], ACCESS_UNORDERED_ACCESS], &pass.found),
    );
    // SAFETY: an open list, a root signature and pipeline of ours, ranges checked above, and
    // buffers that live for good or are kept below.
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(&pass.pso);
        l.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, asked.args.0.GetGPUVirtualAddress() + asked.args.1);
        l.SetComputeRootShaderResourceView(2, count.0.GetGPUVirtualAddress() + count.1);
        l.SetComputeRootUnorderedAccessView(3, pass.found.GetGPUVirtualAddress());
        l.Dispatch(1, 1, 1);
    }
    // ExecuteIndirect, SetPredication (both one sync and access) and the report take one snapshot.
    sources(
        [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], [ACCESS_SHADER_RESOURCE, ACCESS_INDIRECT_ARGUMENT],
        Buffer::whole([SYNC_COMPUTE_SHADING, used[0]], [ACCESS_UNORDERED_ACCESS, used[1]], &pass.found),
    );
    // SAFETY: as above; one slot of both buffers.
    unsafe { list.list.CopyBufferRegion(&pass.read, at, &pass.found, at, SLOT) };
    list.keep(asked.args.0);
    list.keep(count.0);
    let count = Count { read: pass.read.clone(), at, serial };
    Ok(Gate { found: pass.found.clone(), at, count, predicated })
}

fn holds((buffer, at): (&ID3D12Resource, u64), bytes: u64) -> bool {
    // SAFETY: a live buffer.
    let width = unsafe { buffer.GetDesc() }.Width;
    at.is_multiple_of(4) && at.checked_add(bytes).is_some_and(|end| end <= width)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn rrraw_indirect_supports_cull_on_native_and_not_on_vkd3d() {
        let cull_role = state::role_in(state::CULL, &[]);
        assert_eq!(cull_role, Some(state::Role::Cull));
        assert!(role_supported(cull_role, false));
        assert!(!role_supported(cull_role, true));
        assert!(role_supported(Some(state::Role::Resolve), true));
        assert!(!role_supported(None, false));
    }

    #[test]
    fn rrraw_indirect_predicate_skips_zero_gpu_counts_and_reports_nonzero() {
        use super::super::energy::{GUIDES_READ, OutputState, WriteView, tests::{Fixture, bytes_u32}};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT;

        let host = host().unwrap();
        let list = host.new_list().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let pass = f.pass(
            "RootConstants(num32BitConstants=1, b0), DescriptorTable(UAV(u0))",
            "",
            r#"
                cbuffer Location : register(b0) { uint x; };
                RWTexture2D<uint> dst : register(u0);
                [RootSignature(RS)]
                [numthreads(1, 1, 1)]
                void main() { dst[uint2(x, 0)] = 77; }
            "#,
        );
        let target = f.texture([2, 1], DXGI_FORMAT_R32_UINT, 4, &bytes_u32([11, 22]), GUIDES_READ, true);
        let upload_list = std::mem::replace(&mut f.list, list.list.clone());
        let source = words(&list, &[0u32, 2, 1, 1, 1, 1, 1, 1]);
        let mut counts = Vec::new();
        for (pixel, offset) in [(0, 0), (1, 4)] {
            let asked = Asked { args: (&source, 8), stride: 12, records: 2, count: Some((&source, offset)) };
            prepare(&list, &asked, true).unwrap().run(&list, || {
                counts.push(condition().unwrap());
                let out = WriteView::texture(&target, [2, 1], DXGI_FORMAT_R32_UINT).unwrap();
                f.dispatch(&pass, &[], &[out], &[pixel], [1, 1], OutputState::Read);
            });
        }
        assert!(condition().is_none());
        let read = f.read(&target, 4, GUIDES_READ);
        f.run_lists(&[&upload_list, &f.list]);
        assert_eq!(counts.iter().map(Count::nonempty).collect::<Vec<_>>(), [Some(false), Some(true)]);
        assert_eq!(read.u32_words(), [11, 77]);
    }

    /// `data` in a buffer that indirect arguments are read from.
    pub(crate) fn words(list: &HostList, data: &[u32]) -> ID3D12Resource {
        let host = host().unwrap();
        let bytes = 4 * data.len() as u64;
        let (upload, mapped) = host.upload_buffer(crate::hostmem::Pool::Bind, bytes).unwrap();
        // SAFETY: a mapped buffer of as many words.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), mapped.cast::<u32>(), data.len()) };
        let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let buffer = hit::make_buffer(&host.device, bytes, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, copy_dest).unwrap();
        // SAFETY: an open list and live buffers.
        unsafe {
            list.list.CopyBufferRegion(&buffer, 0, &upload, 0, bytes);
            let read = D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
            list.list.ResourceBarrier(&[crate::host::transition(&buffer, copy_dest, read)]);
        }
        list.keep(&upload);
        buffer
    }

    #[test]
    fn rrraw_indirect_counts_a_dispatch_only_with_groups_in_all_three_dimensions() {
        use super::super::energy::tests::Fixture;
        const NOTHING: u32 = 0;
        let host = host().unwrap();
        let list = host.new_list().unwrap();
        let f = Fixture::on_device(host.device.clone());
        let mut found = Vec::new();
        let mut expected = Vec::new();
        for (what, stride, records, count, args, ran) in [
            ("one with work", 3usize, 1u32, None, &[1u32, 1, 1][..], true),
            ("no x", 3, 1, None, &[NOTHING, 1, 1], false),
            ("no y", 3, 1, None, &[1, NOTHING, 1], false),
            ("no z", 3, 1, None, &[1, 1, NOTHING], false),
            ("no x, counted", 3, 1, Some(1), &[NOTHING, 1, 1], false),
            ("a count of zero", 3, 1, Some(0), &[1, 1, 1], false),
            ("the last of three", 3, 3, None, &[0, 1, 1, 1, 0, 1, 2, 3, 4], true),
            ("dimensions of different ones", 3, 3, None, &[0, 1, 1, 1, 0, 1, 1, 1, 0], false),
            ("past the count", 3, 3, Some(2), &[0, 1, 1, 1, 0, 1, 2, 3, 4], false),
            ("a count above the most", 3, 2, Some(9), &[0, 1, 1, 1, 0, 1, 2, 3, 4], false),
            ("a wide stride", 4, 2, None, &[0, 1, 1, 7, 1, 1, 1, 7], true),
            ("what lies between", 4, 2, None, &[0, 1, 1, 7, 7, 0, 1, 7], false),
        ] {
            // Not at the start of its buffer, as in the title's.
            let data: Vec<u32> = [count.unwrap_or(77), 5].into_iter().chain(args.iter().copied()).collect();
            let buffer = words(&list, &data);
            let asked = Asked {
                args: (&buffer, 8), stride: 4 * stride as u32, records, count: count.map(|_| (&buffer, 0)),
            };
            prepare(&list, &asked, false).unwrap().run(&list, || {
                assert!(PREDICATE.with(|held| held.borrow().is_none()));
                found.push((what, condition().unwrap()));
            });
            expected.push((what, Some(ran)));
        }
        let short = words(&list, &[1, 1, 1]);
        for (at, stride, records) in [(0, 12, 2), (4, 12, 1), (2, 12, 1), (0, 8, 1), (0, 14, 1)] {
            assert!(prepare(&list, &Asked { args: (&short, at), stride, records, count: None }, true).is_err());
        }
        f.run_lists(&[&list.list]);
        let found: Vec<_> = found.iter().map(|(what, count)| (*what, count.nonempty())).collect();
        assert_eq!(found, expected);
        // A slot another gate took meanwhile says nothing.
        let list = host.new_list().unwrap();
        let taken = {
            let gate = prepare(&list, &Asked { args: (&short, 0), stride: 12, records: 1, count: None }, false).unwrap();
            Count { serial: gate.count.serial.wrapping_add(SLOTS), ..gate.count }
        };
        f.run_lists(&[&list.list]);
        assert_eq!(taken.nonempty(), None);
    }
}
