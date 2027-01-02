//! Additional project cache signatures. These checks are used on both sides
//! of the confirmation dialog. No project script or interpreter is invoked.
use super::*;
use std::os::windows::fs::FileExt;

pub(in super::super) fn sample_kind(label: &str) -> bool {
    ["压力测试样本", "合成音频测试样本", "视频渲染中间文件"]
        .iter()
        .any(|s| label == tr(s))
}

pub(super) fn wesing_log(n: &str) -> bool {
    let Some((version, date)) = n
        .strip_prefix("wesing(")
        .and_then(|s| s.strip_suffix(".log"))
        .and_then(|s| s.split_once(')'))
    else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    version
        .split_once('.')
        .is_some_and(|(a, b)| digits(a) && digits(b))
        && date.len() == 14
        && date.starts_with("20")
        && digits(date)
        && ("01"..="12").contains(&&date[4..6])
        && ("01"..="31").contains(&&date[6..8])
        && &date[8..10] < "24"
        && &date[10..12] < "60"
        && &date[12..] < "60"
}

pub(super) fn recent_logs(root: &Path, stop: &AtomicBool) -> Option<HashSet<PathBuf>> {
    let mut latest = Vec::new();
    for (i, entry) in fs::read_dir(root).ok()?.enumerate() {
        if i >= 4096 || stop.load(Ordering::Acquire) {
            return None;
        }
        let entry = entry.ok()?;
        let p = entry.path();
        if !wesing_log(&name(&p)) {
            continue;
        }
        let m = entry.metadata().ok()?;
        if regular(&m) && m.is_file() {
            latest.push((m.modified().ok()?, p));
            latest.sort_unstable_by(|a, b| b.cmp(a));
            latest.truncate(2);
        }
    }
    Some(latest.into_iter().map(|(_, p)| p).collect())
}

pub(super) fn python_source(p: &Path) -> Option<PathBuf> {
    let cache = p.parent()?;
    if name(cache) != "__pycache__" {
        return None;
    }
    let stem = p.file_name()?.to_str()?.strip_suffix(".pyc")?;
    let stem = stem
        .strip_suffix(".opt-1")
        .or_else(|| stem.strip_suffix(".opt-2"))
        .unwrap_or(stem);
    let (module, minor) = stem.rsplit_once(".cpython-3")?;
    if !(1..=2).contains(&minor.len())
        || !minor.bytes().all(|b| b.is_ascii_digit())
        || module.is_empty()
        || !module
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return None;
    }
    Some(cache.parent()?.join(format!("{module}.py")))
}

pub(super) fn source_allowed(source: &Path, rules: &Rules) -> bool {
    !blocked(source, rules)
        && !rules.blocked(source)
        && !review::pinned_file(source)
        && fs::symlink_metadata(source).is_ok_and(|m| regular(&m) && m.is_file() && m.len() > 0)
}

pub(super) fn bytecode_header(file: &fs::File) -> bool {
    let mut header = [0u8; 16];
    file.seek_read(&mut header, 0).ok() == Some(header.len())
        && header[2..4] == *b"\r\n"
        && (3390..4000).contains(&u16::from_le_bytes([header[0], header[1]]))
        && matches!(
            u32::from_le_bytes(header[4..8].try_into().unwrap()),
            0 | 1 | 3
        )
}

pub(super) fn python_root(root: &Path, rules: &Rules) -> bool {
    if name(root) == "__pycache__" {
        return true;
    }
    // Only the Windows virtual environment layout is traversed for bulk bytecode.
    name(root) == "lib"
        && root.parent().is_some_and(|env| {
            file(env, "pyvenv.cfg")
                && plain_dir(&env.join("Scripts"))
                && file(&env.join("Scripts"), "python.exe")
                && !same_env(env, "VIRTUAL_ENV")
                && !same_env(env, "CONDA_PREFIX")
                && !rules.blocked(env)
                && !held(env)
        })
}

// Collect candidates during the existing size walk. Only check the parent
// chain once per __pycache__ directory during discovery; apply_plan checks
// it again for every file, including after a partial selection.
pub(super) struct Bytecode {
    rule: Rule,
    files: Vec<(PathBuf, Stamp)>,
    parent: Option<(PathBuf, bool)>,
    limited: bool,
}
impl Bytecode {
    pub(super) fn new(
        candidate: &Candidate,
        rules: &Rules,
        live: Option<&HashSet<String>>,
    ) -> Option<Self> {
        if candidate.marker.is_some() {
            return None;
        }
        let root = if candidate.kind == tr(PYTHON.0) {
            candidate.path.join("Lib")
        } else if candidate.kind == tr("Python 字节码") {
            candidate.path.clone()
        } else {
            return None;
        };
        let rule = Rule {
            root,
            kind: Filter::Bytecode,
            owners: &["python", "py.exe", "pip.", "pyinstaller", "uv."],
            extended: false,
            label: "Python 旧字节码",
            depth: 32,
        };
        if busy(&rule, live) || !python_root(&rule.root, rules) {
            return None;
        }
        Some(Self {
            rule,
            files: Vec::new(),
            parent: None,
            limited: false,
        })
    }
    pub(super) fn visit(&mut self, p: &Path, m: &fs::Metadata, disk: &Disk, rules: &Rules) {
        if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pyc"))
            || !p.starts_with(&self.rule.root)
        {
            return;
        }
        if self.files.len() >= 100_000 {
            self.limited = true;
            return;
        }
        let Some(source) = python_source(p) else {
            return;
        };
        let Some(parent) = p.parent() else {
            return;
        };
        if self.parent.as_ref().is_none_or(|(dir, _)| dir != parent) {
            self.parent = Some((
                parent.to_owned(),
                valid_parent(&disk.root, &self.rule, p, rules),
            ));
        }
        if !self.parent.as_ref().is_some_and(|(_, ok)| *ok)
            || review::pinned_file(p)
            || rules.blocked(p)
            || blocked(p, rules)
            || !accepted(Filter::Bytecode, p, m, rules)
            || !source_allowed(&source, rules)
        {
            return;
        }
        let Ok((file, stamp)) = open_file(p, false) else {
            return;
        };
        if stamp.volume == disk.serial
            && stamp.len == m.len()
            && Some(stamp.time) == m.modified().ok()
            && bytecode_header(&file)
        {
            self.files.push((p.to_owned(), stamp));
        }
    }
    pub(super) fn finish(
        self,
        row: &mut Item,
        scope: &Path,
        disk: &Disk,
        stats: &mut Stats,
    ) -> Vec<Item> {
        stats.limited |= self.limited;
        let mut out = Vec::new();
        for chunk in self.files.chunks(12_000) {
            let bytes = chunk.iter().map(|(_, s)| s.len).sum::<u64>();
            let count = chunk.len() as u64;
            if row.bytes < bytes || row.count < count {
                break;
            }
            let days = chunk
                .iter()
                .map(|(_, s)| s.time.elapsed().unwrap_or_default().as_secs() / 86400)
                .min()
                .unwrap_or_default();
            let plan = Plan {
                disk: disk.clone(),
                scope: scope.to_owned(),
                rule: self.rule.clone(),
                recommended: false,
                files: chunk.to_vec(),
            };
            let (sample, stamp) = &chunk[0];
            out.push(Item {
                path: sample.clone(), sample: sample.clone(), kind: self.rule.label.into(), days, bytes, count,
                advice: "保留源码和运行环境",
                review: Some(Review {
                    action: Some(review::batch(sample.clone(), stamp.clone(), Arc::new(plan))),
                    detail: format!("{count} 个旧字节码文件，已核对同名源码。缺少源码的文件、解释器和依赖保留。"),
                    ..Default::default()
                }),
            });
            row.bytes -= bytes;
            row.count -= count;
        }
        if !out.is_empty() {
            row.sample = row.path.clone();
            row.advice = "其余内容，保留";
            row.review = Some(skipped_detail(format!(
                "其余 {} 个文件保留，已排除单列的旧字节码。",
                row.count
            )));
        }
        out
    }
}

pub(in super::super) fn pyinstaller_root(p: &Path) -> bool {
    let Some(build) = p.parent() else {
        return false;
    };
    let Some(project) = build.parent() else {
        return false;
    };
    let stem = name(p);
    name(build) == "build"
        && simple(&stem)
        && file(project, &format!("{stem}.spec"))
        && file(project, &format!("{stem}.py"))
        && file(p, "Analysis-00.toc")
        && file(p, "PYZ-00.toc")
        && file(p, "PYZ-00.pyz")
        && file(p, &format!("{stem}.pkg"))
}

pub(super) fn pack_entry(root: &Path, parts: &[&str], folder: bool) -> bool {
    let stem = name(root);
    match parts {
        ["localpycs"] => folder,
        ["localpycs", "pyimod01_archive.pyc"
        | "pyimod02_importers.pyc"
        | "pyimod03_ctypes.pyc"
        | "pyimod04_pywin32.pyc"
        | "struct.pyc"] => !folder,
        [leaf] if !folder => {
            matches!(
                *leaf,
                "base_library.zip"
                    | "pyz-00.pyz"
                    | "analysis-00.toc"
                    | "pyz-00.toc"
                    | "pkg-00.toc"
                    | "exe-00.toc"
                    | "collect-00.toc"
            ) || leaf
                .strip_prefix("tree-")
                .and_then(|s| s.strip_suffix(".toc"))
                .is_some_and(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()))
                || *leaf == format!("{stem}.pkg")
                || *leaf == format!("warn-{stem}.txt")
                || *leaf == format!("xref-{stem}.html")
        }
        _ => false,
    }
}

pub(super) fn web_root(dir: &Path, disk: &Disk) -> bool {
    let Some(parent) = dir.parent() else {
        return false;
    };
    let leaf = name(dir);
    if name(parent) == ".cache" {
        let Some(modules) = parent.parent() else {
            return false;
        };
        let Some(project) = modules.parent() else {
            return false;
        };
        return name(modules) == "node_modules"
            && matches!(leaf.as_str(), "babel-loader" | "eslint" | "webpack")
            && file(project, "package.json")
            && [
                "package-lock.json",
                "pnpm-lock.yaml",
                "yarn.lock",
                "bun.lock",
            ]
            .iter()
            .any(|s| file(project, s))
            && !protected_marker(parent);
    }
    matches!(leaf.as_str(), "webpack" | "babel")
        && inside(&disk.root.join("codex操作目录/cache"), parent)
        && (file(parent, "package.json")
            || (plain_dir(&parent.join("frontend"))
                && file(&parent.join("frontend"), "package.json")))
}

pub(super) fn web_entry(root: &Path, parts: &[&str], folder: bool) -> bool {
    let hex = |s: &str, n| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit());
    match name(root).as_str() {
        "babel-loader" | "babel" | "eslint" => {
            !folder
                && parts.len() == 1
                && parts[0]
                    .strip_suffix(".gz")
                    .unwrap_or(parts[0])
                    .strip_suffix(".json")
                    .is_some_and(|s| hex(s, 64) || hex(s, 8) || hex(s, 32))
        }
        "webpack" => {
            let valid_group = |s: &str| {
                !s.is_empty()
                    && s.len() <= 96
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            };
            if folder {
                return parts.len() == 1 && valid_group(parts[0]);
            }
            if !(parts.len() == 1 || parts.len() == 2 && valid_group(parts[0])) {
                return false;
            }
            let leaf = parts.last().unwrap();
            leaf.strip_suffix(".old")
                .unwrap_or(leaf)
                .strip_suffix(".pack")
                .is_some_and(|s| {
                    s == "index" || (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                })
        }
        _ => false,
    }
}
