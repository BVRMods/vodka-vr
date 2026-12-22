//! Beer RR on the title's side (larp-more-better v0.8.1, GPL-3.0-or-later): the seven bytes that make
//! the title trace its reflections at full size and hand them on unfiltered, for DLSS Ray
//! Reconstruction to clean (`larp_gpu::rrraw`). The setting `raw_reflections` (`LARP_RR_RAW`), taken
//! at the start. Where a pass of ours fails for good while the title runs, the four in code are taken
//! back ([`give_back`]) and the title filters its reflections itself again, still at full size.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering::Relaxed};

use larp_gpu::rrraw::{ArmReport, TitleMode};

struct Site {
    name: &'static str,
    rva: usize,
    stock: &'static [u8],
    raw: &'static [u8],
    /// One instruction in both forms. It leaves the flags alone where the title's does: the code
    /// behind may go by flags set ahead of it.
    code: bool,
}

const HALF_GRID: &[u8] = &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
const FULL_GRID: &[u8] = &[0; 12];

const SITES: [Site; 7] = [
    // The reflections are traced at the render size, not at half of it.
    Site {
        name: "upscale_store",
        rva: 0x015E_B674,
        stock: &[0x0f, 0x97, 0x05, 0xdd, 0x28, 0x56, 0x05],
        raw: &[0xc6, 0x05, 0xdd, 0x28, 0x56, 0x05, 0x00],
        code: true,
    },
    // No spatial filter passes.
    Site {
        name: "spatial_store",
        rva: 0x01EE_D726,
        stock: &[0x8b, 0x8d, 0x38, 0x01, 0x00, 0x00],
        // Not `xor ecx, ecx`: a branch behind it goes by whether the filter's buffer is there yet.
        raw: &[0xc7, 0xc1, 0x00, 0x00, 0x00, 0x00],
        code: true,
    },
    // No history of the title's own.
    Site {
        name: "cut_each_frame",
        rva: 0x0022_AF09,
        stock: &[0x0f, 0x84, 0x03, 0x01, 0x00, 0x00],
        raw: &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
        code: true,
    },
    Site { name: "grid_low", rva: 0x06B4_D780, stock: HALF_GRID, raw: FULL_GRID, code: false },
    Site { name: "grid_medium", rva: 0x06B4_D880, stock: HALF_GRID, raw: FULL_GRID, code: false },
    Site { name: "grid_high", rva: 0x06B4_D980, stock: HALF_GRID, raw: FULL_GRID, code: false },
    // Every reflection is traced, none taken from the screen.
    Site { name: "no_screen_space", rva: 0x0359_2879, stock: &[0x0f, 0x93, 0xc0], raw: &[0xc6, 0xc0, 0x00], code: true },
];

static ARMED: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);

/// What `upscale_store` writes: whether half-size reflections are brought up to the full size.
const UPSCALE: usize = 0x06B4_DF58;
static UPSCALE_STOCK: AtomicU8 = AtomicU8::new(1);
/// What `spatial_store` writes: how many samples the spatial filter takes.
const SPATIAL: usize = 0x06B4_E030;
/// The levels' table, a row each, and what the title keeps of the level's row.
const LEVELS: usize = 0x06B4_D760;
const LEVEL_ROW: usize = 0x100;
const LEVEL_COUNT: usize = 4;
const LEVEL_KEPT: usize = 0x06B4_DF18;

/// Whether the title traces its reflections for this run's raw reflections: at full size, at the
/// level that has them all. It stays so after they ended.
pub fn armed() -> bool {
    ARMED.load(Relaxed)
}

/// The spatial filter's samples of the level whose row has `kept` at +0x2c.
fn spatial_samples(rows: &[[u32; LEVEL_ROW / 4]], kept: [u32; 2]) -> Option<u32> {
    rows.iter().find(|row| [row[0x2c / 4], row[0x30 / 4]] == kept).map(|row| row[0x38 / 4])
}

/// Has the title filter its reflections itself again, while it runs: its code as shipped, and the
/// two values the patched code had written as its own would have. The reflections stay traced at
/// full size (`full_reflections`).
fn give_back() -> Result<(), String> {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return Err("the title is not patched".to_owned());
    }
    let mut failed = Vec::new();
    for site in SITES.iter().filter(|site| site.code) {
        // SAFETY: the mapped title, which these patches were placed in; each is one instruction.
        if let Err(error) = unsafe { larp_loader::patch_live(base + site.rva, site.raw, site.stock) } {
            failed.push(format!("{}: {error}", site.name));
        }
    }
    // SAFETY: aligned globals and a table of the mapped title, which its own code writes and reads
    // from several threads as plain words.
    unsafe {
        (*((base + UPSCALE) as *const AtomicU8)).store(UPSCALE_STOCK.load(Relaxed), Relaxed);
        let word = |rva: usize| (*((base + rva) as *const AtomicU32)).load(Relaxed);
        let rows: [[u32; LEVEL_ROW / 4]; LEVEL_COUNT] =
            std::array::from_fn(|row| std::array::from_fn(|at| word(LEVELS + row * LEVEL_ROW + at * 4)));
        match spatial_samples(&rows, [word(LEVEL_KEPT), word(LEVEL_KEPT + 4)]) {
            // The title may have applied its settings since its code is back.
            Some(samples) => {
                let _ = (*((base + SPATIAL) as *const AtomicU32)).compare_exchange(0, samples, Relaxed, Relaxed);
            }
            None => failed.push("spatial_store: unknown quality level".to_owned()),
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) }
}

/// Before the title's threads start. An error: a patch that failed could not be taken back.
///
/// # Safety
/// `base` must be the mapped retail title, with nothing of it running.
pub unsafe fn arm_at_boot(base: usize, reconstruction: bool) -> Result<(), String> {
    if !larp_gpu::rrraw::configured() {
        larp_gpu::rrraw::decline();
        return Ok(());
    }
    let refuse = |reason: &'static str| {
        larp_gpu::rrraw::arm(ArmReport { sites: 0, hooks: 0, title: TitleMode::Beer, reason });
    };
    if !reconstruction || !larp_gpu::rrraw::requested() {
        println!("raw reflections off: they need DLSS with Ray Reconstruction on at the start");
        refuse("no_ray_reconstruction");
        return Ok(());
    }
    // SAFETY: the caller's mapped image, which holds every site.
    let found = |site: &Site| unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, site.stock.len()) };
    if let Some(site) = SITES.iter().find(|site| found(site) != site.stock) {
        println!("raw reflections off: {} at title+{:#x} is not the retail game's ({:02x?})", site.name, site.rva, found(site));
        refuse("site_mismatch");
        return Ok(());
    }
    // SAFETY: the caller's mapped image, which holds the byte.
    UPSCALE_STOCK.store(unsafe { *((base + UPSCALE) as *const u8) }, Relaxed);
    for (at, site) in SITES.iter().enumerate() {
        // SAFETY: the caller's; the bytes there were just checked.
        if let Err(error) = unsafe { larp_loader::patch(base + site.rva, site.stock, site.raw) } {
            println!("raw reflections off: {} at title+{:#x} not placed: {error}", site.name, site.rva);
            for done in &SITES[..at] {
                // SAFETY: as above; these hold what was written now.
                unsafe { larp_loader::patch(base + done.rva, done.raw, done.stock) }
                    .map_err(|error| format!("raw reflections: {} could not be taken back: {error}", done.name))?;
            }
            refuse("patch_failed");
            return Ok(());
        }
    }
    ARMED.store(true, Relaxed);
    BASE.store(base, Relaxed);
    larp_gpu::rrraw::on_stand_down(give_back);
    let report = ArmReport { sites: ArmReport::ALL_SITES, hooks: 0, title: TitleMode::Beer, reason: "ok" };
    if larp_gpu::rrraw::arm(report) {
        println!("raw reflections on: traced at the render size, cleaned by Ray Reconstruction");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `bytes` as instructions, with the flags each writes and reads.
    fn decoded(bytes: &[u8]) -> Vec<(usize, u32)> {
        use iced_x86::{Decoder, DecoderOptions};
        Decoder::with_ip(64, bytes, 0x1000, DecoderOptions::NONE)
            .iter()
            .map(|i| {
                assert!(!i.is_invalid(), "{bytes:02x?}");
                (i.len(), i.rflags_modified())
            })
            .collect()
    }

    #[test]
    fn every_code_patch_is_one_instruction_that_leaves_the_flags_alone() {
        for site in SITES.iter().filter(|site| site.code) {
            for bytes in [site.stock, site.raw] {
                assert_eq!(decoded(bytes), [(bytes.len(), 0)], "{}", site.name);
            }
            assert!(site.rva % 16 + site.stock.len() <= 16, "{}: changed in one store while the title runs", site.name);
        }
        assert_ne!(decoded(&[0x31, 0xc9])[0].1, 0, "the control: clearing a register that way does set flags");
    }

    #[test]
    fn the_spatial_filter_gets_the_samples_of_the_level_in_use() {
        let mut rows = [[0u32; LEVEL_ROW / 4]; LEVEL_COUNT];
        for (row, (kept, samples)) in rows.iter_mut().zip([(2, 4), (2, 4), (2, 4), (16, 16)]) {
            (row[0x2c / 4], row[0x30 / 4], row[0x38 / 4]) = (kept, kept, samples);
        }
        assert_eq!(spatial_samples(&rows, [2, 2]), Some(4));
        assert_eq!(spatial_samples(&rows, [16, 16]), Some(16));
        assert_eq!(spatial_samples(&rows, [3, 3]), None);
    }

    #[test]
    fn every_patch_keeps_the_length_and_no_two_overlap() {
        for site in &SITES {
            assert_eq!(site.stock.len(), site.raw.len(), "{}", site.name);
            assert_ne!(site.stock, site.raw, "{}", site.name);
        }
        for (i, a) in SITES.iter().enumerate() {
            for b in &SITES[i + 1..] {
                assert!(a.rva + a.stock.len() <= b.rva || b.rva + b.stock.len() <= a.rva, "{} and {}", a.name, b.name);
            }
        }
    }
}
