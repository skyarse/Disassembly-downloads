use super::*;

fn simulate_legacy_journal(engine: &Engine) {
    engine
        .db
        .execute_batch(
            "ALTER TABLE batch_members DROP COLUMN original_folder;
         ALTER TABLE source_folders DROP COLUMN bound_after;",
        )
        .unwrap();
}

#[test]
fn undo_remembers_source_after_unwatch_restart_and_same_disk_replacement() {
    let (temp, mut engine) = fixture();
    let original = engine.config.root.clone();
    let archive = temp.path().join("Archive");
    fs::create_dir(&archive).unwrap();
    fs::write(original.join("note.txt"), b"original").unwrap();
    let token = ready(&mut engine);
    engine.move_one(&token, archive.to_str().unwrap()).unwrap();
    let id = engine.last_operation_id().unwrap();
    let mut cfg = engine.config.clone();
    cfg.root = temp.path().join("New inbox");
    fs::create_dir(&cfg.root).unwrap();
    engine.persist(cfg).unwrap();
    assert!(source_binding(&engine.db, &original).unwrap().is_none());
    drop(engine);
    let parked = temp.path().join("Parked");
    fs::rename(&original, &parked).unwrap();
    fs::create_dir(&original).unwrap();
    let mut engine = Engine::open(&temp.path().join("config"), &temp.path().join("state")).unwrap();
    let undo = json!({"op":"undo","id":id});
    assert_ne!(command(&mut engine, undo.clone())["error"], "");
    assert!(archive.join("note.txt").exists());
    assert!(!original.join("note.txt").exists());
    fs::remove_dir(&original).unwrap();
    fs::rename(parked, &original).unwrap();
    assert_eq!(command(&mut engine, undo)["error"], "");
    assert_eq!(fs::read(original.join("note.txt")).unwrap(), b"original");
}

#[test]
fn old_journal_upgrades_and_undo_still_checks_the_watched_folder() {
    let (temp, mut engine) = fixture();
    let root = engine.config.root.clone();
    let archive = temp.path().join("Archive");
    fs::create_dir(&archive).unwrap();
    fs::write(root.join("a.png"), b"a").unwrap();
    let id = ready(&mut engine);
    engine.move_one(&id, archive.to_str().unwrap()).unwrap();
    let batch = engine.history().unwrap()[0]["batch"].clone();
    simulate_legacy_journal(&engine);
    drop(engine);

    let parked = temp.path().join("offline");
    fs::rename(&root, &parked).unwrap();
    fs::create_dir(&root).unwrap();
    let mut engine = Engine::open(&temp.path().join("config"), &temp.path().join("state")).unwrap();
    engine.scan_at(Instant::now()).unwrap();
    assert_eq!(engine.source_errors.len(), 1);
    let undo = json!({"op":"undo_batch","id":batch});
    assert_ne!(command(&mut engine, undo.clone())["error"], "");
    assert!(archive.join("a.png").exists());
    assert!(!root.join("a.png").exists());
    fs::remove_dir(&root).unwrap();
    fs::rename(parked, &root).unwrap();
    assert_eq!(command(&mut engine, undo)["error"], "");
    assert_eq!(fs::read(root.join("a.png")).unwrap(), b"a");
}

#[test]
fn legacy_undo_rejects_missing_and_recreated_source_bindings() {
    let (temp, mut engine) = fixture();
    let root = engine.config.root.clone();
    let archive = temp.path().join("Archive");
    fs::create_dir(&archive).unwrap();
    fs::write(root.join("note.txt"), b"original").unwrap();
    let token = ready(&mut engine);
    engine.move_one(&token, archive.to_str().unwrap()).unwrap();
    let record = engine.history().unwrap().remove(0);
    let undo = json!({"op":"undo","id":record["id"]});
    let batch = json!({"op":"undo_batch","id":record["batch"]});
    let mut cfg = engine.config.clone();
    cfg.root = temp.path().join("New inbox");
    fs::create_dir(&cfg.root).unwrap();
    engine.persist(cfg).unwrap();
    simulate_legacy_journal(&engine);
    drop(engine);
    fs::rename(&root, temp.path().join("Parked")).unwrap();
    fs::create_dir(&root).unwrap();
    let open = || Engine::open(&temp.path().join("config"), &temp.path().join("state")).unwrap();
    let check = |engine: &mut Engine| {
        for request in [undo.clone(), batch.clone()] {
            let result = command(engine, request);
            assert!(result["error"].as_str().unwrap().contains("старой записи"));
            assert!(!root.join("note.txt").exists());
            assert_eq!(fs::read(archive.join("note.txt")).unwrap(), b"original");
        }
    };
    let mut engine = open();
    check(&mut engine);
    let mut cfg = engine.config.clone();
    cfg.root = root.clone();
    engine.persist(cfg).unwrap();
    engine.scan_at(Instant::now()).unwrap();
    assert!(source_binding(&engine.db, &root).unwrap().is_some());
    drop(engine);
    check(&mut open());
}

#[test]
fn firefox_download_waits_for_the_completed_file_before_sorting() {
    let (_temp, mut engine) = fixture();
    engine.config.mode = "automatic".into();
    let root = engine.config.root.clone();
    let file = root.join("фото.лето.png");
    let partial = root.join("фото.Abc_12-X.лето.png.part");
    fs::write(&file, b"").unwrap();
    fs::write(&partial, b"part").unwrap();
    let now = Instant::now();
    for secs in [0, 61, 180] {
        engine.tick_at(now + Duration::from_secs(secs)).unwrap();
        assert_eq!(engine.queue[0]["ready"], false);
        assert!(file.is_file() && partial.is_file());
        assert!(engine.history().unwrap().is_empty());
    }
    let preview = command(
        &mut engine,
        json!({"op":"test","condition":{"extensions":["png"],"pattern":""}}),
    );
    assert_eq!(preview["matches"], json!([]));
    fs::write(&partial, b"complete").unwrap();
    fs::rename(partial, &file).unwrap();
    for secs in [181, 240] {
        engine.tick_at(now + Duration::from_secs(secs)).unwrap();
        assert!(file.exists());
    }
    engine.tick_at(now + Duration::from_secs(241)).unwrap();
    assert_eq!(engine.history().unwrap().len(), 1);
    assert_eq!(
        fs::read(root.join("Картинки/фото.лето.png")).unwrap(),
        b"complete"
    );
    assert_eq!(fs::read_dir(root.join("Картинки")).unwrap().count(), 1);
}

#[test]
fn late_firefox_and_direct_markers_block_moves_and_trash() {
    for (name, partial, data) in [
        ("archive.tar.gz", "archive.Abc_12-X.tar.gz.part", ""),
        ("download", "download.7nO8a9BC.part", ""),
        ("photo.png", "photo.png.part", "partial data"),
    ] {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let file = root.join(name);
        fs::write(&file, data).unwrap();
        let token = ready(&mut engine);
        let plan = engine
            .plan_group(&token, "Sorted", &mut HashSet::new(), false)
            .unwrap();
        fs::write(root.join(partial), b"more").unwrap();
        assert!(engine.trash_selection(&[token]).is_err());
        let batch = engine.new_batch().unwrap();
        assert!(engine.execute_groups(&[plan], batch).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), data);
        assert!(!root.join("Sorted").exists());
    }
}

#[test]
fn unrelated_partial_names_do_not_block_finished_or_unrelated_files() {
    let (_temp, mut engine) = fixture();
    let root = engine.config.root.clone();
    fs::write(root.join("photo.png"), b"").unwrap();
    fs::write(root.join("photo.short.png.part"), b"other").unwrap();
    fs::write(root.join("photo.abcdefgh.jpg.part"), b"other").unwrap();
    fs::write(root.join("archive.zip"), b"saved").unwrap();
    fs::write(root.join("archive.20260101.zip.part"), b"other").unwrap();
    ready(&mut engine);
    assert_eq!(engine.queue.len(), 2);
    assert!(engine.queue.iter().all(|row| row["ready"] == true));
    assert!(!has_download_marker(&root.join("photo.png")));
}

#[test]
fn empty_placeholder_waits_for_browser_marker_then_full_stability_period() {
    let (_temp, mut engine) = fixture();
    engine.config.mode = "automatic".into();
    let root = engine.config.root.clone();
    let file = root.join("photo.png");
    let partial = root.join("photo.png.part");
    fs::write(&file, b"").unwrap();
    fs::write(&partial, b"part").unwrap();
    let now = Instant::now();
    engine.tick_at(now).unwrap();
    fs::write(&partial, b"partial").unwrap();
    engine.tick_at(now + Duration::from_secs(65)).unwrap();
    assert!(file.is_file() && partial.is_file());
    assert_eq!(engine.queue[0]["ready"], false);
    assert!(!root.join("Картинки").exists());
    let names = command(
        &mut engine,
        json!({"op":"test","condition":{"extensions":["png"],"pattern":""}}),
    );
    assert_eq!(names["matches"], json!([]));
    fs::remove_file(partial).unwrap();
    fs::write(&file, b"complete").unwrap();
    engine.tick_at(now + Duration::from_secs(66)).unwrap();
    engine.tick_at(now + Duration::from_secs(125)).unwrap();
    assert!(file.exists());
    engine.tick_at(now + Duration::from_secs(126)).unwrap();
    assert_eq!(
        fs::read(root.join("Картинки/photo.png")).unwrap(),
        b"complete"
    );
}

#[test]
fn late_partial_marker_blocks_move_and_trash_of_a_ready_empty_file() {
    let (_temp, mut engine) = fixture();
    let root = engine.config.root.clone();
    fs::write(root.join("a.png"), b"").unwrap();
    let token = ready(&mut engine);
    let plan = engine
        .plan_group(&token, "Sorted", &mut HashSet::new(), false)
        .unwrap();
    fs::write(root.join("a.png.CrDownload"), b"partial").unwrap();
    assert!(engine.trash_selection(&[token]).is_err());
    let batch = engine.new_batch().unwrap();
    assert!(engine.execute_groups(&[plan], batch).is_err());
    assert!(root.join("a.png").exists());
    assert!(!root.join("Sorted").exists());
}

#[test]
fn new_ambiguous_subtitles_cancel_an_old_move_or_trash_selection() {
    let (_temp, mut engine) = fixture();
    let root = engine.config.root.clone();
    fs::write(root.join("Show.mkv"), b"1").unwrap();
    fs::write(root.join("Show.ru.srt"), b"sub").unwrap();
    let id = ready(&mut engine);
    let plan = engine
        .plan_group(&id, "Sorted", &mut HashSet::new(), false)
        .unwrap();
    assert_eq!(plan.entries.len(), 2);
    fs::write(root.join("Show.mp4"), b"2").unwrap();
    let batch = engine.new_batch().unwrap();
    assert!(engine.execute_groups(&[plan], batch).is_err());
    assert!(engine.trash_selection(&[id]).is_err());
    assert!(root.join("Show.ru.srt").exists() && root.join("Show.mkv").exists());
    assert!(!root.join("Sorted").exists());
    ready(&mut engine);
    assert_eq!(engine.queue.len(), 3);
    assert!(engine.queue.iter().all(|row| row["manual_only"] == true));
    let video = engine
        .queue
        .iter()
        .find(|row| row["name"] == "Show.mkv")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(engine.trash_selection(&[video]).unwrap().len(), 1);
}

#[test]
fn linked_files_are_rejected_before_starting_a_group() {
    let (_temp, mut engine) = fixture();
    let root = engine.config.root.clone();
    fs::write(root.join("A.txt"), b"data").unwrap();
    fs::hard_link(root.join("A.txt"), root.join("B.txt")).unwrap();
    ready(&mut engine);
    let selected = engine
        .queue
        .iter()
        .map(|row| json!({"id":row["id"],"folder":"Bundle"}))
        .collect::<Vec<_>>();
    let result = command(
        &mut engine,
        json!({"op":"plan_move","items":selected,"bundle":true}),
    );
    assert_ne!(result["error"], "");
    assert!(engine.preview.is_none() && engine.history().unwrap().is_empty());
    assert!(!root.join("Bundle").exists());
    assert!(root.join("A.txt").exists() && root.join("B.txt").exists());
    fs::remove_file(root.join("B.txt")).unwrap();
    fs::write(root.join("B.txt"), b"data").unwrap();
    ready(&mut engine);
    let selected = engine
        .queue
        .iter()
        .map(|row| json!({"id":row["id"],"folder":"Bundle"}))
        .collect::<Vec<_>>();
    let result = command(
        &mut engine,
        json!({"op":"plan_move","items":selected,"bundle":true}),
    );
    assert_eq!(result["error"], "");
}

#[test]
fn blocked_file_stays_visible_until_read_access_returns() {
    let (_temp, mut engine) = fixture();
    engine.config.mode = "automatic".into();
    let root = engine.config.root.clone();
    let file = root.join("noaccess.png");
    fs::write(&file, b"data").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    if File::open(&file).is_ok() {
        return;
    }
    let now = Instant::now();
    engine.tick_at(now).unwrap();
    engine.tick_at(now + Duration::from_secs(61)).unwrap();
    assert_eq!(engine.queue[0]["blocked"], true);
    assert_eq!(engine.queue[0]["ready"], false);
    assert!(!engine.queue[0]["reason"].as_str().unwrap().is_empty());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    engine.tick_at(now + Duration::from_secs(62)).unwrap();
    assert_eq!(engine.queue[0]["blocked"], false);
    engine.tick_at(now + Duration::from_secs(123)).unwrap();
    assert!(root.join("Картинки/noaccess.png").is_file());
    assert_eq!(engine.history().unwrap().len(), 1);
}

#[test]
fn manual_scan_defers_digests_but_binds_actions_to_the_observed_file() {
    let (_temp, mut engine) = fixture();
    let root = engine.config.root.clone();
    let untouched = root.join("archive.unknown");
    File::create(&untouched)
        .unwrap()
        .set_len(128 * 1024 * 1024)
        .unwrap();
    let selected = root.join("picture.png");
    fs::write(&selected, b"photo").unwrap();
    ready(&mut engine);
    assert!(engine.queue.iter().all(|row| row["ready"] == true));
    assert!(engine.snapshots.is_empty());
    let id = engine
        .queue
        .iter()
        .find(|row| row["name"] == "picture.png")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let plan = engine
        .plan_group(&id, "Sorted", &mut HashSet::new(), false)
        .unwrap();
    assert_eq!(engine.snapshots.len(), 1);
    assert_eq!(
        plan.entries[0].snapshot.hash,
        Snapshot::read(&selected).unwrap().hash
    );
    fs::write(&untouched, b"changed").unwrap();
    let token = engine
        .queue
        .iter()
        .find(|row| row["name"] == "archive.unknown")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(engine.find_duplicates(&token, &root).is_err());
    assert!(engine
        .trash_selection(std::slice::from_ref(&token))
        .is_err());
    assert!(engine
        .plan_group(&token, "Sorted", &mut HashSet::new(), false)
        .is_err());
    assert!(untouched.exists());
}
