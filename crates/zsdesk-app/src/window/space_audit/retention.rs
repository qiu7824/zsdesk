//! Count recognized files that must stay in place. These summaries contain
//! directory metadata and one example path, never a cleanup plan.
use super::*;
use std::collections::BTreeMap;

pub(super) fn diagnostic_log(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    let n = name(path);
    if key(root).ends_with("tencent/logs") && rel.components().count() == 1 {
        let base = match n.rsplit_once('.') {
            Some((base, seq))
                if (1..=3).contains(&seq.len()) && seq.bytes().all(|b| b.is_ascii_digit()) =>
            {
                base
            }
            _ => &n,
        };
        return matches!(
            base,
            "tim.tlg" | "timlibsdk.tlg" | "qq.tlg" | "qqexternal.tlg" | "qqlibsdk.tlg"
        );
    }
    if !key(root).ends_with("tencent/xwechat/log") {
        return false;
    }
    let Some((prefix, date)) = n.strip_suffix(".xlog").and_then(|n| n.rsplit_once('_')) else {
        return false;
    };
    if date.len() != 8
        || !date.bytes().all(|b| b.is_ascii_digit())
        || !("01"..="12").contains(&&date[4..6])
        || !("01"..="31").contains(&&date[6..])
    {
        return false;
    }
    match rel.components().count() {
        1 => matches!(prefix, "mm" | "update"),
        2 => match name(path.parent().unwrap()).as_str() {
            "radium" => matches!(prefix, "main" | "ilink" | "host"),
            "xplayer" => matches!(prefix, "xplayer" | "xplayerhost"),
            _ => false,
        },
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Reason {
    Young(u64),
    CurrentLog,
    RecentLogs,
    ChatDump,
    Disabled,
    CacheIndex,
    Unavailable,
}
impl Reason {
    fn text(self) -> String {
        match self {
            Self::Young(days) => format!("未满 {days} 天，保留"),
            Self::CurrentLog => "当前日志，保留".into(),
            Self::RecentLogs => "保留最近两份日志".into(),
            Self::ChatDump => "聊天应用转储，仅统计".into(),
            Self::Disabled => "扩展应用规则未开启".into(),
            Self::CacheIndex => "近期缓存仍需使用索引和数据块".into(),
            Self::Unavailable => "文件被占用或无法核实，保留".into(),
        }
    }
}

pub(super) fn tracked(kind: Filter) -> bool {
    matches!(
        kind,
        Filter::Temporary
            | Filter::WeSing
            | Filter::Web
            | Filter::Log
            | Filter::ChatLog
            | Filter::Dump
            | Filter::GradleLog
            | Filter::ObsLog
            | Filter::ObsCrash
            | Filter::Shaders
    )
}

#[derive(Default)]
pub(super) struct Retained {
    groups: BTreeMap<Reason, (PathBuf, u64, u64, u64)>,
}
impl Retained {
    pub(super) fn record(&mut self, why: Reason, p: &Path, len: u64, days: u64) {
        if review::pinned_file(p) {
            return;
        }
        let (_, bytes, count, latest) = self
            .groups
            .entry(why)
            .or_insert_with(|| (p.to_owned(), 0, 0, days));
        *bytes = bytes.saturating_add(len);
        *count += 1;
        *latest = (*latest).min(days);
    }

    pub(super) fn rows(self, rule: &Rule) -> impl Iterator<Item = Item> + '_ {
        self.groups
            .into_iter()
            .map(move |(why, (sample, bytes, count, days))| {
                let reason = why.text();
                Item {
                    path: rule.root.clone(),
                    kind: rule
                        .label
                        .replace("过期临时文件", "临时文件")
                        .replace("旧日志", "日志"),
                    advice: "仅统计，保留",
                    bytes,
                    days,
                    count,
                    sample,
                    review: Some(Review {
                        detail: format!("{count} 个文件  ·  最近写入 {days} 天前  ·  {reason}"),
                        inspection: Inspection::Retained(reason),
                        ..Default::default()
                    }),
                }
            })
    }
}
