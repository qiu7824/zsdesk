use super::*;

fn old_bytecode(f: &Fixture, leaf: &str) -> PathBuf {
    let p = f.put(leaf, 48);
    let mut data = [0u8; 20];
    data[..4].copy_from_slice(&[0xa7, 0x0d, 0x0d, 0x0a]);
    fs::write(&p, data).unwrap();
    fs::File::options()
        .write(true)
        .open(&p)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(48 * 86400))
        .unwrap();
    p
}

#[test]
fn only_source_backed_cpython_files_are_offered_and_source_is_rechecked() {
    let f = Fixture::new();
    let source = f.put("project/Example.py", 80);
    let pyc = old_bytecode(&f, "project/__pycache__/Example.cpython-311.opt-2.pyc");
    old_bytecode(&f, "project/__pycache__/orphan.cpython-312.pyc");
    old_bytecode(&f, "project/__pycache__/Example.pyc");
    f.put("project/__pycache__/Example.cpython-310.pyc", 44);
    f.put("project/__pycache__/Example.cpython-312.pyc", 1);
    let rules = Rules::default();
    let c = Candidate {
        kind: tr("Python 字节码").into(),
        path: pyc.parent().unwrap().into(),
        advice: REVIEW,
        marker: None,
    };
    let stop = AtomicBool::new(false);
    assert!(residue::Bytecode::new(&c, &rules, None).is_none());
    assert!(
        residue::Bytecode::new(&c, &rules, Some(&HashSet::from(["python.exe".into()]))).is_none()
    );
    let mut batch = residue::Bytecode::new(&c, &rules, Some(&HashSet::new())).unwrap();
    let mut row = measure_with(&c, &rules, &stop, &mut 200, |p, m| {
        batch.visit(p, m, &f.volume, &rules)
    })
    .unwrap();
    let total = row.bytes;
    let mut out = batch.finish(&mut row, &f.root, &f.volume, &mut Stats::default());
    assert_eq!(out.len(), 1);
    let extra = out.pop().unwrap();
    assert_eq!(
        (extra.bytes + row.bytes, extra.count, row.count),
        (total, 1, 4)
    );
    let action = extra.review.unwrap().action.unwrap();
    assert!(!action.suggested());
    let plan = review::plan_for_test(&action).unwrap();
    assert_eq!(plan.entries(), [(pyc.clone(), 20)]);
    fs::remove_file(source).unwrap();
    let result = apply_plan(
        &plan,
        &f.root.join("profile.json"),
        &stop,
        |_| panic!("orphan must stay"),
        |_, _, _| {},
    );
    assert_eq!((result.0, result.1), (0, 1));
    assert!(pyc.exists());
}

#[test]
fn virtual_environment_only_offers_bytecode_under_lib() {
    let f = Fixture::new();
    for name in [
        "pyvenv.cfg",
        "Scripts/python.exe",
        "Lib/site-packages/p/tool.py",
        "Scripts/tool.py",
    ] {
        f.put(&format!("env/{name}"), 80);
    }
    let pyc = old_bytecode(
        &f,
        "env/Lib/site-packages/p/__pycache__/tool.cpython-312.pyc",
    );
    old_bytecode(&f, "env/Scripts/__pycache__/tool.cpython-312.pyc");
    let rules = Rules::default();
    let c = Candidate {
        kind: tr(PYTHON.0).into(),
        path: f.root.join("env"),
        advice: KEEP,
        marker: None,
    };
    let mut batch = residue::Bytecode::new(&c, &rules, Some(&HashSet::new())).unwrap();
    let mut row = measure_with(&c, &rules, &AtomicBool::new(false), &mut 200, |p, m| {
        batch.visit(p, m, &f.volume, &rules)
    })
    .unwrap();
    let out = batch.finish(&mut row, &f.root, &f.volume, &mut Stats::default());
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].sample, pyc);
    assert_eq!(row.count, 4);
}

#[test]
fn wesing_preserves_two_newest_even_after_selection_changes() {
    let f = Fixture::new();
    let rules = Rules::default();
    let rule = catalog::definitions(&f.root, &rules, false)
        .into_iter()
        .find(|r| r.kind == Filter::WeSing)
        .unwrap();
    let log = |offset: u64| {
        f.put(
            &format!("WeSingCache/Log/WeSing/WeSing(221.214)2026100{offset}014954.log"),
            60 - offset,
        )
    };
    let oldest = log(1);
    let middle = log(2);
    let newest = log(3);
    f.put("WeSingCache/Log/WeSing/recording.wav", 99);
    f.put("WeSingCache/Log/WeSing/custom.log", 99);
    let action = f.find(&rule).unwrap().review.unwrap().action.unwrap();
    assert!(!action.suggested());
    let plan = review::plan_for_test(&action).unwrap();
    assert_eq!(plan.entries(), [(oldest, 15)]);
    fs::remove_file(newest).unwrap();
    let result = apply_plan(
        &plan,
        &f.root.join("profile.json"),
        &AtomicBool::new(false),
        |_| panic!("last two"),
        |_, _, _| {},
    );
    assert_eq!((result.0, result.1), (0, 1));
    assert!(middle.exists());
}

#[test]
fn task_artifacts_are_bounded_read_only_hints_and_zero_length_entries_count() {
    let f = Fixture::new();
    let parent = "codex操作目录/tasks/demo";
    for leaf in [
        "render.cjs",
        "edit.json",
        "Stage.jsx",
        "memory-fixture.py",
        "native_acl_benchmark.py",
        "temp/memory-library/001-Memory-tone.wav",
        "plates/1.png",
        "stage-bundle/index.html",
        "backup/original.png",
    ] {
        f.put(&format!("{parent}/{leaf}"), 60);
    }
    let empty = f.put(&format!("{parent}/native-acl-benchmark-75000/empty"), 60);
    fs::write(empty, []).unwrap();
    let stop = AtomicBool::new(false);
    let rules = Rules::default();
    let (_, roots) = discovery::roots(&f.root, &rules, false, &stop);
    let hints = roots
        .into_iter()
        .filter(|(_, kind, _)| kind.is_some_and(|k| residue::sample_kind(tr(k.0))))
        .collect::<Vec<_>>();
    assert_eq!(hints.len(), 4);
    let mut hits = vec![];
    discovery::development(
        &f.volume,
        &f.root,
        &rules,
        hints,
        &stop,
        &mut Stats::default(),
        &mut |event| {
            if let Event::Hit(row) = event {
                hits.push(row);
            }
            true
        },
    )
    .unwrap();
    assert_eq!(hits.len(), 4);
    assert!(hits
        .iter()
        .all(|r| r.review.as_ref().unwrap().action.is_none()));
    assert!(hits.iter().any(|r| r.count == 1 && r.bytes == 0));
}
