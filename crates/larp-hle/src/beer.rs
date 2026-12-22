//! Beer RR on the title's side (larp-more-better v0.8.1, GPL-3.0-or-later): the seven bytes that make
//! the title trace its reflections at full size and hand them on unfiltered, for DLSS Ray
//! Reconstruction to clean (`larp_gpu::rrraw`). `LARP_RR_RAW=1`, taken at the start and kept for the run.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use larp_gpu::rrraw::{ArmReport, TitleMode};

struct Site {
    name: &'static str,
    rva: usize,
    stock: &'static [u8],
    raw: &'static [u8],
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
    },
    // No spatial filter passes.
    Site {
        name: "spatial_store",
        rva: 0x01EE_D726,
        stock: &[0x8b, 0x8d, 0x38, 0x01, 0x00, 0x00],
        raw: &[0x31, 0xc9, 0x0f, 0x1f, 0x40, 0x00],
    },
    // No history of the title's own.
    Site {
        name: "cut_each_frame",
        rva: 0x0022_AF09,
        stock: &[0x0f, 0x84, 0x03, 0x01, 0x00, 0x00],
        raw: &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
    },
    Site { name: "grid_low", rva: 0x06B4_D780, stock: HALF_GRID, raw: FULL_GRID },
    Site { name: "grid_medium", rva: 0x06B4_D880, stock: HALF_GRID, raw: FULL_GRID },
    Site { name: "grid_high", rva: 0x06B4_D980, stock: HALF_GRID, raw: FULL_GRID },
    // Every reflection is traced, none taken from the screen.
    Site { name: "no_screen_space", rva: 0x0359_2879, stock: &[0x0f, 0x93, 0xc0], raw: &[0xb0, 0x00, 0x90] },
];

static ARMED: AtomicBool = AtomicBool::new(false);

/// Whether the title hands its reflections on unfiltered in this run.
pub fn armed() -> bool {
    ARMED.load(Relaxed)
}

/// Before the title's threads start. An error: a patch that failed could not be taken back.
///
/// # Safety
/// `base` must be the mapped retail title, with nothing of it running.
pub unsafe fn arm_at_boot(base: usize, reconstruction: bool) -> Result<(), String> {
    if !larp_gpu::rrraw::requested() {
        return Ok(());
    }
    let refuse = |reason: &'static str| {
        larp_gpu::rrraw::arm(ArmReport { sites: 0, hooks: 0, title: TitleMode::Beer, reason });
    };
    if !reconstruction {
        println!("beer rr        off: it needs DLSS with Ray Reconstruction on at the start");
        refuse("no_ray_reconstruction");
        return Ok(());
    }
    // SAFETY: the caller's mapped image, which holds every site.
    let found = |site: &Site| unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, site.stock.len()) };
    if let Some(site) = SITES.iter().find(|site| found(site) != site.stock) {
        println!("beer rr        off: {} at title+{:#x} is not the retail game's ({:02x?})", site.name, site.rva, found(site));
        refuse("site_mismatch");
        return Ok(());
    }
    for (at, site) in SITES.iter().enumerate() {
        // SAFETY: the caller's; the bytes there were just checked.
        if let Err(error) = unsafe { larp_loader::patch(base + site.rva, site.stock, site.raw) } {
            println!("beer rr        off: {} at title+{:#x} not placed: {error}", site.name, site.rva);
            for done in &SITES[..at] {
                // SAFETY: as above; these hold what was written now.
                unsafe { larp_loader::patch(base + done.rva, done.raw, done.stock) }
                    .map_err(|error| format!("Beer RR: {} could not be taken back: {error}", done.name))?;
            }
            refuse("patch_failed");
            return Ok(());
        }
    }
    ARMED.store(true, Relaxed);
    let report = ArmReport { sites: ArmReport::ALL_SITES, hooks: 0, title: TitleMode::Beer, reason: "ok" };
    if larp_gpu::rrraw::arm(report) {
        println!("beer rr        on: unfiltered reflections at the render size, cleaned by Ray Reconstruction");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
