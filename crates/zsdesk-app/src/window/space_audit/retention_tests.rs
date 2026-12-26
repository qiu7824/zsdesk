use super::*;

fn scan_rule(f: &Fixture, rule: &Rule, rules: &Rules, running: &[&str]) -> Vec<Item> {
    let mut held = Retained::default();
    let live = running.iter().map(|s| s.to_string()).collect();
    let primary = inventory(
        rule,
        &f.root,
        &f.volume,
        rules,
        Some(&live),
        &AtomicBool::new(false),
        &mut Stats::default(),
        &mut 1000,
        &mut held,
    );
    primary.into_iter().chain(held.rows(rule)).collect()
}

fn reason(row: &Item) -> &str {
    assert!(row.review.as_ref().unwrap().action.is_none());
    row.retention_reason().unwrap()
}

#[test]
fn new_and_old_files_share_a_directory_but_not_a_selection_or_total() {
    let f = Fixture::new();
    let old = f.put("cache/old.tmp", 7);
    f.put("cache/recent.tmp", 6);
    f.put("cache/today.temp", 0);
    for n in [
        "~word.tmp",
        "sheet.xlsx.tmp",
        "draft.tmp",
        "keep.sv$",
        "chat.db",
        "notes.txt",
    ] {
        f.put(&format!("cache/{n}"), 1);
    }
    let rows = scan_rule(&f, &f.rule(Filter::Temporary), &Rules::default(), &[]);
    assert_eq!(rows.len(), 2);
    let a = rows[0].review.as_ref().unwrap().action.as_ref().unwrap();
    assert!(a.suggested());
    assert_eq!(a.members().unwrap(), vec![(old, 15)]);
    assert_eq!((rows[1].bytes, rows[1].count, rows[1].days), (30, 2, 0));
    assert!(reason(&rows[1]).contains("7 天"));
    assert_ne!(rows[0].result_path(), rows[1].result_path());
    assert_eq!(rows[0].path, rows[1].path);
}

#[test]
fn web_payloads_indexes_and_recent_files_are_counted_once() {
    let f = Fixture::new();
    let old = f.put("cache/f_0011aa", 14);
    f.put("cache/index", 15);
    f.put("cache/data_0", 15);
    f.put("cache/1234567890abcdef_0", 13);
    let mut spec = f.rule(Filter::Web);
    spec.owners = &["msedge"];
    let mut rules = Rules::default();
    let rows = scan_rule(&f, &spec, &rules, &[]);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows.iter().map(|x| x.bytes).sum::<u64>(), 60);
    let a = rows[0].review.as_ref().unwrap().action.as_ref().unwrap();
    assert!(!a.suggested());
    assert_eq!(a.members().unwrap(), vec![(old, 15)]);
    assert!(rows[1..]
        .iter()
        .any(|r| reason(r).contains("索引") && r.count == 2));
    assert!(rows[1..]
        .iter()
        .any(|r| reason(r).contains("14 天") && r.count == 1));
    let active = scan_rule(&f, &spec, &rules, &["msedge.exe"]);
    assert_eq!(active.iter().map(|x| x.bytes).sum::<u64>(), 60);
    assert!(active.iter().any(|r| reason(r).contains("运行中")));
    rules.recent_days = 28;
    let young = scan_rule(&f, &spec, &rules, &[]);
    assert_eq!(young.len(), 1);
    assert!(reason(&young[0]).contains("28 天"));
    assert_eq!(young[0].bytes, 60);
    f.put("cache/.zsdesk-keep", 0);
    assert!(scan_rule(&f, &spec, &rules, &[]).is_empty());
}

#[test]
fn recent_and_chat_dumps_are_inventory_only() {
    let f = Fixture::new();
    f.put("cache/app.exe.123.dmp", 29);
    f.put("cache/Weixin.exe.123.dmp", 60);
    f.put("cache/notes.dmp.txt", 12);
    f.put("cache/old-invalid.dmp", 30);
    let rows = scan_rule(&f, &f.rule(Filter::Dump), &Rules::default(), &[]);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|r| reason(r).contains("30 天")));
    assert!(rows.iter().any(|r| reason(r).contains("聊天应用")));
}

#[test]
fn windows_reports_recent_logs_and_dumps_without_offering_recycle() {
    let f = Fixture::new();
    for p in [
        "Windows/Temp/example.tmp",
        "Windows/Temp/setup.log",
        "Windows/Logs/CBS/CBS.log",
        "Windows/Logs/DISM/dism.log",
        "Windows/Minidump/kernel.dmp",
        "Windows/Temp/report.txt",
        "Windows/Logs/CBS/Saved/old.log",
    ] {
        f.put(p, 1);
    }
    let mut disk = f.volume.clone();
    disk.root = f.root.clone();
    disk.system = true;
    let mut seen = HashSet::new();
    assert!(discovery::system_files(
        &disk,
        Some(f.root.join("Windows")),
        &Rules::default(),
        &AtomicBool::new(false),
        &mut Stats::default(),
        &mut |e| {
            if let Event::Hit(row) = e {
                assert!(reason(&row).contains("Windows"));
                assert!(seen.insert(row.result_path().to_owned()));
                assert_eq!(row.count, 1);
            }
            true
        }
    ));
    assert_eq!(seen.len(), 5);
}

#[test]
fn qq_voice_directories_are_metadata_only() {
    let f = Fixture::new();
    for rel in [
        "Audio/2025-02/a.amr",
        "nt_qq/nt_data/Ptt/2025-02/b.silk",
        "Audio/2025-02/config.dat",
        "Audio/2025-02/voice.db",
        "other/2025-02/c.amr",
    ] {
        f.put(&format!("Tencent Files/1001/{rel}"), 99);
    }
    let mut count = 0;
    assert!(chat::selected_folder(
        &f.root.join("Tencent Files"),
        &Rules::default(),
        &AtomicBool::new(false),
        &mut |event| {
            if let Event::Hit(row) = event {
                assert_eq!(row.kind, "QQ · 2025-02 · 语音");
                assert!(row.is_attachment() && row.review.unwrap().action.is_none());
                count += row.count;
            }
            true
        }
    ));
    assert_eq!(count, 2);
}

#[test]
fn diagnostic_formats_require_exact_app_layout_and_explicit_opt_in() {
    let f = Fixture::new();
    let mut catalog = Vec::new();
    catalog::diagnostic_logs(&mut catalog, &f.root, &f.root.join("roam"));
    assert_eq!(catalog.len(), 2);
    for (dir, valid, newer, excluded, owner) in [
        (
            "Tencent/xwechat/log",
            "mm_20251201.xlog",
            "radium/main_20251202.xlog",
            &[
                "mm.mmap3",
                "other_20251202.xlog",
                "mm_20251310.xlog",
                "doc/mm_20251201.xlog",
                "radium/mm_20251201.xlog",
                "mm_20251201.xlog.bak",
                "msg.db",
                "session.log",
            ][..],
            "weixin.exe",
        ),
        (
            "Tencent/Logs",
            "TIM.tlg.1",
            "QQ.tlg.02",
            &[
                "WeSing.tlg.1",
                "QQ.tlg.1234",
                "TIM.tlg.bak",
                "TIM.tlg.1.txt",
                "test.tlg",
                "Perf/QQ.tlg.1",
            ][..],
            "tim.exe",
        ),
    ] {
        let rule = catalog.iter().find(|r| r.root.ends_with(dir)).unwrap();
        assert!(rule.extended && rule.kind == Filter::ChatLog);
        let put = |n: &str, age| f.put(&format!("roam/{dir}/{n}"), age);
        let old = put(valid, 14);
        put(newer, 13);
        for n in excluded {
            put(n, 40);
        }
        let mut rules = Rules::default();
        let disabled = scan_rule(&f, rule, &rules, &[]);
        assert_eq!(disabled.len(), 2, "{disabled:?}");
        assert!(disabled.iter().any(|r| reason(r).contains("未开启")));
        assert!(disabled.iter().any(|r| reason(r).contains("14 天")));
        rules.extended_apps = true;
        let rows = scan_rule(&f, rule, &rules, &[]);
        assert_eq!(rows.len(), 2);
        let action = rows[0].review.as_ref().unwrap().action.as_ref().unwrap();
        assert!(!action.suggested());
        assert_eq!(action.members().unwrap(), vec![(old.clone(), 15)]);
        assert_eq!(rows[1].count, 1);
        assert!(reason(&rows[1]).contains("14 天"));
        let busy = scan_rule(&f, rule, &rules, &[owner]);
        assert!(busy.iter().all(|r| r.retention_reason().is_some()));
        let plan = review::plan_for_test(action).unwrap();
        let profile = f.root.join("profile.json");
        let disabled = apply_plan(
            &plan,
            &profile,
            &AtomicBool::new(false),
            |_| panic!("extension disabled"),
            |_, _, _| {},
        );
        assert_eq!((disabled.0, disabled.1), (0, 1));
        rules.protect.push(key(&rule.root));
        assert!(scan_rule(&f, rule, &rules, &[]).is_empty());
    }
    let tim = catalog
        .iter()
        .find(|r| r.root.ends_with("Tencent/Logs"))
        .unwrap();
    f.put("roam/Tencent/Logs/TIM.tlg", 90);
    let rules = Rules {
        extended_apps: true,
        ..Default::default()
    };
    let rows = scan_rule(&f, tim, &rules, &[]);
    assert!(rows
        .iter()
        .any(|r| r.retention_reason().is_some_and(|s| s.contains("当前日志"))));
    assert_eq!(rows.iter().map(|r| r.count).sum::<u64>(), 3);
    assert!(!retention::diagnostic_log(
        &f.root,
        &f.root.join("TIM.tlg.1")
    ));
}
