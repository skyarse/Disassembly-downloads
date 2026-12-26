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
        Ok(root)
    }

    pub(super) fn plan_group(
        &self,
        token: &str,
        folder: &str,
        reserved: &mut HashSet<PathBuf>,
        bundle: bool,
    ) -> Result<MoveGroup> {
        let pending = self
            .pending
            .get(token)
            .context("Предпросмотр устарел. Обновите очередь")?;
        let snapshot = pending
            .snapshot
            .as_ref()
            .context("Файл ещё не готов к перемещению")?;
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
                let title = download_origin::title_for_file(&db, &pending.path, &snapshot.stamp)?;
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
        snapshot: &Snapshot,
        error: &anyhow::Error,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO operations(source,destination,snapshot,state,message) VALUES(?1,?2,?3,'error',?4)",
            params![bytes(source), bytes(destination), serde_json::to_string(snapshot)?, format!("{error:#}")],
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
                for (_, source, destination, snapshot) in &rows {
                    let source = from_bytes(source.clone());
                    ensure!(
                        !present(&source),
                        "Исходный путь уже занят: {}",
                        source.display()
                    );
                    let target = from_bytes(destination.clone());
                    serde_json::from_str::<Snapshot>(snapshot)?
                        .verify_stamp(&target)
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

    pub(super) fn execute_groups(&mut self, groups: &[MoveGroup], batch: i64) -> Result<()> {
        let mut paths = HashSet::new();
        for group in groups {
            let primary = &group.entries[0];
            let root = self.registered_root(&primary.source)?;
            let (directory, device) =
                self.resolve_destination(root, Path::new(&group.folder), false)?;
            if !primary.snapshot.directory && media::video(&primary.source) {
                let origins_db = download_origin::open_readonly(&self.state_directory);
                let current =
                    self.subtitle_catalog(&self.source_entries(root)?, origins_db.as_ref());
                if let Some(subtitles) = current.files.get(&primary.source) {
                    for subtitle in subtitles {
                        if group.entries.iter().any(|entry| &entry.source == subtitle) {
                            continue;
                        }
                        let deferred = self.db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM deferred WHERE path=?1)",
                            [bytes(subtitle)],
                            |row| row.get::<_, bool>(0),
                        )?;
                        ensure!(deferred, "Появились новые субтитры. Обновите предпросмотр");
                    }
                }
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
                item.snapshot.verify_stamp(&item.source)?;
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
            transaction.execute(
                "INSERT INTO batch_members(operation,batch,group_head,original_device) VALUES(?1,?2,?3,?4)",
                params![id, batch, head, original_volume],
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
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM copies WHERE operation=?1 AND fingerprint IS NOT NULL)",
            [id],
            |row| row.get(0),
        )?)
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
            let _ = download_origin::carry_in(
                &self.state_directory,
                expected,
                &moved,
                Some(destination),
            );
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
        let staged = payload::stage(source, &temporary, expected)
            .with_context(|| format!("Не удалось подготовить копию: {}", temporary.display()))?;
        self.db.execute(
            "UPDATE copies SET fingerprint=?2 WHERE operation=?1",
            params![id, serde_json::to_string(&staged)?],
        )?;
        if let Some(tree) = &source_tree {
            if let Err(error) = tree.verify(source, false) {
                let _ = payload::remove_tree(&temporary);
                return Err(error);
            }
        }
        ensure!(
            Stamp::of(&fs::symlink_metadata(source)?) == expected.stamp,
            "Файл изменился во время переноса"
        );
        ensure!(
            staged.stamp.dev == device && fs::metadata(destination_parent)?.dev() == device,
            "Диск назначения отключён или изменился"
        );
        rename_noreplace(&temporary, destination)?;
        let published = if !expected.directory {
            let meta = fs::symlink_metadata(destination)?;
            let stamp = Stamp::of(&meta);
            ensure!(
                stamp.dev == staged.stamp.dev
                    && stamp.ino == staged.stamp.ino
                    && stamp.size == staged.stamp.size
                    && stamp.mtime == staged.stamp.mtime
                    && stamp.mtime_ns == staged.stamp.mtime_ns,
                "Итоговая копия не прошла проверку"
            );
            Snapshot {
                stamp,
                hash: staged.hash.clone(),
                directory: false,
            }
        } else {
            let read = Snapshot::read(destination)?;
            ensure!(
                staged.same_content(&read),
                "Итоговая копия не прошла проверку"
            );
            read
        };
        ensure!(
            Stamp::of(&fs::symlink_metadata(source)?) == expected.stamp,
            "Исходник изменился"
        );
        rename_noreplace(source, &holding)?;
        let mut source_changed = false;
        let ready = (|| -> Result<()> {
            let source_ok = verify_source_before_removal(&holding, expected, source_tree.as_ref());
            if let Err(error) = source_ok {
                source_changed = true;
                return Err(error);
            }
            ensure!(
                fs::metadata(destination_parent)?.dev() == device
                    && Stamp::of(&fs::symlink_metadata(destination)?) == published.stamp,
                "Копия недоступна или изменилась"
            );
            Ok(())
        })();
        if let Err(error) = ready {
            rename_noreplace(&holding, source)
                .with_context(|| format!("{error:#}. Исходник: {}", holding.display()))?;
            if source_changed
                && fs::metadata(destination_parent).is_ok_and(|meta| meta.dev() == device)
                && fs::symlink_metadata(destination)
                    .is_ok_and(|meta| Stamp::of(&meta) == published.stamp)
            {
                if expected.directory {
                    let _ = payload::remove_tree(destination);
                } else {
                    let _ = fs::remove_file(destination);
                }
            }
            return Err(error);
        }
        let removed = if expected.directory {
            payload::remove_tree(&holding)
        } else {
            fs::remove_file(&holding)
        };
        removed.with_context(|| {
            format!(
                "Копия проверена, но не удалось убрать остаток исходника: {}",
                holding.display()
            )
        })?;
        sync_dir(source_parent)?;
        let _ = super::download_origin::carry_in(
            &self.state_directory,
            expected,
            &published,
            Some(destination),
        );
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

    pub(super) fn find_duplicates(&self, token: &str, root: &Path) -> Result<(Vec<String>, usize)> {
        let item = self.pending.get(token).context("Предпросмотр устарел")?;
        let source = item
            .snapshot
            .as_ref()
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

    pub(super) fn trash_items(&mut self, ids: &[String]) -> (usize, Option<anyhow::Error>) {
        let lang = crate::i18n::resolve_language(&self.config.language);
        let mut seen = HashSet::new();
        let mut paths = Vec::new();
        for id in ids {
            let Some(item) = self.pending.get(id) else {
                return (
                    0,
                    Some(anyhow::anyhow!(
                        "{}",
                        crate::i18n::text(lang, "err.preview_stale")
                    )),
                );
            };
            if let Err(error) = self.registered_root(&item.path) {
                return (0, Some(error));
            }
            let Some(snapshot) = item.snapshot.as_ref() else {
                return (
                    0,
                    Some(anyhow::anyhow!(
                        "{}",
                        crate::i18n::text(lang, "err.not_ready_trash")
                    )),
                );
            };
            if let Err(error) = snapshot.verify_stamp(&item.path) {
                return (0, Some(error));
            }
            if seen.insert(item.path.clone()) {
                paths.push(item.path.clone());
            }
            for companion in &item.companions {
                if let Some(comp_snap) = self.snapshots.get(companion) {
                    if let Err(error) = comp_snap.verify_stamp(companion) {
                        return (0, Some(error));
                    }
                    if seen.insert(companion.clone()) {
                        paths.push(companion.clone());
                    }
                }
            }
        }
        self.preview = None;
        let mut trashed = 0;
        for path in paths {
            if let Err(error) = move_to_trash(&path) {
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

fn verify_source_before_removal(
    holding: &Path,
    expected: &Snapshot,
    source_tree: Option<&payload::TreeManifest>,
) -> Result<()> {
    let held_stamp = Stamp::of(&fs::symlink_metadata(holding)?);
    ensure!(
        held_stamp.dev == expected.stamp.dev
            && held_stamp.ino == expected.stamp.ino
            && held_stamp.size == expected.stamp.size
            && held_stamp.mtime == expected.stamp.mtime
            && held_stamp.mtime_ns == expected.stamp.mtime_ns,
        "Исходник изменился"
    );
    if let Some(tree) = source_tree {
        tree.verify(holding, true)?;
    }
    Ok(())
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

fn xdg_trash_fallback(path: &Path) -> Result<()> {
    let data = crate::browser_bridge::host_data_local_dir().context("Не найдена папка данных")?;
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
        if info.write_all(info_body.as_bytes()).is_err() || info.sync_all().is_err() {
            let _ = fs::remove_file(&info_path);
            continue;
        }
        match rename_noreplace(path, &target_path) {
            Ok(()) => return Ok(()),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                let _ = fs::remove_file(&info_path);
                continue;
            }
            Err(_) => {
                let _ = fs::remove_file(&info_path);
                bail!("Не удалось переместить файл в корзину");
            }
        }
    }
    bail!("Не удалось выбрать имя в корзине")
}

fn move_to_trash(path: &Path) -> Result<()> {
    if host_command("gio")
        .args(["trash", "--"])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
    {
        return Ok(());
    }
    for cli in ["kioclient", "kioclient5"] {
        if host_command(cli)
            .args(["--noninteractive", "move", "--"])
            .arg(path)
            .arg("trash:/")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
        {
            return Ok(());
        }
    }
    xdg_trash_fallback(path)
}
