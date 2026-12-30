use super::*;

const COMPOUND_EXTENSIONS: &[&str] = &[
    "tar.gz", "tar.xz", "tar.zst", "tar.bz2", "tar.lz", "tar.lz4", "tar.br",
];

pub(super) fn split_compound_extension<'a>(
    name: &'a str,
    extra_extensions: &[&str],
) -> Option<(&'a str, &'a str)> {
    let bytes = name.as_bytes();
    COMPOUND_EXTENSIONS
        .iter()
        .copied()
        .chain(extra_extensions.iter().copied())
        .filter(|ext| ext.contains('.'))
        .filter_map(|ext| {
            let ext_bytes = ext.as_bytes();
            let start = bytes.len().checked_sub(ext_bytes.len())?;
            (start > 1
                && bytes[start - 1] == b'.'
                && bytes[start..].eq_ignore_ascii_case(ext_bytes))
            .then(|| (&name[..start - 1], &name[start..]))
        })
        .max_by_key(|(_, ext)| ext.len())
}

pub(super) fn numbered_name(
    source: &Path,
    primary: Option<&Path>,
    number: usize,
    extra_extensions: &[&str],
    is_dir: bool,
) -> OsString {
    let filename = source.file_name().unwrap();
    if number == 1 {
        return filename.to_os_string();
    }
    if let Some(primary) = primary {
        let stem = primary.file_stem().unwrap().to_string_lossy();
        let name = filename.to_string_lossy();
        let index = name
            .char_indices()
            .nth(stem.chars().count())
            .map_or(name.len(), |(index, _)| index);
        return format!("{} ({number}){}", &name[..index], &name[index..]).into();
    }
    if is_dir {
        let mut name = filename.to_os_string();
        name.push(format!(" ({number})"));
        return name;
    }
    if let Some((stem, extension)) = filename
        .to_str()
        .and_then(|text| split_compound_extension(text, extra_extensions))
    {
        return format!("{stem} ({number}).{extension}").into();
    }
    let mut name = source.file_stem().unwrap_or(filename).to_os_string();
    name.push(format!(" ({number})"));
    if let Some(extension) = source.extension() {
        name.push(".");
        name.push(extension);
    }
    name
}

fn companion_renamed_path(
    source: &Path,
    original_primary: &Path,
    renamed_primary: &Path,
) -> PathBuf {
    let orig_stem = original_primary
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let new_stem = renamed_primary
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let name = source.file_name().unwrap().to_string_lossy();
    let index = name
        .char_indices()
        .nth(orig_stem.chars().count())
        .map_or(name.len(), |(index, _)| index);
    PathBuf::from(format!("{new_stem}{}", &name[index..]))
}

impl Engine {
    fn registered_root<'a>(&self, path: &'a Path) -> Result<&'a Path> {
        let root = path.parent().context("Нет исходной папки")?;
        ensure!(
            self.config
                .watched_folders()
                .any(|source| source.path == root)
                && root.canonicalize()? == root,
            "Исходная папка изменилась или больше не отслеживается"
        );
        self.validate_location(path, true)?;
        ensure!(
            !has_download_marker(path),
            "{}",
            crate::i18n::text(
                crate::i18n::resolve_language(&self.config.language),
                "reason.downloading"
            )
        );
        Ok(root)
    }

    pub(super) fn plan_group(
        &mut self,
        token: &str,
        folder: &str,
        reserved: &mut HashSet<PathBuf>,
        bundle: bool,
    ) -> Result<MoveGroup> {
        self.prepare_action(token)?;
        let pending = self
            .pending
            .get(token)
            .context("Предпросмотр устарел. Обновите очередь")?;
        let snapshot = &self.snapshots[&pending.path];
        let root = self.registered_root(&pending.path)?;
        let (directory, device) = self.resolve_destination(root, Path::new(folder), false)?;
        ensure!(
            !directory.starts_with(&pending.path),
            "Нельзя переместить комплект внутрь него самого"
        );
        let sources = std::iter::once((pending.path.as_path(), snapshot))
            .chain(
                pending
                    .companions
                    .iter()
                    .map(|path| (path.as_path(), &self.snapshots[path])),
            )
            .collect::<Vec<_>>();
        let rule_extensions = self
            .config
            .rules
            .iter()
            .flat_map(|rule| rule.condition.extensions.iter().map(String::as_str))
            .collect::<Vec<_>>();
        let renamed_primary = (self.config.rename_numeric_from_page
            && !bundle
            && !snapshot.directory)
            .then(|| {
                let db = download_origin::open_readonly(&self.state_directory)?;
                let title = download_origin::title_for_file(&db, &pending.path, snapshot)?;
                download_origin::numeric_renamed_filename(&pending.path, &title, &rule_extensions)
            })
            .flatten()
            .map(PathBuf::from);
        let named_sources = sources
            .iter()
            .enumerate()
            .map(|(index, (source, _))| {
                if let Some(renamed) = renamed_primary.as_deref() {
                    if index == 0 {
                        renamed.to_path_buf()
                    } else {
                        companion_renamed_path(source, &pending.path, renamed)
                    }
                } else {
                    source.to_path_buf()
                }
            })
            .collect::<Vec<_>>();
        let primary = (!pending.companions.is_empty()).then_some(named_sources[0].as_path());
        let targets = (1..=10000)
            .find_map(|number| {
                let targets = named_sources
                    .iter()
                    .zip(&sources)
                    .map(|(named, (_, snap))| {
                        directory.join(numbered_name(
                            named,
                            primary,
                            number,
                            &rule_extensions,
                            snap.directory,
                        ))
                    })
                    .collect::<Vec<_>>();
                (targets.iter().collect::<HashSet<_>>().len() == targets.len()
                    && targets
                        .iter()
                        .all(|target| !present(target) && !reserved.contains(target)))
                .then_some(targets)
            })
            .context("Не удалось выбрать свободные имена назначения")?;
        if bundle {
            ensure!(
                sources
                    .iter()
                    .zip(&targets)
                    .all(|((source, _), target)| source.file_name() == target.file_name()),
                "В папке уже есть файл с таким именем. Выберите пустую папку для комплекта"
            );
        }
        reserved.extend(targets.iter().cloned());
        let entries = sources
            .into_iter()
            .zip(targets)
            .map(|((source, snapshot), destination)| PlannedEntry {
                source: source.to_path_buf(),
                destination,
                snapshot: snapshot.clone(),
                device,
            })
            .collect();
        Ok(MoveGroup {
            token: token.into(),
            folder: folder.into(),
            entries,
        })
    }

    pub(super) fn new_batch(&self) -> Result<i64> {
        self.db.execute("INSERT INTO batches DEFAULT VALUES", [])?;
        Ok(self.db.last_insert_rowid())
    }
    pub(super) fn record_move_error(
        &self,
        source: &Path,
        destination: &Path,
        snapshot: Option<&Snapshot>,
        error: &anyhow::Error,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO operations(source,destination,snapshot,state,message) VALUES(?1,?2,?3,'error',?4)",
            params![bytes(source), bytes(destination), serde_json::to_string(&snapshot)?, format!("{error:#}")],
        )?;
        Ok(())
    }
    pub(super) fn plan_view(&self) -> Value {
        self.preview.as_ref().map_or(Value::Null, |plan| {
            let entries = plan.groups.iter().flat_map(|group| &group.entries).map(|entry| {
                json!({"source": entry.source.to_string_lossy(), "destination": entry.destination.to_string_lossy(),
                    "copy": entry.device != entry.snapshot.stamp.dev})
            }).collect::<Vec<_>>();
            json!({"id": plan.id, "entries": entries, "bundle": plan.bundle})
        })
    }

    pub(super) fn undo_selection(&mut self, id: i64, batch: bool) -> Result<(usize, Vec<String>)> {
        let mut groups = Vec::new();
        if batch {
            let mut query = self.db.prepare(
                "SELECT DISTINCT group_head FROM batch_members WHERE batch=?1 ORDER BY group_head DESC",
            )?;
            groups.extend(
                query
                    .query_map([id], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        } else {
            let group = self.db.query_row(
                "SELECT group_head FROM batch_members WHERE operation=?1",
                [id],
                |row| row.get::<_, i64>(0),
            );
            match group {
                Ok(group) => groups.push(group),
                Err(rusqlite::Error::QueryReturnedNoRows) => {
                    self.undo(id)?;
                    return Ok((1, Vec::new()));
                }
                Err(error) => return Err(error.into()),
            }
        }
        let mut restored = 0;
        let mut errors = Vec::new();
        for group in groups {
            let rows = self.db.prepare(
                "SELECT o.id,o.source,o.destination,o.snapshot FROM operations o JOIN batch_members b ON b.operation=o.id
                 WHERE b.group_head=?1 AND o.state='moved' ORDER BY o.id DESC",
            )?.query_map([group], |row| Ok((row.get::<_,i64>(0)?,row.get::<_,Vec<u8>>(1)?,row.get::<_,Vec<u8>>(2)?,row.get::<_,String>(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let preflight = (|| -> Result<()> {
                for (id, source, destination, snapshot) in &rows {
                    let source = from_bytes(source.clone());
                    let snapshot = serde_json::from_str::<Snapshot>(snapshot)?;
                    self.check_restore_folder(*id, &source, snapshot.stamp.dev)?;
                    ensure!(
                        !present(&source),
                        "Исходный путь уже занят: {}",
                        source.display()
                    );
                    let target = from_bytes(destination.clone());
                    snapshot
                        .verify_entry(&target)
                        .with_context(|| target.display().to_string())?;
                }
                Ok(())
            })();
            if let Err(error) = preflight {
                errors.push(format!("{error:#}"));
                continue;
            }
            for (operation, _, _, _) in rows {
                match self.undo(operation) {
                    Ok(()) => restored += 1,
                    Err(error) => {
                        errors.push(format!("{error:#}"));
                        break;
                    }
                }
            }
        }
        Ok((restored, errors))
    }

    fn check_subtitles(&self, pending: &Pending) -> Result<()> {
        if !media::video(&pending.path) {
            return Ok(());
        }
        let root = self.registered_root(&pending.path)?;
        let origins_db = download_origin::open_readonly(&self.state_directory);
        let current = self.subtitle_catalog(&self.source_entries(root)?.0, origins_db.as_ref());
        let actual = current
            .files
            .get(&pending.path)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let changed = crate::i18n::text(&self.config.language, "err.subtitles_changed");
        // A second video may have made previously paired subtitles ambiguous.
        ensure!(
            pending.companions.iter().all(|sub| actual.contains(sub)),
            "{changed}"
        );
        for sub in actual {
            ensure!(
                pending.companions.contains(sub) || self.is_deferred(sub)?,
                "{changed}"
            );
        }
        Ok(())
    }

    pub(super) fn execute_groups(&mut self, groups: &[MoveGroup], batch: i64) -> Result<()> {
        let mut paths = HashSet::new();
        for group in groups {
            let primary = &group.entries[0];
            ensure!(
                self.pending
                    .get(&group.token)
                    .is_some_and(|item| item.ready),
                "{}",
                crate::i18n::text(&self.config.language, "err.preview_stale")
            );
            let root = self.registered_root(&primary.source)?;
            let (directory, device) =
                self.resolve_destination(root, Path::new(&group.folder), false)?;
            if !primary.snapshot.directory {
                self.check_subtitles(&self.pending[&group.token])?;
            }
            for item in &group.entries {
                ensure!(
                    item.destination.parent() == Some(directory.as_path()) && item.device == device,
                    "Диск назначения изменился после предпросмотра"
                );
                ensure!(paths.insert(&item.source), "Один файл выбран несколько раз");
                ensure!(
                    !present(&item.destination),
                    "Назначение уже занято: {}",
                    item.destination.display()
                );
                self.registered_root(&item.source)?;
                item.snapshot.verify_entry(&item.source)?;
            }
        }

        let transaction = self.db.transaction()?;
        let mut operations = Vec::new();
        let mut group_head = None;
        for (group, item) in groups
            .iter()
            .flat_map(|group| group.entries.iter().map(move |item| (group, item)))
        {
            transaction.execute(
                "INSERT INTO operations(source,destination,snapshot,state) VALUES(?1,?2,?3,'planned')",
                params![bytes(&item.source), bytes(&item.destination), serde_json::to_string(&item.snapshot)?],
            )?;
            let id = transaction.last_insert_rowid();
            let head = *group_head.get_or_insert(id);
            let source_parent = item.source.parent().context("Нет исходной папки")?;
            let original_volume = volume_id(source_parent)?;
            let folder = mark_identity(&original_volume, &fs::symlink_metadata(source_parent)?);
            ensure!(
                source_matches(&transaction, source_parent, &original_volume)?,
                "{}",
                crate::i18n::text(&self.config.language, "err.source_changed")
            );
            transaction.execute(
                "INSERT INTO batch_members(operation,batch,group_head,original_device,original_folder) VALUES(?1,?2,?3,?4,?5)",
                params![id, batch, head, original_volume, folder],
            )?;
            operations.push((id, group, item));
        }
        transaction.commit()?;

        let mut finished = Vec::new();
        for (index, (id, plan, item)) in operations.iter().enumerate() {
            let result = (|| -> Result<Snapshot> {
                let root = self.registered_root(&item.source)?;
                let (dir, dev) = self.resolve_destination(root, Path::new(&plan.folder), true)?;
                ensure!(
                    Some(dir.as_path()) == item.destination.parent() && dev == item.device,
                    "Диск назначения изменился"
                );
                self.transfer(
                    *id,
                    "move",
                    &item.source,
                    &item.destination,
                    &item.snapshot,
                    item.device,
                )
            })();
            match result {
                Ok(moved) => {
                    self.finish_transfer(
                        *id,
                        &item.source,
                        &item.destination,
                        &item.snapshot,
                        &moved,
                        "moved",
                        "",
                    )?;
                    self.db.execute(
                        "DELETE FROM manual_only WHERE path=?1",
                        [bytes(&item.source)],
                    )?;
                    if item.snapshot.directory {
                        self.directories.remove(&item.source);
                    }
                    finished.push(*id);
                }
                Err(error) => {
                    let state = if present(&item.source) && !self.copy_has_progress(*id)? {
                        "error"
                    } else {
                        "needs_review"
                    };
                    self.db.execute(
                        "UPDATE operations SET state=?2,message=?3 WHERE id=?1",
                        params![id, state, format!("{error:#}")],
                    )?;
                    for (skipped, _, _) in &operations[index + 1..] {
                        self.db.execute("UPDATE operations SET state='error',message='Перенос комплекта остановлен' WHERE id=?1", [skipped])?;
                    }
                    for moved in finished.into_iter().rev() {
                        if let Err(undo) = self.undo(moved) {
                            self.db.execute(
                                "UPDATE operations SET message=?2 WHERE id=?1",
                                params![
                                    moved,
                                    format!("Не удалось вернуть часть комплекта: {undo:#}")
                                ],
                            )?;
                        }
                    }
                    return Err(error);
                }
            }
        }
        for group in groups {
            self.pending.remove(&group.token);
        }
        Ok(())
    }

    pub(super) fn move_one_in_batch(
        &mut self,
        token: &str,
        folder: &str,
        batch: i64,
    ) -> Result<()> {
        let group = self.plan_group(token, folder, &mut HashSet::new(), false)?;
        self.execute_groups(&[group], batch)
    }

    pub(super) fn copy_has_progress(&self, id: i64) -> Result<bool> {
        match self.db.query_row(
            "SELECT temporary, fingerprint IS NOT NULL FROM copies WHERE operation=?1",
            [id],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, bool>(1)?)),
        ) {
            Ok((temporary, verified)) => Ok(verified || present(&from_bytes(temporary))),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn transfer(
        &self,
        id: i64,
        direction: &str,
        source: &Path,
        destination: &Path,
        expected: &Snapshot,
        device: u64,
    ) -> Result<Snapshot> {
        expected.verify(source)?;
        if direction == "undo" {
            self.check_restore_folder(id, destination, device)?;
        }
        ensure!(
            !has_download_marker(source),
            "{}",
            crate::i18n::text(&self.config.language, "reason.downloading")
        );
        let destination_parent = destination.parent().context("Нет целевой папки")?;
        let source_parent = source.parent().context("Нет исходной папки")?;
        ensure!(
            fs::metadata(destination_parent)?.dev() == device,
            "Диск назначения отключён или изменился"
        );
        if device == expected.stamp.dev {
            rename_noreplace(source, destination)?;
            let meta = fs::symlink_metadata(destination)?;
            let moved_stamp = Stamp::of(&meta);
            let moved = if !expected.directory
                && moved_stamp.dev == expected.stamp.dev
                && moved_stamp.ino == expected.stamp.ino
                && moved_stamp.size == expected.stamp.size
                && moved_stamp.mtime == expected.stamp.mtime
                && moved_stamp.mtime_ns == expected.stamp.mtime_ns
            {
                Snapshot {
                    stamp: moved_stamp,
                    hash: expected.hash.clone(),
                    directory: false,
                }
            } else {
                let read = Snapshot::read(destination)?;
                ensure!(
                    expected.same_content(&read),
                    "Файл изменился во время переноса"
                );
                read
            };
            return Ok(moved);
        }

        let temporary =
            destination_parent.join(format!(".downloads-triage-{id}-{direction}-copy.part"));
        let holding =
            source_parent.join(format!(".downloads-triage-{id}-{direction}-original.part"));
        self.db.execute(
            "INSERT OR REPLACE INTO copies(operation,direction,temporary,holding,fingerprint) VALUES(?1,?2,?3,?4,NULL)",
            params![id, direction, bytes(&temporary), bytes(&holding)],
        )?;
        let source_tree = if expected.directory {
            Some(payload::tree_manifest(source)?)
        } else {
            None
        };
        let staged = payload::stage(source, &temporary, expected, &self.config.language)
            .with_context(|| {
                crate::i18n::format(
                    &self.config.language,
                    "err.stage_copy",
                    &[("path", temporary.display().to_string())],
                )
            })?;
        self.db.execute(
            "UPDATE copies SET fingerprint=?2 WHERE operation=?1",
            params![id, serde_json::to_string(&staged)?],
        )?;
        if let Some(tree) = &source_tree {
            tree.verify(source, false)
                .with_context(|| temporary.display().to_string())?;
        }
        expected.verify_stamp(source)?;
        ensure!(
            staged.stamp.dev == device && fs::metadata(destination_parent)?.dev() == device,
            "Диск назначения отключён или изменился"
        );
        ensure!(
            !has_download_marker(source),
            "{}",
            crate::i18n::text(&self.config.language, "reason.downloading")
        );
        if direction == "undo" {
            self.check_restore_folder(id, destination, device)?;
        }
        rename_noreplace(&temporary, destination)?;
        expected.verify_stamp(source)?;
        rename_noreplace(source, &holding)?;
        let published = finish_copy(
            source,
            &holding,
            destination,
            expected,
            &staged,
            source_tree.as_ref(),
            &self.config.language,
        )?;
        sync_dir(source_parent)?;
        Ok(published)
    }

    pub(super) fn recover_copy(
        &self,
        id: i64,
        direction: &str,
        old: &Path,
        new: &Path,
        expected: &Snapshot,
    ) -> Result<Option<(bool, Option<Snapshot>, String)>> {
        let row = self.db.query_row(
            "SELECT temporary,holding,fingerprint FROM copies WHERE operation=?1 AND direction=?2",
            params![id, direction],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        );
        let (temporary, holding, fingerprint) = match row {
            Ok(row) => row,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let temporary = from_bytes(temporary);
        let holding = from_bytes(holding);
        let staged = fingerprint
            .map(|data| serde_json::from_str::<Snapshot>(&data))
            .transpose()?;
        let final_file = Snapshot::read(new).ok().filter(|file| {
            staged
                .as_ref()
                .is_some_and(|staged| staged.same_content(file))
        });
        let source_parent_ok = old.parent().is_some_and(|directory| {
            directory
                .canonicalize()
                .is_ok_and(|canonical| canonical == directory)
                && fs::metadata(directory).is_ok_and(|meta| meta.dev() == expected.stamp.dev)
        });
        let missing = |path: &Path| {
            fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        if final_file.is_some() && source_parent_ok && missing(old) && missing(&holding) {
            return Ok(Some((
                true,
                final_file,
                "Перенос восстановлен по журналу".into(),
            )));
        }
        let mut message =
            "Копирование было прервано. Проверьте исходный и конечный пути".to_owned();
        if present(&holding) {
            if source_parent_ok
                && (direction != "move"
                    || self
                        .check_restore_folder(id, old, expected.stamp.dev)
                        .is_ok())
                && missing(old)
                && Snapshot::read(&holding).is_ok_and(|snapshot| expected.same_content(&snapshot))
                && rename_noreplace(&holding, old).is_ok()
            {
                message.push_str(". Исходник возвращён на место");
            } else {
                message.push_str(&format!(
                    ". Исходник сохранён под временным именем: {}",
                    holding.display()
                ));
            }
        }
        if present(&temporary) {
            message.push_str(&format!(". Временная копия: {}", temporary.display()));
        }
        Ok(Some((false, None, message)))
    }

    pub(super) fn find_duplicates(
        &mut self,
        token: &str,
        root: &Path,
    ) -> Result<(Vec<String>, usize)> {
        self.prepare_action(token)?;
        let item = self.pending.get(token).context("Предпросмотр устарел")?;
        let source = self
            .snapshots
            .get(&item.path)
            .filter(|snapshot| !snapshot.directory)
            .context("Выберите готовый файл")?;
        source.verify(&item.path)?;
        let root = root.canonicalize().context("Папка для поиска недоступна")?;
        ensure!(root.is_dir(), "Выберите папку для поиска");
        let mut stack = vec![root];
        let mut visited = HashSet::new();
        let mut result = Vec::new();
        let mut skipped = 0usize;
        while let Some(directory) = stack.pop() {
            let Ok(metadata) = fs::symlink_metadata(&directory) else {
                skipped += 1;
                continue;
            };
            if !metadata.is_dir() || !visited.insert((metadata.dev(), metadata.ino())) {
                continue;
            }
            let Ok(entries) = fs::read_dir(&directory) else {
                skipped += 1;
                continue;
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    skipped += 1;
                    continue;
                };
                let path = entry.path();
                let Ok(metadata) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if metadata.is_dir() {
                    stack.push(path);
                } else if metadata.is_file()
                    && metadata.len() == source.stamp.size
                    && (metadata.dev(), metadata.ino()) != (source.stamp.dev, source.stamp.ino)
                    && path != item.path
                    && Snapshot::read(&path).is_ok_and(|snapshot| source.same_payload(&snapshot))
                {
                    result.push(path.to_string_lossy().into_owned());
                }
            }
        }
        result.sort();
        Ok((result, skipped))
    }

    pub(super) fn trash_selection(&mut self, ids: &[String]) -> Result<Vec<(PathBuf, Snapshot)>> {
        let lang = crate::i18n::resolve_language(&self.config.language);
        let mut seen = HashSet::new();
        let mut identities = HashSet::new();
        let mut files = Vec::new();
        for id in ids {
            self.prepare_action(id)?;
        }
        for id in ids {
            let item = self
                .pending
                .get(id)
                .with_context(|| crate::i18n::text(lang, "err.preview_stale"))?;
            if !self.snapshots[&item.path].directory {
                self.check_subtitles(item)?;
            }
            for path in std::iter::once(&item.path).chain(&item.companions) {
                if !seen.insert(path) {
                    continue;
                }
                self.registered_root(path)?;
                let snapshot = self
                    .snapshots
                    .get(path)
                    .with_context(|| crate::i18n::text(lang, "err.not_ready_trash"))?;
                snapshot.verify_entry(path)?;
                ensure!(
                    identities.insert((snapshot.stamp.dev, snapshot.stamp.ino)),
                    "{}",
                    crate::i18n::text(lang, "err.linked_selection")
                );
                files.push((path.clone(), snapshot.clone()));
            }
        }
        Ok(files)
    }

    pub(super) fn trash_items(&mut self, ids: &[String]) -> (usize, Option<anyhow::Error>) {
        let files = match self.trash_selection(ids) {
            Ok(files) => files,
            Err(error) => return (0, Some(error)),
        };
        self.preview = None;
        let mut trashed = 0;
        for (path, snapshot) in files {
            let result = move_to_trash(&path, || {
                self.registered_root(&path)?;
                snapshot.verify_stamp(&path)?;
                if snapshot.directory {
                    self.directory_manifests
                        .get(&path)
                        .with_context(|| {
                            crate::i18n::text(&self.config.language, "err.preview_stale")
                        })?
                        .verify(&path, false)?;
                }
                Ok(())
            });
            if let Err(error) = result {
                return (trashed, Some(error));
            }
            self.directories.remove(&path);
            let _ = self
                .db
                .execute("DELETE FROM deferred WHERE path=?1", [bytes(&path)]);
            let _ = self
                .db
                .execute("DELETE FROM manual_only WHERE path=?1", [bytes(&path)]);
            trashed += 1;
        }
        (trashed, None)
    }
}

// The destination is already visible to other applications. A rollback must
// never delete it, even if the original changed while the copy was in progress.
fn finish_copy(
    source: &Path,
    holding: &Path,
    destination: &Path,
    expected: &Snapshot,
    staged: &Snapshot,
    source_tree: Option<&payload::TreeManifest>,
    language: &str,
) -> Result<Snapshot> {
    let check = (|| -> Result<_> {
        let copied_tree = if expected.directory {
            Some(payload::tree_manifest(destination)?)
        } else {
            None
        };
        let published = Snapshot::read(destination)?;
        ensure!(
            staged.same_content(&published) && expected.same_payload(&published),
            "{}",
            crate::i18n::text(language, "err.copy_changed")
        );
        let held = Snapshot::read(holding)?;
        ensure!(
            expected.same_content(&held),
            "{}",
            crate::i18n::text(language, "err.file_changed")
        );
        payload::verify_dolphin_attributes(holding, destination, source_tree, language)?;
        if let Some(tree) = source_tree {
            tree.verify(holding, true)?;
        }
        if let Some(tree) = &copied_tree {
            tree.verify(destination, false)?;
        }
        published.verify_stamp(destination)?;
        held.verify_stamp(holding)?;
        Ok((published, copied_tree))
    })();
    let review = |key, path: &Path| {
        crate::i18n::format(
            language,
            key,
            &[
                ("source", path.display().to_string()),
                ("destination", destination.display().to_string()),
            ],
        )
    };
    let (published, copied_tree) = match check {
        Ok(value) => value,
        Err(error) => {
            rename_noreplace(holding, source)
                .with_context(|| format!("{error:#}. {}", review("err.copy_review", holding)))?;
            return Err(error).context(review("err.copy_review", source));
        }
    };
    let removed = match (source_tree, copied_tree.as_ref()) {
        (Some(tree), Some(copy)) => tree.remove_copied(holding, destination, copy),
        (None, None) => fs::remove_file(holding).map_err(anyhow::Error::from),
        _ => Err(anyhow::anyhow!(crate::i18n::text(
            language,
            "err.copy_changed"
        ))),
    };
    removed.with_context(|| review("err.copy_cleanup", holding))?;
    Ok(published)
}

fn current_deletion_date() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&now, &mut tm) }.is_null() {
        return "2026-01-01T00:00:00".into();
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn xdg_trash_fallback(
    path: &Path,
    data: &Path,
    verify: impl Fn() -> Result<()>,
    rename: impl Fn(&Path, &Path) -> Result<()>,
) -> Result<()> {
    let files_dir = data.join("Trash/files");
    let info_dir = data.join("Trash/info");
    fs::create_dir_all(&files_dir)?;
    fs::create_dir_all(&info_dir)?;
    let source_dev = fs::symlink_metadata(path)?.dev();
    let trash_dev = fs::metadata(&files_dir)?.dev();
    ensure!(
        source_dev == trash_dev,
        "Не удалось переместить файл с другого диска в корзину без gio/kioclient"
    );
    let raw_name = path
        .file_name()
        .context("Недопустимое имя файла")?
        .to_string_lossy();
    let name = download_origin::truncate_utf8_bytes(&raw_name, 225);
    let encoded_path: String = path
        .as_os_str()
        .as_bytes()
        .iter()
        .map(|&byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    let deletion_date = current_deletion_date();
    let info_body = format!("[Trash Info]\nPath={encoded_path}\nDeletionDate={deletion_date}\n");
    for index in 1..=10000usize {
        let candidate_name = if index == 1 {
            name.to_string()
        } else {
            format!("{name}.{index}")
        };
        let info_path = info_dir.join(format!("{candidate_name}.trashinfo"));
        let target_path = files_dir.join(&candidate_name);
        if present(&target_path) {
            continue;
        }
        let mut info = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&info_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };
        // Make the restore record durable before publishing the file in Trash.
        let prepared = (|| -> Result<()> {
            info.write_all(info_body.as_bytes())?;
            info.sync_all()?;
            sync_dir(&info_dir)?;
            verify()
        })();
        if let Err(error) = prepared {
            let _ = fs::remove_file(&info_path);
            return Err(error);
        }
        match rename(path, &target_path) {
            Ok(()) => return Ok(()),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                let _ = fs::remove_file(&info_path);
                continue;
            }
            Err(error) => {
                // rename_noreplace can fail to sync a directory after a successful
                // rename. Keep the restore record unless the move clearly failed.
                if present(path)
                    && fs::symlink_metadata(&target_path)
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                {
                    let _ = fs::remove_file(&info_path);
                }
                return Err(error).with_context(|| target_path.display().to_string());
            }
        }
    }
    bail!("Не удалось выбрать имя в корзине")
}

fn trash_with_tools(
    path: &Path,
    verify: &impl Fn() -> Result<()>,
    mut run: impl FnMut(&mut std::process::Command) -> bool,
) -> Result<bool> {
    for cli in ["gio", "kioclient", "kioclient5"] {
        let mut command = host_command(cli);
        if cli == "gio" {
            command.args(["trash", "--"]).arg(path);
        } else {
            command
                .args(["--noninteractive", "move", "--"])
                .arg(path)
                .arg("trash:/");
        }
        // A failed helper may have taken long enough for the selection to change.
        verify()?;
        if run(&mut command) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn move_to_trash(path: &Path, verify: impl Fn() -> Result<()>) -> Result<()> {
    if trash_with_tools(path, &verify, |command| {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })? {
        return Ok(());
    }
    let data = crate::browser_bridge::host_data_local_dir().context("Не найдена папка данных")?;
    xdg_trash_fallback(path, &data, verify, rename_noreplace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tests::other_device;

    #[test]
    fn trash_rechecks_after_each_failed_helper() {
        for replace_on in 1..=2 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("example.bin");
            fs::write(&path, b"old").unwrap();
            let snapshot = Snapshot::read(&path).unwrap();
            let mut attempts = 0;
            let result = trash_with_tools(&path, &|| snapshot.verify_stamp(&path), |_| {
                attempts += 1;
                if attempts == replace_on {
                    fs::write(&path, b"new version").unwrap();
                }
                false
            });
            assert!(result.is_err());
            assert_eq!(attempts, replace_on);
            assert_eq!(fs::read(path).unwrap(), b"new version");
        }
    }

    #[test]
    fn trash_fallback_rechecks_before_rename_and_cleans_unused_record() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let path = data.join("example.bin");
        fs::write(&path, b"old").unwrap();
        let snapshot = Snapshot::read(&path).unwrap();
        fs::write(&path, b"new version").unwrap();
        let result = xdg_trash_fallback(
            &path,
            data,
            || snapshot.verify_stamp(&path),
            rename_noreplace,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(path).unwrap(), b"new version");
        assert!(!data.join("Trash/files/example.bin").exists());
        assert!(!data.join("Trash/info/example.bin.trashinfo").exists());
    }

    #[test]
    fn trash_fallback_keeps_restore_record_after_rename_sync_failure() {
        for renamed in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path();
            let path = data.join("example.bin");
            let target = data.join("Trash/files/example.bin");
            let info = data.join("Trash/info/example.bin.trashinfo");
            fs::write(&path, b"contents").unwrap();
            let error = xdg_trash_fallback(
                &path,
                data,
                || Ok(()),
                |from, to| {
                    if renamed {
                        fs::rename(from, to)?;
                    }
                    Err(std::io::Error::from_raw_os_error(libc::EIO).into())
                },
            )
            .unwrap_err();
            assert!(error.to_string().contains(target.to_str().unwrap()));
            if renamed {
                assert!(!path.exists());
                assert_eq!(fs::read(target).unwrap(), b"contents");
                assert!(fs::read_to_string(info).unwrap().contains("example.bin"));
            } else {
                assert_eq!(fs::read(path).unwrap(), b"contents");
                assert!(!target.exists());
                assert!(!info.exists());
            }
        }
    }

    #[test]
    fn rollback_keeps_concurrent_edits_on_both_sides_of_a_directory_move() {
        for edit_source in [false, true] {
            let from = tempfile::tempdir().unwrap();
            let to = other_device();
            let source = from.path().join("Game");
            let holding = from.path().join(".original.part");
            let destination = to.path().join("Game");
            fs::create_dir_all(source.join("data")).unwrap();
            fs::write(source.join("data/save"), b"initial").unwrap();
            let expected = Snapshot::read(&source).unwrap();
            let manifest = payload::tree_manifest(&source).unwrap();
            let staged = payload::stage(&source, &destination, &expected, "en").unwrap();
            rename_noreplace(&source, &holding).unwrap();
            if edit_source {
                fs::write(holding.join("data/save"), b"updated").unwrap();
                fs::write(destination.join("data/uncopied"), b"new").unwrap();
            } else {
                fs::write(destination.join("data/save"), b"changed").unwrap();
            }
            let error = finish_copy(
                &source,
                &holding,
                &destination,
                &expected,
                &staged,
                Some(&manifest),
                "en",
            )
            .unwrap_err();
            assert!(error.to_string().contains(source.to_str().unwrap()));
            assert!(error.to_string().contains(destination.to_str().unwrap()));
            assert!(!holding.exists());
            if edit_source {
                assert_eq!(fs::read(source.join("data/save")).unwrap(), b"updated");
                assert_eq!(fs::read(destination.join("data/uncopied")).unwrap(), b"new");
            } else {
                assert_eq!(fs::read(source.join("data/save")).unwrap(), b"initial");
                assert_eq!(fs::read(destination.join("data/save")).unwrap(), b"changed");
            }
        }
    }

    #[test]
    fn missing_dolphin_tag_in_copy_keeps_the_whole_original_bundle() {
        let from = tempfile::tempdir().unwrap();
        let to = other_device();
        let source = from.path().join("Album");
        let holding = from.path().join(".original.part");
        let destination = to.path().join("Album");
        fs::create_dir_all(source.join("sub")).unwrap();
        fs::write(source.join("sub/a.png"), b"a").unwrap();
        fs::write(source.join("sub/b.png"), b"b").unwrap();
        let tag = c"user.xdg.tags";
        let original = File::open(source.join("sub/a.png")).unwrap();
        let result = unsafe {
            libc::fsetxattr(
                original.as_raw_fd(),
                tag.as_ptr(),
                b"keep".as_ptr().cast(),
                4,
                0,
            )
        };
        assert_eq!(result, 0);
        let expected = Snapshot::read(&source).unwrap();
        let manifest = payload::tree_manifest(&source).unwrap();
        let staged = payload::stage(&source, &destination, &expected, "en").unwrap();
        let copy = File::open(destination.join("sub/a.png")).unwrap();
        assert_eq!(
            unsafe { libc::fremovexattr(copy.as_raw_fd(), tag.as_ptr()) },
            0
        );
        rename_noreplace(&source, &holding).unwrap();
        let error = finish_copy(
            &source,
            &holding,
            &destination,
            &expected,
            &staged,
            Some(&manifest),
            "en",
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("Dolphin"));
        assert!(!holding.exists());
        assert_eq!(fs::read(source.join("sub/a.png")).unwrap(), b"a");
        assert_eq!(fs::read(source.join("sub/b.png")).unwrap(), b"b");
    }

    #[test]
    fn final_copy_check_reads_actual_bytes_even_if_metadata_matches() {
        let from = tempfile::tempdir().unwrap();
        let to = other_device();
        let source = from.path().join("file");
        let holding = from.path().join(".original.part");
        let destination = to.path().join("file");
        fs::write(&source, b"original").unwrap();
        let expected = Snapshot::read(&source).unwrap();
        fs::write(&destination, b"modified").unwrap();
        // Simulate a bad write reported as successful before metadata was saved.
        let staged = Snapshot {
            stamp: Stamp::of(&fs::metadata(&destination).unwrap()),
            ..expected.clone()
        };
        rename_noreplace(&source, &holding).unwrap();
        finish_copy(
            &source,
            &holding,
            &destination,
            &expected,
            &staged,
            None,
            "en",
        )
        .unwrap_err();
        assert_eq!(fs::read(source).unwrap(), b"original");
        assert_eq!(fs::read(destination).unwrap(), b"modified");
    }

    #[test]
    fn cleanup_preserves_new_files_in_the_held_original() {
        let temp = tempfile::tempdir().unwrap();
        let holding = temp.path().join("held");
        let copy = temp.path().join("copy");
        for folder in [&holding, &copy] {
            fs::create_dir_all(folder.join("data")).unwrap();
            fs::write(folder.join("data/save"), b"initial").unwrap();
        }
        let originals = payload::tree_manifest(&holding).unwrap();
        let saved = payload::tree_manifest(&copy).unwrap();
        fs::write(holding.join("data/extra"), b"new entry").unwrap();
        assert!(originals.remove_copied(&holding, &copy, &saved).is_err());
        assert_eq!(fs::read(holding.join("data/extra")).unwrap(), b"new entry");
        assert_eq!(fs::read(holding.join("data/save")).unwrap(), b"initial");
        assert_eq!(fs::read(copy.join("data/save")).unwrap(), b"initial");
    }
}
