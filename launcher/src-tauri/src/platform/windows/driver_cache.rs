//! The files NVIDIA's driver caches the game's shaders in: how large they
//! are, and clearing them. Other programs keep theirs in the same folder,
//! under names that do not tell whose they are. So only files the game itself
//! listed as its own count here (`crates/larp-gpu`'s `drivercache.rs`).

use crate::{
    config::Config,
    pcsetup::{Check, Facts, Status},
};
use anyhow::{Context, Result, bail};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// The game's list, in the shader cache folder: a creation time and a name
/// each line.
const LIST: &str = "pipelines/driver-cache-files.txt";
/// From here on the driver's reading of a file at the start takes most of a
/// minute on a slower disk.
const LARGE: u64 = 8 << 30;
const TITLE: &str = "NVIDIA shader cache for VODKA";

fn folder() -> Option<PathBuf> {
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    local.is_absolute().then(|| local.join("NVIDIA").join("DXCache"))
}

/// The listed files still in `dir`, with their sizes. A file made since the
/// game listed its name can be another program's and is left out, as is any
/// line that is not a plain name.
fn listed(dir: &Path, list: &str) -> BTreeMap<PathBuf, u64> {
    list.lines()
        .filter_map(|line| {
            let (made, name) = line.split_once(' ')?;
            let stem = name.strip_suffix(".nvph")?;
            if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            let path = dir.join(name);
            let file = fs::symlink_metadata(&path).ok()?;
            (file.is_file() && made.parse::<u64>().ok() == Some(file.creation_time())).then(|| (path, file.len()))
        })
        .collect()
}

/// In GB, rounded up so that a small file is not shown as nothing.
fn gb(bytes: u64) -> String {
    format!("{:.1}", (bytes as f64 / (1u64 << 30) as f64 * 10.0).ceil() / 10.0)
}

pub(crate) fn check(facts: &Facts, cache_dir: &Path) -> Option<Check> {
    if facts.vendor != 0x10de {
        return None;
    }
    let list = fs::read_to_string(cache_dir.join(LIST)).ok();
    Some(row(list.map(|list| folder().map_or(0, |dir| listed(&dir, &list).values().sum()))))
}

fn row(bytes: Option<u64>) -> Check {
    let new = |status, detail: String| Check::new("drivercache", TITLE, status, detail);
    match bytes {
        None => new(Status::Info, "Play for a minute first. Its size is shown here afterwards.".into()),
        Some(0) => new(Status::Ok, "Empty. The driver fills it again while you play.".into()),
        Some(bytes) => new(
            if bytes >= LARGE { Status::Warn } else { Status::Info },
            format!(
                "NVIDIA's driver keeps {} GB of finished shaders for VODKA and reads them in whole files, so a very large cache makes starting the game slower.",
                gb(bytes)
            ),
        )
        .fix("Clear VODKA's cache", false, false),
    }
}

/// Whether a core runs, `names` being the lower-case image names of all
/// processes. The installation lock covers one the launcher started, this
/// one started without it.
fn game_runs(names: &[String], exe: &Path) -> Result<bool> {
    if names.is_empty() {
        bail!("Could not check whether the game is running. Nothing was cleared.");
    }
    let core = exe.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase());
    Ok(names.iter().any(|name| name == "vodka.exe" || name == "larp.exe" || Some(name) == core.as_ref()))
}

pub(crate) fn clear(config: &Config) -> Result<String> {
    if game_runs(&super::checks::processes(), &config.paths.larp_exe)? {
        bail!("Close the game before clearing its shader cache.");
    }
    let Ok(list) = fs::read_to_string(config.paths.cache_dir.join(LIST)) else {
        bail!("Play for a minute first. Its size is shown here afterwards.");
    };
    clear_files(&folder().context("Could not find the driver's shader cache folder.")?, &list)
}

fn clear_files(dir: &Path, list: &str) -> Result<String> {
    let (mut cleared, mut kept) = (0, 0);
    for (path, bytes) in listed(dir, list) {
        // Refused while any program has it open.
        let unused = File::options().read(true).share_mode(0).open(&path).map(drop);
        if unused.and_then(|()| fs::remove_file(&path)).is_ok() {
            cleared += bytes;
        } else {
            kept += 1;
        }
    }
    if kept != 0 {
        bail!("Cleared {} GB. {kept} file(s) are still in use. Restart Windows and try again.", gb(cleared));
    }
    Ok(format!(
        "Cleared {} GB. Files of other games were not touched. The next start can take longer.",
        gb(cleared)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(dir: &Path, name: &str) -> String {
        format!("{} {name}\n", fs::metadata(dir.join(name)).unwrap().creation_time())
    }

    #[test]
    fn only_listed_files_are_counted_and_cleared() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("DXCache");
        fs::create_dir(&dir).unwrap();
        for name in ["0a1b.nvph", "0a1c.nvph", "0a1d.nvph", "list.txt"] {
            fs::write(dir.join(name), [0; 3000]).unwrap();
        }
        fs::write(temp.path().join("out.nvph"), "keep").unwrap();
        let mut list = line(&dir, "0a1b.nvph") + &line(&dir, "0a1b.nvph");
        // Made again since by whoever, not a cache file, outside, gone.
        list += "1 0a1d.nvph\n";
        list += &line(&dir, "list.txt");
        list += &format!("{} ../out.nvph\n", fs::metadata(temp.path().join("out.nvph")).unwrap().creation_time());
        list += "5 0a1e.nvph\n5\n\n .nvph\n";
        assert_eq!(listed(&dir, &list).into_iter().collect::<Vec<_>>(), [(dir.join("0a1b.nvph"), 3000)]);

        assert!(clear_files(&dir, &list).unwrap().starts_with("Cleared 0.1 GB."));
        assert!(!dir.join("0a1b.nvph").exists());
        for name in ["0a1c.nvph", "0a1d.nvph", "list.txt", "../out.nvph"] {
            assert!(dir.join(name).exists(), "{name}");
        }
        assert!(listed(&dir, &list).is_empty());
    }

    #[test]
    fn a_file_in_use_is_kept_and_said() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("0a1b.nvph");
        fs::write(&path, "busy").unwrap();
        let list = line(temp.path(), "0a1b.nvph");
        let open = File::open(&path).unwrap();
        let error = clear_files(temp.path(), &list).unwrap_err().to_string();
        assert!(error.contains("Cleared 0.0 GB. 1 file(s) are still in use"), "{error}");
        assert!(path.exists());
        drop(open);
        clear_files(temp.path(), &list).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn nothing_is_cleared_while_a_core_runs_or_when_that_is_unknown() {
        let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let exe = Path::new(r"X:\play\Custom.exe");
        assert!(game_runs(&[], exe).is_err());
        assert!(!game_runs(&names(&["explorer.exe", "vodka-launcher.exe"]), exe).unwrap());
        for core in ["vodka.exe", "larp.exe", "custom.exe"] {
            assert!(game_runs(&names(&["explorer.exe", core]), exe).unwrap(), "{core}");
        }
    }

    #[test]
    fn the_row_offers_clearing_only_where_there_is_something() {
        let of = |bytes| {
            let row = row(bytes);
            (row.status, row.fix.is_some(), row.admin, row.reboot)
        };
        assert_eq!(of(None), (Status::Info, false, false, false));
        assert_eq!(of(Some(0)), (Status::Ok, false, false, false));
        assert_eq!(of(Some(1)), (Status::Info, true, false, false));
        assert_eq!(of(Some(LARGE - 1)), (Status::Info, true, false, false));
        assert_eq!(of(Some(LARGE)), (Status::Warn, true, false, false));
        assert!(row(Some(17 << 30)).detail.contains("keeps 17.0 GB of"));
        assert!(row(Some(300 << 20)).detail.contains("keeps 0.3 GB of"));
        let other = Facts { vendor: 0x1002, ..Facts::default() };
        assert!(check(&other, Path::new("")).is_none());
    }
}
