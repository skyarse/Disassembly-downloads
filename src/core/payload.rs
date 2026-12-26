use super::{bytes, sync_dir, Snapshot, Stamp};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, FileTimes, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeEntry {
    relative: PathBuf,
    directory: bool,
    stamp: Stamp,
}

#[derive(Clone, Debug)]
pub(super) struct TreeManifest {
    entries: Vec<TreeEntry>,
}

fn collect_tree(
    path: &Path,
    relative: &Path,
    device: u64,
    entries: &mut Vec<TreeEntry>,
) -> Result<()> {
    ensure!(
        relative.components().count() <= 128,
        "Слишком глубокая вложенность папок"
    );
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.dev() == device,
        "Папка содержит точку монтирования"
    );
    ensure!(
        metadata.is_dir() || metadata.is_file(),
        "Комплект содержит ссылку или особый файл"
    );
    let directory = metadata.is_dir();
    entries.push(TreeEntry {
        relative: relative.to_path_buf(),
        directory,
        stamp: Stamp::of(&metadata),
    });
    if directory {
        let mut paths = fs::read_dir(path)?
            .map(|entry| entry.map(|e| e.path()))
            .collect::<io::Result<Vec<_>>>()?;
        paths.sort();
        for child in paths {
            collect_tree(
                &child,
                &relative.join(child.file_name().unwrap()),
                device,
                entries,
            )?;
        }
    }
    Ok(())
}

pub(super) fn tree_manifest(path: &Path) -> Result<TreeManifest> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(metadata.is_dir(), "Папка комплекта изменилась");
    let mut entries = Vec::new();
    collect_tree(path, Path::new(""), metadata.dev(), &mut entries)?;
    Ok(TreeManifest { entries })
}

impl TreeManifest {
    pub(super) fn verify(&self, path: &Path, allow_root_ctime_change: bool) -> Result<()> {
        let current = tree_manifest(path)?;
        ensure!(
            current.entries.len() == self.entries.len(),
            "Исходник изменился"
        );
        for (expected, actual) in self.entries.iter().zip(current.entries.iter()) {
            let root = expected.relative.as_os_str().is_empty();
            let stamp_matches = if root && allow_root_ctime_change {
                actual.stamp.dev == expected.stamp.dev
                    && actual.stamp.ino == expected.stamp.ino
                    && actual.stamp.size == expected.stamp.size
                    && actual.stamp.mtime == expected.stamp.mtime
                    && actual.stamp.mtime_ns == expected.stamp.mtime_ns
            } else {
                actual.stamp == expected.stamp
            };
            ensure!(
                actual.relative == expected.relative
                    && actual.directory == expected.directory
                    && stamp_matches,
                "Исходник изменился"
            );
        }
        Ok(())
    }
}

fn record(path: &Path, relative: &Path, device: u64, digest: &mut Sha256) -> Result<()> {
    ensure!(
        relative.components().count() <= 128,
        "Слишком глубокая вложенность папок"
    );
    let metadata = fs::symlink_metadata(path)?;
    let stamp = Stamp::of(&metadata);
    ensure!(
        metadata.dev() == device,
        "Папка содержит точку монтирования"
    );
    ensure!(
        metadata.is_dir() || metadata.is_file(),
        "Комплект содержит ссылку или особый файл"
    );
    let name = bytes(relative);
    digest.update((name.len() as u64).to_le_bytes());
    digest.update(name);
    digest.update([if metadata.is_dir() { 1u8 } else { 2u8 }]);
    if metadata.is_dir() {
        let mut paths = fs::read_dir(path)?
            .map(|entry| entry.map(|e| e.path()))
            .collect::<io::Result<Vec<_>>>()?;
        paths.sort();
        for child in paths {
            record(
                &child,
                &relative.join(child.file_name().unwrap()),
                device,
                digest,
            )?;
        }
    } else {
        let value = Snapshot::read(path)?;
        digest.update(value.stamp.size.to_le_bytes());
        digest.update(value.hash.as_bytes());
    }
    ensure!(
        Stamp::of(&fs::symlink_metadata(path)?) == stamp,
        "Комплект изменился во время проверки"
    );
    Ok(())
}

pub(super) fn directory_snapshot(path: &Path, metadata: &fs::Metadata) -> Result<Snapshot> {
    let mut digest = Sha256::new();
    record(path, Path::new(""), metadata.dev(), &mut digest)?;
    let stamp = Stamp::of(metadata);
    ensure!(
        Stamp::of(&fs::symlink_metadata(path)?) == stamp,
        "Папка изменилась во время проверки"
    );
    Ok(Snapshot {
        stamp,
        hash: format!("{:x}", digest.finalize()),
        directory: true,
    })
}

fn best_effort_metadata(file: &File, metadata: &fs::Metadata) -> Result<()> {
    match file.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o777)) {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
            ) => {}
        Err(error) => return Err(error.into()),
    }
    match file.set_times(FileTimes::new().set_modified(metadata.modified()?)) {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
            ) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn make_writable(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if !metadata.is_dir() {
        return;
    }
    let mode = metadata.mode() & 0o777;
    if mode & 0o700 != 0o700 {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o700));
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            make_writable(&entry.path());
        }
    }
}

pub(super) fn remove_tree(path: &Path) -> io::Result<()> {
    make_writable(path);
    fs::remove_dir_all(path)
}

fn copy_regular(source: &Path, mut target: File) -> Result<String> {
    let mut source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)?;
    let before = source.metadata()?;
    ensure!(before.is_file(), "Разрешены только обычные файлы");
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        digest.update(&buffer[..count]);
        target.write_all(&buffer[..count])?;
    }
    ensure!(
        Stamp::of(&source.metadata()?) == Stamp::of(&before),
        "Исходник изменился при копировании"
    );
    best_effort_metadata(&target, &before)?;
    target.sync_all()?;
    Ok(format!("{:x}", digest.finalize()))
}

fn create_regular(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?)
}

fn copy_directory(source: &Path, target: &Path, device: u64, depth: usize) -> Result<()> {
    ensure!(depth <= 128, "Слишком глубокая вложенность папок");
    let metadata = fs::symlink_metadata(source)?;
    ensure!(
        metadata.is_dir() && metadata.dev() == device,
        "Папка комплекта изменилась"
    );
    for item in fs::read_dir(source)? {
        let item = item?;
        let path = item.path();
        let dst = target.join(item.file_name());
        let child = fs::symlink_metadata(&path)?;
        ensure!(child.dev() == device, "Папка содержит точку монтирования");
        match child.file_type() {
            kind if kind.is_dir() => {
                fs::create_dir(&dst)?;
                copy_directory(&path, &dst, device, depth + 1)?;
            }
            kind if kind.is_file() => {
                let _ = copy_regular(&path, create_regular(&dst)?)?;
            }
            _ => anyhow::bail!("Комплект содержит ссылку или особый файл"),
        }
    }
    let directory = File::open(target)?;
    best_effort_metadata(&directory, &metadata)?;
    directory.sync_all()?;
    Ok(())
}

pub(super) fn stage(source: &Path, temporary: &Path, expected: &Snapshot) -> Result<Snapshot> {
    let cleanup = || {
        if expected.directory {
            let _ = remove_tree(temporary);
        } else {
            let _ = fs::remove_file(temporary);
        }
    };
    let snapshot = if expected.directory {
        fs::create_dir(temporary)?;
        if let Err(error) = copy_directory(source, temporary, expected.stamp.dev, 0) {
            let _ = remove_tree(temporary);
            return Err(error);
        }
        match Snapshot::read(temporary) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                cleanup();
                return Err(error);
            }
        }
    } else {
        let staged = create_regular(temporary)?;
        let identity = staged.metadata()?;
        let hash = match copy_regular(source, staged) {
            Ok(hash) => hash,
            Err(error) => {
                if fs::symlink_metadata(temporary)
                    .is_ok_and(|meta| meta.dev() == identity.dev() && meta.ino() == identity.ino())
                {
                    let _ = fs::remove_file(temporary);
                }
                return Err(error);
            }
        };
        let meta = match fs::symlink_metadata(temporary) {
            Ok(meta) => meta,
            Err(error) => {
                cleanup();
                return Err(error.into());
            }
        };
        Snapshot {
            stamp: Stamp::of(&meta),
            hash,
            directory: false,
        }
    };
    if !expected.same_payload(&snapshot) {
        cleanup();
        anyhow::bail!("Содержимое копии отличается от исходника");
    }
    sync_dir(
        temporary
            .parent()
            .context("Нет каталога для временной копии")?,
    )?;
    Ok(snapshot)
}
