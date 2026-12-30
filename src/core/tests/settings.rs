use super::*;

#[test]
fn import_protects_the_current_contents_of_every_new_only_source() {
    let (temp, mut engine) = fixture();
    let main = engine.config.root.clone();
    let camera = temp.path().join("Camera");
    fs::create_dir(&camera).unwrap();
    let mut cfg = engine.config.clone();
    cfg.only_new = true;
    cfg.sources.push(Source {
        path: camera.clone(),
        automatic: true,
        only_new: true,
    });
    fs::write(main.join("old.png"), b"a").unwrap();
    engine.persist(cfg).unwrap();
    let path = temp.path().join("settings-export.json");
    assert_eq!(
        command(&mut engine, json!({"op":"export","path":path}))["error"],
        ""
    );
    // Files arriving between export and import also belong to the backlog.
    for root in [&main, &camera] {
        fs::write(root.join("before.png"), b"b").unwrap();
    }
    let import = json!({"op":"import","path":path});
    let result = command(&mut engine, import.clone());
    assert_eq!(result["error"], "");
    assert!(engine.config.only_new && engine.config.sources[0].only_new);
    assert_eq!(engine.config.mode, "manual");
    assert_eq!(engine.queue.len(), 3);
    assert!(engine.queue.iter().all(|row| row["manual_only"] == true));

    let other = temp.path().join("Other");
    fs::create_dir(&other).unwrap();
    let mut cfg = engine.config.clone();
    cfg.root = other.clone();
    fs::write(other.join("old.png"), b"unrelated").unwrap();
    engine.persist(cfg).unwrap();
    ready(&mut engine);
    assert!(engine.config.only_new);
    assert!(engine.queue.iter().all(|row| row["manual_only"] == true));
    assert_eq!(command(&mut engine, import)["error"], "");
    assert!(engine.config.only_new && engine.config.sources[0].only_new);
    drop(engine);
    let mut engine = Engine::open(&temp.path().join("config"), &temp.path().join("state")).unwrap();
    for root in [&main, &camera] {
        fs::write(root.join("after.png"), b"new").unwrap();
    }
    let result = command(&mut engine, json!({"op":"set_mode","mode":"automatic"}));
    assert_eq!(result["error"], "");
    engine
        .tick_at(Instant::now() + Duration::from_secs(61))
        .unwrap();
    for root in [&main, &camera] {
        assert!(root.join("before.png").is_file());
        assert!(root.join("Картинки/after.png").is_file());
    }
    assert!(main.join("old.png").is_file());
}

#[test]
fn failed_import_keeps_original_backlog_and_settings() {
    let (temp, mut engine) = fixture();
    let main = engine.config.root.clone();
    let extra = temp.path().join("Other");
    fs::create_dir(&extra).unwrap();
    let mut cfg = engine.config.clone();
    cfg.only_new = true;
    cfg.sources.push(Source {
        path: extra.clone(),
        automatic: false,
        only_new: true,
    });
    engine.persist(cfg.clone()).unwrap();
    fs::write(main.join("new.png"), b"new").unwrap();
    let prior = fs::read(&engine.config_path).unwrap();
    cfg.theme = "dark".into();
    let path = temp.path().join("import.json");
    fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
    fs::rename(&extra, temp.path().join("offline")).unwrap();
    let result = command(&mut engine, json!({"op":"import","path":path}));
    assert_ne!(result["error"], "");
    assert_eq!(fs::read(&engine.config_path).unwrap(), prior);
    ready(&mut engine);
    assert_eq!(engine.queue[0]["manual_only"], false);
}

#[test]
fn import_rolls_back_backlog_on_settings_write_or_database_commit_failure() {
    for fail_write in [true, false] {
        let (temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let mut cfg = engine.config.clone();
        cfg.only_new = true;
        fs::write(root.join("old.png"), b"old").unwrap();
        engine.persist(cfg.clone()).unwrap();
        fs::write(root.join("new.png"), b"new").unwrap();
        let path = temp.path().join("import.json");
        cfg.theme = "dark".into();
        fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
        let settings = engine.config_path.clone();
        let prior = fs::read(&settings).unwrap();
        let backup = temp.path().join("prior.json");
        if fail_write {
            // Force the atomic rename to fail even when tests run as root.
            fs::rename(&settings, &backup).unwrap();
            fs::create_dir(&settings).unwrap();
        } else {
            // A deferred constraint fails after the settings file was written.
            engine
                .db
                .execute_batch(
                    "PRAGMA foreign_keys=ON;
                 CREATE TABLE reject_commit(
                     missing INTEGER REFERENCES batches(id) DEFERRABLE INITIALLY DEFERRED);
                 CREATE TRIGGER reject_baseline AFTER INSERT ON existing_files
                     BEGIN INSERT INTO reject_commit VALUES(-1); END;",
                )
                .unwrap();
        }
        let response = command(&mut engine, json!({"op":"import","path":path}));
        assert_ne!(response["error"], "");
        assert_ne!(engine.config.theme, "dark");
        if fail_write {
            fs::remove_dir(&settings).unwrap();
            fs::rename(backup, &settings).unwrap();
        }
        assert_eq!(fs::read(&settings).unwrap(), prior);
        drop(engine);
        let mut engine =
            Engine::open(&temp.path().join("config"), &temp.path().join("state")).unwrap();
        assert_eq!(
            command(&mut engine, json!({"op":"set_mode","mode":"automatic"}))["error"],
            ""
        );
        engine
            .tick_at(Instant::now() + Duration::from_secs(61))
            .unwrap();
        assert!(root.join("old.png").is_file());
        assert!(root.join("Картинки/new.png").is_file());
    }
}

#[test]
fn absolute_category_within_main_stays_fixed_for_a_second_source() {
    let (temp, mut engine) = fixture();
    let main = engine.config.root.clone();
    let fixed = main.join("Albums");
    let other = temp.path().join("Camera");
    fs::create_dir(&fixed).unwrap();
    fs::create_dir(&other).unwrap();
    let mut cfg = engine.config.clone();
    cfg.categories[0].folder = fixed.to_str().unwrap().into();
    cfg.sources.push(Source {
        path: other.clone(),
        automatic: false,
        only_new: false,
    });
    cfg.rules[0].source = Some(other.clone());
    engine.persist(cfg).unwrap();
    drop(engine);
    let mut engine = Engine::open(&temp.path().join("config"), &temp.path().join("state")).unwrap();
    fs::write(other.join("cat.png"), b"1").unwrap();
    let token = ready(&mut engine);
    assert_eq!(engine.queue[0]["destination"], json!(fixed));
    let parked = temp.path().join("Original");
    fs::rename(&main, &parked).unwrap();
    fs::create_dir_all(&fixed).unwrap();
    assert!(engine.move_one(&token, fixed.to_str().unwrap()).is_err());
    assert!(!fixed.join("cat.png").exists());
    fs::remove_dir(&fixed).unwrap();
    fs::remove_dir(&main).unwrap();
    fs::rename(parked, &main).unwrap();
    engine.move_one(&token, fixed.to_str().unwrap()).unwrap();
    assert!(fixed.join("cat.png").exists());
    assert!(!other.join("Albums").exists());

    let mut cfg = engine.config.clone();
    cfg.categories[0].folder = "Albums".into();
    engine.persist(cfg).unwrap();
    fs::write(other.join("dog.png"), b"2").unwrap();
    let token = ready(&mut engine);
    assert_eq!(engine.queue[0]["destination"], "Albums");
    engine.move_one(&token, "Albums").unwrap();
    assert!(other.join("Albums/dog.png").exists());
}

#[test]
fn rule_test_reports_missing_scope_without_widening_it() {
    let (temp, mut engine) = fixture();
    let other = temp.path().join("Camera");
    fs::create_dir(&other).unwrap();
    let mut cfg = engine.config.clone();
    cfg.sources.push(Source {
        path: other.clone(),
        automatic: false,
        only_new: false,
    });
    cfg.rules[0].source = Some(other.clone());
    engine.persist(cfg.clone()).unwrap();
    cfg.sources.clear();
    engine.persist(cfg).unwrap();
    fs::write(engine.config.root.join("only.png"), b"test").unwrap();
    let result = command(
        &mut engine,
        json!({"op":"test","source":other,"condition":{"extensions":["png"],"pattern":""}}),
    );
    assert!(result["error"].as_str().unwrap().contains("Camera"));
    assert_eq!(result["matches"], json!([]));
    ready(&mut engine);
    assert_eq!(engine.queue[0]["destination"], "");
}

#[test]
fn first_run_requires_a_confirmed_folder() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("Downloads");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.png"), b"new").unwrap();
    let mut engine = Engine::open(&temp.path().join("config"), &temp.path().join("state")).unwrap();
    engine.config.root = root;
    let mut cfg = engine.config.clone();
    cfg.categories[0].name = "Edited".into();
    let result = command(&mut engine, json!({"op":"save","config":cfg}));
    assert_ne!(result["error"], "");
    assert!(engine.first_run && engine.queue.is_empty());
    assert!(!engine.config_path.exists());
    let result = command(
        &mut engine,
        json!({"op":"save","config":cfg,"confirm_root":true}),
    );
    assert_eq!(result["error"], "");
    assert!(!engine.first_run);
    assert_eq!(engine.queue.len(), 1);
}

#[test]
fn rule_masks_count_unicode_characters_and_preserve_glob_escapes() {
    let (temp, mut engine) = fixture();
    for name in ["A.png", "К.png", "Ё.png", "猫.png", "ДЯ.png"] {
        fs::write(engine.config.root.join(name), b"png").unwrap();
    }
    let result = command(
        &mut engine,
        json!({"op":"test","condition":{"extensions":["png"],"pattern":"?.png"}}),
    );
    assert_eq!(result["error"], "");
    assert_eq!(
        result["matches"],
        json!(["A.png", "Ё.png", "К.png", "猫.png"])
    );
    let mut cfg = engine.config.clone();
    cfg.rules[0].condition.pattern = "[а-яё]?.png".into();
    cfg.exclusions.push(Condition {
        pattern: "к*".into(),
        ..Condition::default()
    });
    engine.persist(cfg).unwrap();
    ready(&mut engine);
    assert_eq!(engine.queue.len(), 4);
    assert!(engine.queue.iter().all(|row| row["name"] != "К.png"));
    assert!(engine
        .queue
        .iter()
        .any(|row| row["name"] == "ДЯ.png" && row["category_id"] == "pictures"));
    let mut condition = Condition {
        pattern: r"{тест,дом}\?.*".into(),
        ..Condition::default()
    };
    assert!(condition.matches(Path::new("ДОМ?.txt")));
    assert!(!condition.matches(Path::new("Дом1.txt")));
    condition.pattern = r"\\xd0*".into();
    assert!(condition.matches(Path::new(r"\xd0foo")));
    condition.pattern = "*.png".into();
    assert!(condition.matches(&temp.path().join(OsString::from_vec(b"\xff.png".to_vec()))));
    condition.pattern.clear();
    condition.extensions = vec!["тест".into()];
    assert!(condition.matches(Path::new("файл.ТЕСТ")));
}
