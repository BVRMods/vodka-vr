//! Best-effort maintenance after a clean startup checkpoint. No directory
//! walk, payload read or delete runs on the writer or progress thread.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, Once};
use std::time::{Duration, SystemTime};

use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FileDispositionInfo, SetFileInformationByHandle,
};

type Key = [u8; 16];
// Use the actual manifest decoder, including digest, identity and ordering checks.
type Decode = fn(&[u8], &[u8; 32]) -> Option<HashMap<Key, Key>>;

fn grace(enabled: Option<&str>, days: Option<&str>) -> Option<Duration> {
    if enabled.map(str::trim) == Some("0") {
        return None;
    }
    let days = days.and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(7);
    Some(Duration::from_secs(days.checked_mul(86400)?))
}

static GRACE: LazyLock<Option<Duration>> = LazyLock::new(|| {
    grace(
        std::env::var("LARP_CACHE_GC").ok().as_deref(),
        std::env::var("LARP_CACHE_GC_GRACE_DAYS").ok().as_deref(),
    )
});
static DRAINED: AtomicBool = AtomicBool::new(false);
static START: Once = Once::new();
static COMPUTE: LazyLock<Mutex<HashSet<Key>>> = LazyLock::new(Default::default);

pub(crate) fn protect_compute(key: Key) {
    if GRACE.is_some() {
        COMPUTE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key);
    }
}

pub(crate) fn startup_drained() -> bool {
    DRAINED.store(true, Ordering::Release);
    GRACE.is_some()
}

pub(crate) fn ready() -> bool {
    DRAINED.load(Ordering::Acquire) && GRACE.is_some() && !START.is_completed()
}

pub(crate) fn schedule(current: &Path, decode: Decode, idle: fn() -> bool, removed: fn(&Key)) {
    let Some(grace) = *GRACE else { return };
    START.call_once(|| {
        let path = current.to_owned();
        let _ = std::thread::Builder::new().name("cache gc".into()).spawn(move || {
            use windows::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE,
            };
            // SAFETY: change only this background thread's priority.
            if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE) }.is_err() {
                return;
            }
            // A save can jump ahead of queued blob writes. Let them drain.
            for _ in 0..60 {
                std::thread::sleep(Duration::from_millis(500));
                if idle() {
                    let stats = collect(&path, grace, decode, idle, removed);
                    tracing::info!(
                        "cache gc: reclaimed {} MB across {} stale pipeline blobs and {} stale shaders",
                        stats.bytes / 1_000_000, stats.blobs, stats.shaders
                    );
                    return;
                }
            }
        });
    });
}

fn ordinary(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

// Refuse a partial union. Even one unreadable or invalid retained profile
// may be the sole owner of a blob. An empty current manifest isn't proof
// that the title's graphics pipelines were successfully described.
fn live_set(current: &Path, decode: Decode, idle: fn() -> bool) -> Option<HashSet<Key>> {
    let mut live = HashSet::new();
    let mut found = false;
    for file in fs::read_dir(current.parent()?).ok()? {
        let file = file.ok()?;
        let name = file.file_name();
        let Some(hex) = name
            .to_str()?
            .strip_prefix("warm-manifest-v2-")
            .and_then(|n| n.strip_suffix(".bin"))
        else {
            continue;
        };
        let identity = blake3::Hash::from_hex(hex).ok()?;
        let meta = file.metadata().ok()?;
        if !idle() || !meta.is_file() || !ordinary(&meta) || meta.len() > 64 << 20 {
            return None;
        }
        let entries = decode(&fs::read(file.path()).ok()?, identity.as_bytes())?;
        if file.path() == current {
            found = !entries.is_empty();
        }
        live.extend(entries.into_values());
    }
    found.then_some(live)
}

#[derive(Default)]
struct Stats {
    bytes: u64,
    blobs: usize,
    shaders: usize,
}

fn hex(s: &str, digits: usize) -> bool {
    s.len() == digits && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn blob_key(prefix: &str, name: &str) -> Option<Key> {
    // path_of writes ab/<30 hex>, without an extension. Also recognize
    // the .bin spelling only with the same sharding and payload header.
    let suffix = name.strip_suffix(".bin").unwrap_or(name);
    if !hex(suffix, 30) {
        return None;
    }
    let mut key = [0; 16];
    key[0] = u8::from_str_radix(prefix, 16).ok()?;
    for (i, byte) in key[1..].iter_mut().enumerate() {
        *byte = u8::from_str_radix(&suffix[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(key)
}

fn old_shader(file: &mut File) -> bool {
    // Cache::path_for uses ab/<62 hex>. The warm index is NOT a set of
    // translation keys. Even an ancient VSH5 may serve another profile.
    // The VSH5 decoder rejects these earlier formats unconditionally.
    let mut magic = [0; 4];
    file.read_exact(&mut magic).is_ok() && matches!(&magic, b"VSH1" | b"VSH2" | b"VSH3" | b"VSH4")
}

fn delete_stale(
    path: &Path,
    cutoff: SystemTime,
    shader: bool,
    safe: impl Fn() -> bool,
) -> Option<u64> {
    // Delete by the same handle we validate. No following file links,
    // racing a replacement by pathname or deleting a newly written VSH5.
    let mut file = File::options()
        .access_mode(GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !ordinary(&meta) || !meta.is_file() || meta.modified().ok()? >= cutoff {
        return None;
    }
    if shader {
        if !old_shader(&mut file) {
            return None;
        }
    } else {
        let mut header = [0; 16];
        file.read_exact(&mut header).ok()?;
        if &header[..8] != b"VICBLOB1"
            || meta.len() <= 32
            || u64::from_le_bytes(header[8..].try_into().ok()?) != meta.len() - 32
        {
            return None;
        }
    }
    if !safe() {
        return None;
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: live file with DELETE access and a correctly sized input
    // for FileDispositionInfo. No shared writer can replace its contents.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )
    };
    (ok != 0).then_some(meta.len())
}

fn collect(
    current: &Path,
    grace: Duration,
    decode: Decode,
    idle: fn() -> bool,
    removed: fn(&Key),
) -> Stats {
    let mut stats = Stats::default();
    let Some(root) = current.parent() else {
        return stats;
    };
    let Some(cutoff) = SystemTime::now().checked_sub(grace) else {
        return stats;
    };
    let stamp = || {
        fs::symlink_metadata(root)
            .ok()
            .filter(ordinary)?
            .modified()
            .ok()
    };
    let Some(before) = stamp() else { return stats };
    let Some(live) = live_set(current, decode, idle) else {
        return stats;
    };
    // Manifest files are published by sibling rename. Stop on a changed
    // directory or renewed compilation instead of using a stale snapshot.
    let safe = || idle() && stamp() == Some(before);
    let mut scanned = 0;
    let mut probes = 0;
    for shader in [false, true] {
        let shaders;
        let dir = if shader {
            let Some(parent) = root.parent().filter(|p| p.ends_with("pipelines")) else {
                continue;
            };
            shaders = parent.with_file_name("shaders");
            shaders.as_path()
        } else {
            root
        };
        if !fs::symlink_metadata(dir).is_ok_and(|m| ordinary(&m) && m.is_dir()) {
            continue;
        }
        let Ok(buckets) = fs::read_dir(dir) else {
            continue;
        };
        for bucket in buckets.flatten() {
            let prefix = bucket.file_name();
            let Some(prefix) = prefix.to_str().filter(|s| hex(s, 2)) else {
                continue;
            };
            if !safe() {
                return stats;
            }
            if !bucket.metadata().is_ok_and(|m| m.is_dir() && ordinary(&m)) {
                continue;
            }
            let Ok(files) = fs::read_dir(bucket.path()) else {
                continue;
            };
            for file in files.flatten() {
                scanned += 1;
                if scanned % 128 == 0 || probes == 8 {
                    std::thread::sleep(Duration::from_millis(20));
                    probes = 0;
                    if !safe() {
                        return stats;
                    }
                }
                let name = file.file_name();
                let Some(name) = name.to_str() else { continue };
                let key = if shader {
                    if !hex(name, 62) {
                        continue;
                    }
                    None
                } else {
                    let Some(key) = blob_key(prefix, name) else {
                        continue;
                    };
                    if live.contains(&key)
                        || COMPUTE
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .contains(&key)
                    {
                        continue;
                    }
                    Some(key)
                };
                if !file.metadata().is_ok_and(|m| {
                    ordinary(&m) && m.is_file() && m.modified().is_ok_and(|t| t < cutoff)
                }) {
                    continue;
                }
                if !idle() {
                    return stats;
                }
                probes += 1;
                if let Some(bytes) = delete_stale(&file.path(), cutoff, shader, safe) {
                    stats.bytes += bytes;
                    if let Some(key) = key {
                        removed(&key);
                        stats.blobs += 1;
                    } else {
                        stats.shaders += 1;
                    }
                }
            }
        }
    }
    stats
}

#[cfg(test)]
pub(crate) fn test_collect(current: &Path, decode: Decode, idle: fn() -> bool) -> (usize, usize) {
    let stats = collect(current, grace(None, None).unwrap(), decode, idle, |_| {});
    (stats.blobs, stats.shaders)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opt_out_and_grace_days() {
        assert_eq!(grace(Some("0"), Some("0")), None);
        assert_eq!(grace(None, Some("0")), Some(Duration::ZERO));
        assert_eq!(grace(None, None), Some(Duration::from_secs(7 * 86400)));
        assert_eq!(grace(None, Some("bad")), grace(None, None));
        assert_eq!(
            grace(Some("1"), Some(" 30 ")),
            Some(Duration::from_secs(30 * 86400))
        );
        assert_eq!(grace(None, Some("18446744073709551615")), None);
    }

    #[test]
    fn only_sharded_blob_names_match() {
        assert_eq!(blob_key("ff", &"ff".repeat(15)), Some([255; 16]));
        for name in [
            "warm-manifest-v2-test.bin",
            "abc.tmp",
            "index.bin",
            "unrelated",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.1.tmp",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bin.bin",
        ] {
            assert!(blob_key("ff", name).is_none());
        }
    }
}
