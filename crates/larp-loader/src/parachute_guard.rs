//! Opt-in recovery for script calls on an object that isn't there (Series 1.0.2.1).
//! The parachute stage can clear its optional object before one unchecked virtual call.
//! The catering delivery (skuza-oss/vodka #3573) makes several when its cutscene starts.
//! Other exceptions continue through the ordinary crash diagnostics.

use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, EXCEPTION_RECORD, ReadProcessMemory, WriteProcessMemory,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const TITLE_HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const FAULT_RVA: usize = 0x3de5cea;
const DISPATCH_RVA: usize = 0x3de5e47;
const FAULT_CODE: [u8; 9] = [0x49, 0x8b, 0x3f, 0x48, 0x89, 0xf9, 0xc5, 0xf8, 0x77];
const DISPATCH_CODE: [u8; 12] = [
    0x4c, 0x8d, 0x25, 0xb2, 0xda, 0x76, 0x02, 0xe9, 0xd2, 0x37, 0, 0,
];

// The interpreter can also reach this same native load from unrelated scripts.
// Require the captured continuation and, for catering, the entire preceding call.
struct Call {
    program: u32,
    method_type: u64,
    next_pc: usize,
    next_code: [u8; 8],
    instruction: Option<[u8; INSTRUCTION]>,
    method_slot: u64,
    args: usize,
    known: &'static [usize],
}

const INSTRUCTION: usize = 6;
const CALLS: [Call; 3] = [
    Call {
        program: 0x3f825ed2,
        method_type: 0x82a6,
        next_pc: 0x1d31e,
        next_code: [0x20, 0xa6, 0xc7, 0x7a, 0x08, 0xb2, 0xc9, 0xbd],
        instruction: None,
        method_slot: 40,
        args: 3,
        known: &[0x863939b8, 1],
    },
    Call {
        program: 0xa06a51d6,
        method_type: 0x7eec,
        next_pc: 0x11a29,
        next_code: [0x57, 0x14, 0x45, 0x4c, 0xcb, 0x94, 0xa7, 0xb6],
        instruction: Some([0x68, 0x40, 0x7c, 0x88, 0x11, 0x9e]),
        method_slot: 8,
        args: 5,
        known: &[],
    },
    Call {
        program: 0xa06a51d6,
        method_type: 0x7eec,
        next_pc: 0x11a90,
        next_code: [0x80, 0x1e, 0x03, 0x8b, 0x85, 0x7b, 0xe1, 0xa8],
        instruction: Some([0x68, 0x40, 0x11, 0x88, 0x11, 0xde]),
        method_slot: 72,
        args: 4,
        known: &[],
    },
];
const SLOT_BYTES: usize = size_of::<u64>();

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
/// Recoveries so far, and how many of them are logged.
static RECOVERED: AtomicUsize = AtomicUsize::new(0);
const LOGGED: usize = 8;

/// Enables the recovery of the captured [`CALLS`] for one mapped Series 1.0.2.1 image.
/// Call before running title code, with the original title hash and mapped base.
pub fn enable_parachute_guard(hash: &str, base: usize) -> bool {
    let enabled = hash == TITLE_HASH && matches_image(base);
    TITLE_BASE.store(if enabled { base } else { 0 }, Ordering::Relaxed);
    enabled
}

fn matches_image(base: usize) -> bool {
    base != 0
        && base.checked_add(FAULT_RVA).and_then(read) == Some(FAULT_CODE)
        && base.checked_add(DISPATCH_RVA).and_then(read) == Some(DISPATCH_CODE)
}

fn read<const N: usize>(address: usize) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    let mut copied = 0;
    // SAFETY: the OS checks the source range. The destination is a live N-byte array.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const _,
            bytes.as_mut_ptr().cast(),
            N,
            &mut copied,
        )
    };
    (ok != 0 && copied == N).then_some(bytes)
}

fn word(base: usize, offset: usize) -> Option<usize> {
    Some(usize::from_le_bytes(read(base.checked_add(offset)?)?))
}

/// The VM, its stack's top with the arguments behind the object dropped, and where in the
/// script the call is, if the fault is one of `call`'s.
fn matched_call(call: &Call, ctx: &CONTEXT) -> Option<(usize, usize, usize)> {
    let program = word(ctx.Rsp as usize, 0x50)?;
    let vm = word(ctx.Rsp as usize, 0x58)?;
    let stack_pointer = vm.checked_add(0x90)?;
    if stack_pointer != ctx.R13 as usize
        || !stack_pointer.is_multiple_of(SLOT_BYTES)
        || read::<4>(program.checked_add(0x10)?)? != call.program.to_le_bytes()
    {
        return None;
    }
    let code = word(program, 0xe8)?;
    let pc = ctx.Rsi as usize;
    let frame = word(vm, 0x48)?;
    if word(frame, 0)? != pc {
        return None;
    }
    let count = ctx.R14 as usize;
    if code.checked_add(call.next_pc)? != pc
        || read::<8>(pc)? != call.next_code
        || ctx.Rbp != call.method_slot
        || count != call.args
    {
        return None;
    }
    if let Some(bytes) = call.instruction
        && read::<INSTRUCTION>(pc.checked_sub(INSTRUCTION)?)? != bytes
    {
        return None;
    }
    let top = word(stack_pointer, 0)?;
    let args = top.checked_sub(count * SLOT_BYTES)?;
    if !args.is_multiple_of(SLOT_BYTES) || word(args, 0)? != 0 {
        return None;
    }
    for (i, &known) in call.known.iter().enumerate() {
        if word(args, (1 + i) * SLOT_BYTES)? != known {
            return None;
        }
    }
    // The absent object's zero is already the result the script goes on with.
    Some((vm, args + SLOT_BYTES, pc.checked_sub(code)?))
}

pub(crate) fn recover(fault: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    let base = TITLE_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return false;
    }
    recover_for(base, fault, ctx)
}

fn recover_for(base: usize, fault: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    if fault.ExceptionCode != EXCEPTION_ACCESS_VIOLATION
        || fault.ExceptionFlags != 0
        || fault.NumberParameters != 2
        || fault.ExceptionInformation[..2] != [0, 0]
        || base.checked_add(FAULT_RVA) != Some(ctx.Rip as usize)
        || fault.ExceptionAddress as usize != ctx.Rip as usize
        || ctx.R15 != 0
        || !matches_image(base)
    {
        return false;
    }
    let Some((call, (vm, top, place))) = CALLS
        .iter()
        .filter(|call| ctx.Rbx == call.method_type)
        .find_map(|call| Some((call, matched_call(call, ctx)?)))
    else {
        return false;
    };

    let mut copied = 0;
    // SAFETY: the OS checks the destination. matched_call verified that it is the
    // faulting VM's stack pointer. The write only drops the args behind the object.
    let ok = unsafe {
        WriteProcessMemory(
            GetCurrentProcess(),
            ctx.R13 as *mut _,
            (&top as *const usize).cast(),
            SLOT_BYTES,
            &mut copied,
        )
    };
    if ok == 0 || copied != SLOT_BYTES {
        return false;
    }

    let method = ctx.Rbp;
    // Resume the interpreter at its post-call dispatch. The script already
    // defines the branch for this result, which handles the unavailable object.
    ctx.Rbp = vm as u64;
    ctx.Rdi = ctx.R14 * SLOT_BYTES as u64;
    ctx.Rip = (base + DISPATCH_RVA) as u64;
    // The faulting thread is in the title's interpreter, so it can't hold a lock of the
    // log itself. A script that tries again every frame must not fill the log, though.
    let times = RECOVERED.fetch_add(1, Ordering::Relaxed) + 1;
    if times <= LOGGED {
        tracing::warn!(
            script = format_args!("{:#010x}", call.program),
            at = format_args!("{:#x}", place),
            slot = method,
            times,
            "script call on an absent object: answered with 0, where the title would have ended{}",
            if times == LOGGED { " (not logged again)" } else { "" }
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The calls in the crash reports: the parachute stage's, and the catering delivery's
    /// two (#3573; the second from #3887, with the first answered).
    struct Captured {
        call: usize,
        next_pc: usize,
        instruction: [u8; INSTRUCTION],
        next_code: [u8; 8],
        slot: u64,
        args: Vec<usize>,
    }

    fn captured() -> [Captured; 3] {
        let catering = |next_pc, instruction, next_code, slot, args| Captured {
            call: if next_pc == 0x11a29 { 1 } else { 2 },
            next_pc,
            instruction,
            next_code,
            slot,
            args,
        };
        [
            Captured {
                call: 0,
                next_pc: 0x1d31e,
                instruction: [0; INSTRUCTION],
                next_code: [0x20, 0xa6, 0xc7, 0x7a, 0x08, 0xb2, 0xc9, 0xbd],
                slot: 40,
                args: vec![0x863939b8, 1],
            },
            catering(
                0x11a29,
                [0x68, 0x40, 0x7c, 0x88, 0x11, 0x9e],
                [0x57, 0x14, 0x45, 0x4c, 0xcb, 0x94, 0xa7, 0xb6],
                8,
                vec![0x700, 0x701, 0x702, 0x703],
            ),
            catering(
                0x11a90,
                [0x68, 0x40, 0x11, 0x88, 0x11, 0xde],
                [0x80, 0x1e, 0x03, 0x8b, 0x85, 0x7b, 0xe1, 0xa8],
                72,
                vec![0x700, 0x701, 0x702],
            ),
        ]
    }

    #[test]
    fn recovers_only_the_captured_calls() {
        // One test: the enabled image is the process's.
        for case in captured() {
            recovers_only(case);
        }
    }

    fn recovers_only(case: Captured) {
        let call = &CALLS[case.call];
        let other = &CALLS[usize::from(case.call == 0)];
        let offset = DISPATCH_RVA - FAULT_RVA;
        let mut image = vec![0u8; offset + DISPATCH_CODE.len()];
        image[..FAULT_CODE.len()].copy_from_slice(&FAULT_CODE);
        image[offset..].copy_from_slice(&DISPATCH_CODE);
        let base = image.as_ptr() as usize - FAULT_RVA;
        assert!(!enable_parachute_guard("other image", base));
        assert!(!enable_parachute_guard(TITLE_HASH, usize::MAX));
        assert!(matches_image(base));
        let mut code = vec![0; case.next_pc + case.next_code.len()];
        code[case.next_pc - INSTRUCTION..case.next_pc].copy_from_slice(&case.instruction);
        code[case.next_pc..].copy_from_slice(&case.next_code);
        let pc = code.as_ptr() as usize + case.next_pc;
        let mut program = [0usize; 30];
        program[0x10 / SLOT_BYTES] = call.program as usize;
        program[0xe8 / SLOT_BYTES] = code.as_ptr() as usize;
        let mut vm = [0usize; 19];
        // Something of the script's, the absent object, and the arguments behind it.
        let args = 1 + case.args.len();
        let mut stack = vec![123usize, 0];
        stack.extend(&case.args);
        let kept = stack.clone();
        let stack_top = stack.as_mut_ptr().wrapping_add(stack.len()) as usize;
        vm[0x48 / SLOT_BYTES] = &pc as *const usize as usize;
        vm[0x90 / SLOT_BYTES] = stack_top;
        let mut frame = [0usize; 12];
        frame[0x50 / SLOT_BYTES] = program.as_ptr() as usize;
        frame[0x58 / SLOT_BYTES] = vm.as_ptr() as usize;

        // SAFETY: the Windows structs contain integral fields, pointers and byte arrays.
        let mut ctx: CONTEXT = unsafe { std::mem::zeroed() };
        let mut fault: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        ctx.Rip = (base + FAULT_RVA) as u64;
        ctx.Rsp = frame.as_ptr() as u64;
        ctx.R13 = vm.as_mut_ptr().wrapping_add(0x90 / SLOT_BYTES) as u64;
        ctx.R14 = args as u64;
        ctx.Rsi = pc as u64;
        ctx.Rbx = call.method_type;
        ctx.Rbp = case.slot;
        fault.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        fault.ExceptionAddress = ctx.Rip as *mut _;
        fault.NumberParameters = 2;

        image[offset] ^= 1;
        assert!(!recover_for(base, &fault, &mut ctx));
        image[offset] ^= 1;
        image[0] ^= 1;
        assert!(!recover_for(base, &fault, &mut ctx));
        image[0] ^= 1;
        fault.ExceptionFlags = 1;
        assert!(!recover_for(base, &fault, &mut ctx));
        fault.ExceptionFlags = 0;
        ctx.R15 = 1;
        assert!(!recover_for(base, &fault, &mut ctx));
        ctx.R15 = 0;
        ctx.Rsi += 1;
        assert!(!recover_for(base, &fault, &mut ctx));
        ctx.Rsi -= 1;
        fault.ExceptionInformation[0] = 1;
        assert!(!recover_for(base, &fault, &mut ctx));
        fault.ExceptionInformation[0] = 0;
        program[0x10 / SLOT_BYTES] ^= 1;
        assert!(!recover_for(base, &fault, &mut ctx));
        program[0x10 / SLOT_BYTES] = other.program as usize;
        assert!(!recover_for(base, &fault, &mut ctx));
        program[0x10 / SLOT_BYTES] = call.program as usize;
        stack[1] = 1; // an object
        assert!(!recover_for(base, &fault, &mut ctx));
        stack[1] = 0;
        for i in 0..call.known.len() {
            stack[2 + i] ^= 1;
            assert!(!recover_for(base, &fault, &mut ctx));
            stack[2 + i] ^= 1;
        }
        ctx.Rbp += 1;
        assert!(!recover_for(base, &fault, &mut ctx));
        ctx.Rbp -= 1;
        ctx.R14 -= 1;
        assert!(!recover_for(base, &fault, &mut ctx));
        ctx.R14 += 1;
        let first = case.next_pc - if call.instruction.is_some() { INSTRUCTION } else { 0 };
        for i in first..case.next_pc + case.next_code.len() {
            code[i] ^= 1;
            assert!(!recover_for(base, &fault, &mut ctx));
            code[i] ^= 1;
        }
        // A call on another type of object.
        ctx.Rbx = other.method_type;
        assert!(!recover_for(base, &fault, &mut ctx));
        ctx.Rbx = call.method_type;
        assert_eq!(program[0x10 / SLOT_BYTES], call.program as usize);
        assert_eq!(vm[0x90 / SLOT_BYTES], stack_top);

        assert!(enable_parachute_guard(TITLE_HASH, base));
        assert!(recover(&fault, &mut ctx));
        assert!(!enable_parachute_guard(TITLE_HASH, 0));
        assert_eq!(vm[0x90 / SLOT_BYTES], stack_top - (args - 1) * SLOT_BYTES);
        assert_eq!(ctx.Rip, (base + DISPATCH_RVA) as u64);
        assert_eq!(ctx.Rbp, vm.as_ptr() as u64);
        assert_eq!(ctx.Rdi, (args * SLOT_BYTES) as u64);
        assert_eq!(ctx.Rsi, pc as u64);
        // What the script finds on top is the object's zero, and nothing on the stack was written.
        assert_eq!(unsafe { *((vm[0x90 / SLOT_BYTES] - SLOT_BYTES) as *const usize) }, 0);
        assert_eq!(stack, kept);
    }
}
