//! Recovery from null objects in the title's script interpreter and entity search (Series 1.0.2.1).
//!
//! Three separate answers, each only after the title's code and the thread's own state are checked:
//!
//! 1. Handle release (title+0x3de5030, on by default). A clean-up function of script 0x6c653e50 does, once
//!    per handle, `d = this.data; if (d.handle != 0) { h = d.handle; d.handle = 0; release(h) }`. When it runs
//!    without its data, `d` is null and the first read ends the title. The whole block is matched and the
//!    script goes on where its own "handle is 0" branch goes. No call and no store of the script is lost:
//!    without data there is no handle to release. Why the data is missing is not known.
//! 2. Entity search (title+0x4aad563, on by default). The model lookup gave nothing and the search reads
//!    through it. It answers "no match" by its own exit, as its other filters do.
//! 3. Any other null read or write of the interpreter (off by default, `LARP_SCRIPT_GUARD=1`). The call the
//!    title made into the script ends as if its function had returned 0. The rest of that call is lost, so a
//!    mission can stay incomplete, and a save made afterwards keeps that. For tests on a copy of a save.
//!
//! `LARP_SCRIPT_GUARD=0` turns all three off.
//!
//! The idea of ending the call and the interpreter's frame layout come from clancy-larp by ka1qux (commits
//! c1b11e4a1 and 14749f486, crates/clancy-loader/src/script_vm.rs and hooks.rs), the entity search answer from
//! the LinkoArts fork of larp. Both are GPL-3.0-or-later. This version leaves by the interpreter's own return,
//! and uses the TLS slot the title really has here. Its byte checks skip the TLS loads the loader rewrites.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_RECORD, WriteProcessMemory};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::script_report::{
    INTERPRETER, LOAD_CODE, LOAD_RVA, NULL_PAGES, TITLE_HASH, read, script, word,
};

/// The interpreter's branch: goes on with the instruction at `rsi + rcx`.
const BRANCH_RVA: usize = 0x3de7e32;
const BRANCH_CODE: &[u8] = &[
    0x4c, 0x8d, 0x7c, 0x0e, 0x02, 0x48, 0x8d, 0x04, 0x0e, 0xc4, 0xc1, 0x7b, 0x10, 0x07, 0x48, 0x89, 0xc6, 0xe9,
    0x03, 0xa8, 0xff, 0xff,
];

const RELEASE_PROGRAM: u32 = 0x6c65_3e50;
/// The encoded script block that releases one handle. [`LOCAL_AT`] and [`FIELD_AT`] differ per handle.
const RELEASE_BLOCK: [u8; 50] = [
    0x03, 0x8b, 0xd5, 0xa0, 0x87, 0x7b, 0x7d, 0x93, 0xb1, 0x6d, 0x7d, 0x81, 0xf7, 0xd2, 0xdd, 0x0b, 0x81, 0xf7,
    0xd2, 0xe2, 0x48, 0x7c, 0x94, 0xd7, 0x32, 0x58, 0xdc, 0x32, 0x7b, 0x7d, 0x93, 0xb1, 0xdd, 0x0b, 0x9e, 0x12,
    0xdc, 0x32, 0x7b, 0x7d, 0x93, 0xb1, 0x1f, 0xcd, 0xa5, 0xd9, 0x5b, 0x22, 0xa4, 0xd0,
];
const LOCAL_AT: [usize; 3] = [5, 28, 38];
const FIELD_AT: [usize; 3] = [8, 31, 41];
/// Where `rsi` is in the block at the faulting load.
const LOAD_AT: usize = 11;

const ENTITY_RVA: usize = 0x4aad563;
/// `mov rcx,[r14+8]` and the call after it.
const ENTITY_CODE: &[u8] = &[0x49, 0x8b, 0x4e, 0x08, 0xe8, 0x14, 0x8d, 0x30, 0x00];
const NO_MATCH_RVA: usize = 0x4aad5e9;
/// `xor ebp,ebp; mov eax,ebp; add rsp,0x78`: the search's exit with "no match".
const NO_MATCH_CODE: &[u8] = &[0x31, 0xed, 0x89, 0xe8, 0x48, 0x83, 0xc4, 0x78];

/// The interpreter's return of one value, with `rbp` = the script thread.
const RETURN_RVA: usize = 0x3de6d1e;
/// What ending a call relies on. No TLS load (`mov r64, gs:[0x58]`) is in it: the loader rewrites those.
const CALL_CODE: &[(usize, &[u8])] = &[
    // The interpreter's frame, and the state it asks for.
    (0x3de255c, &[0x48, 0x81, 0xec, 0xd8, 0x04, 0, 0]),
    (0x3de256c, &[0x80, 0x79, 0x10, 0x01]),
    // Both callers.
    (0x3de2054, &[0x4d, 0x89, 0xa6, 0x78, 0x14, 0, 0]),
    (0x5188f, &[0x88, 0x5e, 0x10]),
    // The return: result, stack, locals and frame, then the state "returned".
    (
        RETURN_RVA,
        &[
            0x48, 0x8b, 0x45, 0x48, 0x48, 0x8b, 0x8d, 0x90, 0, 0, 0, 0x48, 0x8b, 0x40, 0x10, 0x48, 0x8b, 0x49, 0xf8,
            0x48, 0x89, 0x08,
        ],
    ),
    (0x3de7d62, &[0xc6, 0x45, 0x10, 0x02, 0xc5, 0xf8, 0x77]),
    // The call list's depth, where a return and a call use it.
    (0x3de7c67, &[0x48, 0x8b, 0x00, 0x48, 0x63, 0x80, 0x30, 0x0f, 0, 0]),
    (0x3de24b1, &[0x8d, 0x48, 0x01, 0x48, 0x8b, 0x12, 0x89, 0x8a, 0x30, 0x0f, 0, 0]),
];
/// The size of a script frame, and the title's call list (its depth limit).
const FRAME: usize = 0x38;
const MOST_CALLS: usize = 0x80;

/// The mapped image, or 0 if it is not the known one or the guard is off.
static GUARDED_BASE: AtomicUsize = AtomicUsize::new(0);
static END_CALLS: AtomicBool = AtomicBool::new(false);
static RECOVERED: AtomicUsize = AtomicUsize::new(0);

/// Arms the recovery for the known image. `end_calls` adds the third answer above. Call before running title
/// code, with the original title hash and mapped base.
pub fn enable_script_guard(hash: &str, base: usize, end_calls: bool) -> bool {
    let on = hash == TITLE_HASH
        && base != 0
        && has(base, LOAD_RVA, &LOAD_CODE)
        && has(base, BRANCH_RVA, BRANCH_CODE)
        && has(base, ENTITY_RVA, ENTITY_CODE)
        && has(base, NO_MATCH_RVA, NO_MATCH_CODE)
        && CALL_CODE.iter().all(|&(rva, code)| has(base, rva, code));
    END_CALLS.store(on && end_calls, Ordering::Relaxed);
    GUARDED_BASE.store(if on { base } else { 0 }, Ordering::Relaxed);
    on
}

/// Whether the image has `code` at `rva`.
fn has(base: usize, rva: usize, code: &[u8]) -> bool {
    let Some(at) = base.checked_add(rva) else { return false };
    code.iter().enumerate().all(|(i, &byte)| at.checked_add(i).and_then(read) == Some([byte]))
}

fn write<const N: usize>(address: usize, bytes: [u8; N]) -> bool {
    let mut copied = 0;
    // SAFETY: the OS checks the destination range; the source is a live N-byte array.
    let ok = unsafe {
        WriteProcessMemory(GetCurrentProcess(), address as *const _, bytes.as_ptr().cast(), N, &mut copied)
    };
    ok != 0 && copied == N
}

/// Whether the word at `address` can be written: puts back what is there. Only for this thread's own data.
fn writable(address: usize) -> bool {
    read::<8>(address).is_some_and(|now| write(address, now))
}

/// For the exception handler: `true` if `ctx` now goes on past the fault.
pub(crate) fn recover(fault: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    let base = GUARDED_BASE.load(Ordering::Relaxed);
    if base == 0 || !null_access(fault, ctx) {
        return false;
    }
    let rva = (ctx.Rip as usize).wrapping_sub(base);
    let (id, at) = if INTERPRETER.contains(&rva) { script(ctx).unwrap_or_default() } else { (0, 0) };
    let what = if skip_release(base, fault, ctx) {
        "a script released handles of an object that is not there: skipped, as for no handles"
    } else if no_match(base, fault, ctx) {
        "an entity search met a model that is not there: answered with no match"
    } else if END_CALLS.load(Ordering::Relaxed)
        && tls_block().is_some_and(|tls| end_call(base, ctx, tls).is_some())
    {
        "a script used an object that is not there: its call ended with 0, the mission may stay incomplete"
    } else {
        return false;
    };
    // The first eight, then the 16th, 32nd...
    let times = RECOVERED.fetch_add(1, Ordering::Relaxed) + 1;
    if times <= 8 || times.is_power_of_two() {
        tracing::warn!(
            title = format_args!("+{rva:#x}"),
            address = format_args!("{:#x}", fault.ExceptionInformation[1]),
            script = format_args!("{id:#010x}"),
            at = format_args!("{at:#x}"),
            times,
            "script guard: {what}"
        );
    }
    true
}

/// A read or write of an address no object can have, by the instruction `ctx` is at.
fn null_access(fault: &EXCEPTION_RECORD, ctx: &CONTEXT) -> bool {
    fault.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && fault.ExceptionFlags == 0
        && fault.NumberParameters == 2
        && fault.ExceptionInformation[0] <= 1
        && fault.ExceptionInformation[1] < NULL_PAGES
        && fault.ExceptionAddress as usize == ctx.Rip as usize
}

/// The first answer: the script takes its own branch past the release of one handle.
fn skip_release(base: usize, fault: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    let address = fault.ExceptionInformation[1];
    if ctx.Rip as usize != base + LOAD_RVA
        || fault.ExceptionInformation[0] != 0
        || !script(ctx).is_some_and(|(id, _)| id == RELEASE_PROGRAM)
        || !(ctx.Rsi as usize)
            .checked_sub(LOAD_AT)
            .and_then(read::<50>)
            .is_some_and(|block| releases(&block, address))
    {
        return false;
    }
    // The load's address is the only value the block has on the script's stack.
    let Some(top) = word(ctx.R13 as usize).and_then(|top| top.checked_sub(8)) else { return false };
    if word(top) != Some(address) || !write(ctx.R13 as usize, top.to_le_bytes()) {
        return false;
    }
    ctx.Rcx = (RELEASE_BLOCK.len() - LOAD_AT) as u64;
    ctx.Rip = (base + BRANCH_RVA) as u64;
    true
}

/// Whether `block` releases the handle whose address is `address` in a null object.
fn releases(block: &[u8; 50], address: usize) -> bool {
    let (local, field) = (block[LOCAL_AT[0]], block[FIELD_AT[0]]);
    let mut want = RELEASE_BLOCK;
    for at in LOCAL_AT {
        want[at] = local;
    }
    for at in FIELD_AT {
        want[at] = field;
    }
    // An instruction's first operand byte, decoded. A field starts after the object's 8-byte header.
    let offset = (field ^ 0x85).wrapping_mul(0x6d);
    *block == want && usize::from(offset) + 8 == address
}

/// The second answer: nothing is held at the fault, so the search can leave by its own exit.
fn no_match(base: usize, fault: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    if ctx.Rip as usize != base + ENTITY_RVA || ctx.R14 != 0 || fault.ExceptionInformation[..2] != [0, 8] {
        return false;
    }
    ctx.Rip = (base + NO_MATCH_RVA) as u64;
    true
}

/// The title's TLS block of this thread.
fn tls_block() -> Option<usize> {
    let index = crate::tls::title_tls_index()? as usize;
    let array: usize;
    // SAFETY: the thread's TLS array pointer, a plain load.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags))
    };
    word(array.checked_add(index * 8)?).filter(|&block| block != 0)
}

/// The third answer: drops the script's inner calls, then has the interpreter return 0 from the function the
/// title called. Returns how many calls ended, or `None` with nothing changed if any part is not as expected.
fn end_call(base: usize, ctx: &mut CONTEXT, tls: usize) -> Option<usize> {
    if !INTERPRETER.contains(&(ctx.Rip as usize).wrapping_sub(base)) {
        return None;
    }
    let rsp = ctx.Rsp as usize;
    let slot = |offset: usize| word(rsp.checked_add(offset)?);
    let thread = slot(0x58)?;
    let stack = thread.checked_add(0x90)?;
    if slot(0x70)? != stack
        || read::<1>(thread + 0x10)? != [1] // running
        || slot(0x518)? != base + 0x3de2054
        || slot(0x588)? != base + 0x5188f
    {
        return None;
    }
    // The current frame and the one the title's call made. Its arguments start where the caller takes results.
    let (frame, first) = (word(thread + 0x48)?, word(thread + 0x50)?);
    let above = frame.checked_sub(first)?;
    let inner = above / FRAME;
    let result = word(first.checked_add(0x10)?)?;
    if above % FRAME != 0 || inner >= MOST_CALLS || result != slot(0x510)? || result > word(stack)? {
        return None;
    }
    // The title's list of script calls: one entry per frame. A list that has overflowed is left alone.
    let depth_at = tls.checked_add(0xf30)?;
    let depth = u32::from_le_bytes(read(depth_at)?) as usize;
    if depth <= inner || depth > MOST_CALLS || read::<4>(tls + 0xf34)? != [0; 4] {
        return None;
    }
    let entry = |n: usize| tls + 0xb28 + n * 8;
    let dropped = depth - inner + 1..=depth;
    if ![result, stack, thread + 0x48, depth_at].into_iter().all(writable)
        || !dropped.clone().all(|n| writable(entry(n)))
    {
        return None;
    }
    // Every write below was just made with the old value.
    for n in dropped {
        write(entry(n), [0u8; 8]);
    }
    write(depth_at, ((depth - inner) as u32).to_le_bytes());
    write(result, [0u8; 8]);
    write(stack, (result + 8).to_le_bytes());
    write(thread + 0x48, first.to_le_bytes());
    ctx.Rbp = thread as u64;
    ctx.Rip = (base + RETURN_RVA) as u64;
    Some(inner + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The block for the second handle, as three players' reports have it.
    const SECOND: [u8; 50] = [
        0x03, 0x8b, 0xd5, 0xa0, 0x87, 0xe6, 0x7d, 0x93, 0x4d, 0x6d, 0x7d, 0x81, 0xf7, 0xd2, 0xdd, 0x0b, 0x81, 0xf7,
        0xd2, 0xe2, 0x48, 0x7c, 0x94, 0xd7, 0x32, 0x58, 0xdc, 0x32, 0xe6, 0x7d, 0x93, 0x4d, 0xdd, 0x0b, 0x9e, 0x12,
        0xdc, 0x32, 0xe6, 0x7d, 0x93, 0x4d, 0x1f, 0xcd, 0xa5, 0xd9, 0x5b, 0x22, 0xa4, 0xd0,
    ];

    fn image() -> Vec<u8> {
        let mut image = vec![0u8; NO_MATCH_RVA + 64];
        let parts = [
            (LOAD_RVA, &LOAD_CODE[..]),
            (BRANCH_RVA, BRANCH_CODE),
            (ENTITY_RVA, ENTITY_CODE),
            (NO_MATCH_RVA, NO_MATCH_CODE),
        ];
        for (rva, code) in parts.into_iter().chain(CALL_CODE.iter().copied()) {
            image[rva..rva + code.len()].copy_from_slice(code);
        }
        image
    }

    fn fault(rip: usize, kind: usize, address: usize) -> (EXCEPTION_RECORD, CONTEXT) {
        // SAFETY: the Windows structs contain integral fields, pointers and byte arrays.
        let (mut fault, mut ctx): (EXCEPTION_RECORD, CONTEXT) = unsafe { std::mem::zeroed() };
        fault.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        fault.ExceptionAddress = rip as *mut _;
        fault.NumberParameters = 2;
        fault.ExceptionInformation[0] = kind;
        fault.ExceptionInformation[1] = address;
        ctx.Rip = rip as u64;
        (fault, ctx)
    }

    #[test]
    fn arms_only_for_the_known_code() {
        let mut image = image();
        let base = image.as_ptr() as usize;
        assert!(!enable_script_guard("other image", base, true));
        assert!(!enable_script_guard(TITLE_HASH, 0, true));
        image[RETURN_RVA] ^= 1;
        assert!(!enable_script_guard(TITLE_HASH, base, true));
        image[RETURN_RVA] ^= 1;
        assert!(enable_script_guard(TITLE_HASH, base, false));

        // Armed: an entity search without a model goes to its exit, anything else is left alone.
        let (record, mut ctx) = fault(base + ENTITY_RVA, 0, 8);
        ctx.R14 = 1;
        assert!(!recover(&record, &mut ctx));
        ctx.R14 = 0;
        assert!(recover(&record, &mut ctx));
        assert_eq!(ctx.Rip as usize, base + NO_MATCH_RVA);
        let (record, mut ctx) = fault(base + ENTITY_RVA, 0, 0x10);
        assert!(!recover(&record, &mut ctx));
        let (record, mut ctx) = fault(base + ENTITY_RVA, 0, NULL_PAGES);
        assert!(!recover(&record, &mut ctx));
        assert!(!enable_script_guard("other image", base, true));
        let (record, mut ctx) = fault(base + ENTITY_RVA, 0, 8);
        assert!(!recover(&record, &mut ctx));
    }

    #[test]
    fn a_release_without_data_takes_the_scripts_own_branch() {
        let base = 0x1_4000_0000;
        let mut code = [RELEASE_BLOCK, SECOND].concat();
        let start = code.as_ptr() as usize;
        let mut program = [0usize; 30];
        program[0x10 / 8] = RELEASE_PROGRAM as usize;
        program[0xe8 / 8] = start;
        let mut frame = [0usize; 12];
        frame[0x50 / 8] = program.as_ptr() as usize;
        let mut values = [7usize, 0x2c];
        let mut top = values.as_mut_ptr_range().end as usize;
        let full = top;
        let top_at = &raw mut top;
        let run = |block: usize, address: usize| {
            let (record, mut ctx) = fault(base + LOAD_RVA, 0, address);
            ctx.Rsp = frame.as_ptr() as u64;
            ctx.R13 = top_at as u64;
            ctx.Rsi = (start + block * RELEASE_BLOCK.len() + LOAD_AT) as u64;
            // SAFETY: `top` and `values` outlive the closure; the recovery reads and writes them by address.
            unsafe {
                top_at.write_volatile(full);
                ((full - 8) as *mut usize).write_volatile(address);
            }
            let done = skip_release(base, &record, &mut ctx);
            // SAFETY: as above.
            (done, ctx.Rip as usize - base, ctx.Rsi + ctx.Rcx, unsafe { top_at.read_volatile() })
        };
        let next = |block: usize| (start + (block + 1) * RELEASE_BLOCK.len()) as u64;
        assert_eq!(run(0, 0x2c), (true, BRANCH_RVA, next(0), full - 8));
        assert_eq!(run(1, 0x30), (true, BRANCH_RVA, next(1), full - 8));
        // Another field than the block's, and an object that is there.
        assert!(!run(0, 0x30).0);
        assert_eq!(run(1, 0x2c).3, full);
        // Any other byte of the block, and another script.
        for at in 0..RELEASE_BLOCK.len() {
            code[at] ^= 1;
            let block: [u8; 50] = code[..50].try_into().unwrap();
            assert!(!releases(&block, 0x2c), "{at}");
            code[at] ^= 1;
        }
        program[0x10 / 8] ^= 1;
        let (record, mut ctx) = fault(base + LOAD_RVA, 0, 0x2c);
        ctx.Rsp = frame.as_ptr() as u64;
        ctx.R13 = top_at as u64;
        ctx.Rsi = (start + LOAD_AT) as u64;
        assert!(!skip_release(base, &record, &mut ctx));
    }

    /// A script thread three calls deep, laid out as the interpreter has it.
    struct Deep {
        base: usize,
        rsp: Vec<usize>,
        thread: Vec<usize>,
        frames: Vec<usize>,
        values: Vec<usize>,
        tls: Vec<u32>,
    }

    impl Deep {
        fn new() -> Self {
            let base = 0x1_4000_0000;
            let mut deep = Self {
                base,
                rsp: vec![0; 0x590 / 8],
                thread: vec![0; 0x98 / 8],
                frames: vec![0; 4 * FRAME / 8],
                values: vec![9; 16],
                tls: vec![0; 0xf40 / 4],
            };
            let (thread, frames) = (deep.thread.as_ptr() as usize, deep.frames.as_ptr() as usize);
            let values = deep.values.as_ptr() as usize;
            deep.rsp[0x58 / 8] = thread;
            deep.rsp[0x70 / 8] = thread + 0x90;
            deep.rsp[0x510 / 8] = values + 2 * 8;
            deep.rsp[0x518 / 8] = base + 0x3de2054;
            deep.rsp[0x588 / 8] = base + 0x5188f;
            deep.thread[0x10 / 8] = 1;
            deep.thread[0x48 / 8] = frames + 3 * FRAME;
            deep.thread[0x50 / 8] = frames + FRAME;
            deep.thread[0x90 / 8] = values + 12 * 8;
            deep.frames[(FRAME + 0x10) / 8] = values + 2 * 8;
            for n in 1..=5 {
                deep.tls[(0xb28 + n * 8) / 4] = n as u32;
            }
            deep.tls[0xf30 / 4] = 5;
            deep
        }

        fn end(&mut self) -> (Option<usize>, CONTEXT) {
            let (_, mut ctx) = fault(self.base + 0x3de5f4f, 1, 0x10);
            ctx.Rsp = self.rsp.as_ptr() as u64;
            let tls = self.tls.as_mut_ptr() as usize;
            (end_call(self.base, &mut ctx, tls), ctx)
        }
    }

    #[test]
    fn a_call_ends_through_the_interpreters_own_return() {
        let mut deep = Deep::new();
        let (ended, ctx) = deep.end();
        assert_eq!(ended, Some(3));
        assert_eq!(ctx.Rip as usize, deep.base + RETURN_RVA);
        assert_eq!(ctx.Rbp as usize, deep.thread.as_ptr() as usize);
        let values = deep.values.as_ptr() as usize;
        // The title's frame is current again, with 0 as the one value on the stack; the return takes that off.
        assert_eq!(deep.thread[0x48 / 8], deep.thread[0x50 / 8]);
        assert_eq!(deep.thread[0x90 / 8], values + 3 * 8);
        assert_eq!(deep.thread[0x10 / 8], 1);
        assert_eq!(deep.values[..4], [9, 9, 0, 9]);
        let calls: Vec<u32> = (1..=5).map(|n| deep.tls[(0xb28 + n * 8) / 4]).collect();
        assert_eq!(calls, [1, 2, 3, 0, 0]);
        assert_eq!(deep.tls[0xf30 / 4], 3);
    }

    #[test]
    fn a_call_that_does_not_check_is_left_alone() {
        let spoil: [fn(&mut Deep); 10] = [
            |d| d.rsp[0x58 / 8] = 0,
            |d| d.rsp[0x70 / 8] += 8,
            |d| d.rsp[0x510 / 8] += 8,
            |d| d.rsp[0x518 / 8] += 1,
            |d| d.rsp[0x588 / 8] += 1,
            |d| d.thread[0x10 / 8] = 2,
            |d| d.thread[0x48 / 8] += 8,
            |d| d.thread[0x90 / 8] = d.values.as_ptr() as usize,
            |d| d.tls[0xf30 / 4] = 2,
            |d| d.tls[0xf34 / 4] = 1,
        ];
        for (n, spoil) in spoil.into_iter().enumerate() {
            let mut deep = Deep::new();
            spoil(&mut deep);
            let before = (deep.thread.clone(), deep.values.clone(), deep.tls.clone());
            let (ended, ctx) = deep.end();
            assert_eq!(ended, None, "{n}");
            assert_eq!(ctx.Rip as usize, deep.base + 0x3de5f4f);
            assert_eq!((deep.thread, deep.values, deep.tls), before, "{n}");
        }
    }
}
