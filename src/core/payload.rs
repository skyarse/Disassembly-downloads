use super::{bytes, download_origin, sync_dir, Snapshot, Stamp};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, FileTimes, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeEntry {
    relative: PathBuf,
    directory: bool,
    stamp: Stamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
    pub(super) fn has_active_download(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| !entry.directory && super::temporary(&entry.relative))
    }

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

    // Never recursively delete a live tree. Only entries in the verified copy may
    // be unlinked, and a late addition makes remove_dir fail without deleting it.
    pub(super) fn remove_copied(
        &self,
        holding: &Path,
        destination: &Path,
        copied: &Self,
    ) -> Result<()> {
        ensure!(
            self.entries.len() == copied.entries.len()
                && self
                    .entries
                    .iter()
                    .zip(&copied.entries)
                    .all(|(a, b)| a.relative == b.relative && a.directory == b.directory),
            "Состав копии изменился"
        );
        self.verify(holding, true)?;
        copied.verify(destination, false)?;
        for entry in self.entries.iter().filter(|entry| entry.directory) {
            let path = holding.join(&entry.relative);
            let dir = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)?;
            let meta = dir.metadata()?;
            ensure!(entry.stamp.same_file(&Stamp::of(&meta)), "Папка изменилась");
            let mode = meta.mode() & 0o777;
            if mode & 0o700 != 0o700 {
                dir.set_permissions(fs::Permissions::from_mode(mode | 0o700))?;
            }
        }
        let mut unlinked = std::collections::HashSet::new();
        for (original, copy) in self.entries.iter().zip(&copied.entries).rev() {
            let path = holding.join(&original.relative);
            let target = destination.join(&original.relative);
            let saved = fs::symlink_metadata(&target)?;
            ensure!(copy.stamp == Stamp::of(&saved), "Копия изменилась");
            let meta = fs::symlink_metadata(&path)?;
            if original.directory {
                // Removing known children changes the parent times and size.
                ensure!(
                    meta.is_dir() && original.stamp.same_file(&Stamp::of(&meta)),
                    "Папка изменилась"
                );
                fs::remove_dir(&path)?;
            } else {
                let key = (meta.dev(), meta.ino());
                let current = Stamp::of(&meta);
                // Removing another name for this inode changes ctime. Only
                // tolerate that change after verifying the remaining bytes.
                let linked = unlinked.contains(&key) && original.stamp.same_file(&current);
                if linked && current != original.stamp {
                    let source = Snapshot::read(&path)?;
                    let saved = Snapshot::read(&target)?;
                    ensure!(
                        source.stamp == current
                            && saved.stamp == copy.stamp
                            && source.same_payload(&saved),
                        "Файл изменился"
                    );
                } else {
                    ensure!(
                        meta.is_file() && original.stamp == current,
                        "Файл изменился"
                    );
                }
                fs::remove_file(&path)?;
                if meta.nlink() > 1 {
                    unlinked.insert(key);
                }
            }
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

// Copy only the two URL attributes understood by Dolphin. Some file systems
// have no user xattrs. As when recording a download, these hints are optional.
fn copy_origin_attributes(source: &File, target: &File) {
    for name in [c"user.xdg.origin.url", c"user.xdg.referrer.url"] {
        let mut value = [0u8; 16384];
        let count = unsafe {
            libc::fgetxattr(
                source.as_raw_fd(),
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        if count <= 0 {
            continue;
        }
        let Ok(url) = std::str::from_utf8(&value[..count as usize]) else {
            continue;
        };
        if !download_origin::web_url(url).is_empty() {
            unsafe {
                libc::fsetxattr(
                    target.as_raw_fd(),
                    name.as_ptr(),
                    url.as_ptr().cast(),
                    url.len(),
                    0,
                );
            }
        }
    }
}

fn copy_regular(source: &Path, target: &mut File) -> Result<()> {
    let mut source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)?;
    let before = source.metadata()?;
    ensure!(before.is_file(), "Разрешены только обычные файлы");
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        target.write_all(&buffer[..count])?;
    }
    ensure!(
        Stamp::of(&source.metadata()?) == Stamp::of(&before),
        "Исходник изменился при копировании"
    );
    copy_origin_attributes(&source, target);
    best_effort_metadata(target, &before)?;
    target.sync_all()?;
    Ok(())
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
                copy_regular(&path, &mut create_regular(&dst)?)?;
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
    // A partial copy can already contain writes from a different process.
    // On failure leave it at the temporary path recorded in the journal.
    if expected.directory {
        fs::create_dir(temporary)?;
        copy_directory(source, temporary, expected.stamp.dev, 0)?;
    } else {
        copy_regular(source, &mut create_regular(temporary)?)?;
    }
    // Read the bytes that actually reached the copy, including regular files.
    let snapshot = Snapshot::read(temporary)?;
    ensure!(
        expected.same_payload(&snapshot),
        "{}",
        crate::i18n::text(crate::i18n::configured_language(), "err.copy_changed")
    );
    sync_dir(
        temporary
            .parent()
            .context("Нет каталога для временной копии")?,
    )?;
    Ok(snapshot)
}
