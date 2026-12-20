//! Recover profiles created when the package manifest went undetected.
use std::fs::{self, File};
use std::io;
use std::path::Path;

use anyhow::{Context, Result};

#[derive(PartialEq)]
enum Kind {
    Missing,
    File,
    Directory,
    Skip,
}

#[cfg(windows)]
fn is_reparse_point(attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(all(test, windows))]
#[test]
fn reparse_points_are_skipped_for_files_and_directories() {
    for attrs in [0x10, 0x20, 0x21, 0x12] {
        assert!(!is_reparse_point(attrs));
        assert!(is_reparse_point(attrs | 0x400));
    }
}

// Check each directory before descending, on both sides of the copy.
// A Windows junction or other reparse point need not be a symbolic link.
fn kind(path: &Path) -> io::Result<Kind> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Kind::Missing),
        Err(e) => return Err(e),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if is_reparse_point(meta.file_attributes()) {
            return Ok(Kind::Skip);
        }
    }
    Ok(if meta.is_file() {
        Kind::File
    } else if meta.is_dir() {
        Kind::Directory
    } else {
        Kind::Skip
    })
}

fn has_files(dir: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        match kind(&path)? {
            Kind::File => return Ok(true),
            Kind::Directory if has_files(&path)? => return Ok(true),
            _ => {}
        }
    }
    Ok(false)
}

fn copy_file(src: &Path, dst: &Path) -> io::Result<()> {
    let mut input = File::open(src)?;
    let mut output = File::create_new(dst)?;
    if let Err(error) = io::copy(&mut input, &mut output) {
        // A partial save would block recovery on the next launch.
        drop(output);
        let _ = fs::remove_file(dst);
        return Err(error);
    }
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path) -> io::Result<usize> {
    match kind(dst)? {
        Kind::Missing => fs::create_dir(dst)?,
        Kind::Directory => {}
        _ => return Ok(0),
    }
    let mut copied = 0;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let result = match kind(&from)? {
            Kind::Directory => copy_tree(&from, &to),
            Kind::File if kind(&to)? == Kind::Missing => copy_file(&from, &to).map(|_| 1),
            _ => continue,
        };
        match result {
            Ok(count) => copied += count,
            Err(error) => tracing::warn!(?from, ?to, %error, "could not copy legacy data"),
        }
    }
    Ok(copied)
}

fn copy_if_empty(legacy: &Path, target: &Path, name: &str) -> Result<usize> {
    let src = legacy.join(name);
    let dst = target.join(name);
    match kind(&dst)? {
        Kind::Missing => {}
        Kind::Directory if !has_files(&dst)? => {}
        _ => return Ok(0),
    }
    if kind(&src)? != Kind::Directory || !has_files(&src)? {
        return Ok(0);
    }
    larp_core::ensure_outside_repo(target)?;
    if kind(target)? == Kind::Missing {
        fs::create_dir(target)?;
    }
    Ok(copy_tree(&src, &dst)?)
}

pub(super) fn preserve(root: &Path, title_id: u32) -> Result<()> {
    let legacy = root.join("00000000");
    let target = root.join(format!("{title_id:08X}"));
    if title_id == 0 || kind(root)? != Kind::Directory || kind(&legacy)? != Kind::Directory {
        return Ok(());
    }
    if !matches!(kind(&target)?, Kind::Directory | Kind::Missing) {
        return Ok(());
    }
    if copy_if_empty(&legacy, &target, "saves").context("recovering saves")? == 0 {
        return Ok(());
    }
    tracing::warn!(
        "copied saves from 00000000 to {title_id:08X}; kept the original 00000000 folder intact"
    );
    if let Err(error) = copy_if_empty(&legacy, &target, "storage") {
        tracing::warn!(%error, "could not recover legacy storage");
    }
    let settings = legacy.join("settings.ini");
    let dst = target.join("settings.ini");
    if kind(&settings)? == Kind::File && kind(&dst)? == Kind::Missing {
        copy_file(&settings, &dst).context("recovering settings.ini")?;
    }
    Ok(())
}
