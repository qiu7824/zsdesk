//! Progress for exactly the actions confirmed by the user. The UI never
//! enumerates files or re-evaluates a cleanup rule while drawing a frame.
use super::*;
use std::collections::HashMap;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Counts {
    ok: usize,
    skipped: usize,
    bytes: u64,
}
impl Counts {
    fn processed(self) -> usize {
        self.ok.saturating_add(self.skipped)
    }
    fn plus(self, other: Self) -> Self {
        Self {
            ok: self.ok.saturating_add(other.ok),
            skipped: self.skipped.saturating_add(other.skipped),
            bytes: self.bytes.saturating_add(other.bytes),
        }
    }
}

struct Group {
    title: &'static str,
    total: usize,
    settled: Counts,
}
pub(in super::super) struct Report {
    started: Instant,
    elapsed: u64,
    groups: Vec<Group>,
    // The worker emits progress relative to one action, then one settlement.
    actions: Vec<usize>,
    cursor: usize,
    partial: Counts,
    completed: Counts,
    total: usize,
    stopping: bool,
    finished: bool,
    change: Option<i128>,
    // The visible slice is measured by the painter. Follow the active group
    // until the user scrolls, then resume following on the next group.
    visible: Cell<(usize, usize)>,
    scroll: Option<usize>,
    wheel: i32,
}
impl Report {
    #[cfg(test)]
    pub(in super::super) fn fixture() -> Self {
        Self::from_groups(
            [
                ("过期临时文件", 12),
                ("Autodesk 网页缓存", 20),
                ("NVIDIA DX 缓存", 29),
                ("NuGet HTTP 下载缓存", 102),
                ("Gradle 旧日志", 78),
                ("其他", 7),
            ]
            .into_iter(),
        )
    }
    pub(in super::super) fn new(actions: &[(Action, u64)]) -> Self {
        Self::from_groups(actions.iter().map(|(a, _)| (a.group_label(), a.units())))
    }
    fn from_groups(items: impl Iterator<Item = (&'static str, usize)>) -> Self {
        let mut groups = Vec::new();
        let mut ids = HashMap::new();
        let mut total = 0;
        let mut actions = Vec::new();
        for (name, units) in items {
            let index = *ids.entry(name).or_insert_with(|| {
                groups.push(Group {
                    title: name,
                    total: 0,
                    settled: Counts::default(),
                });
                groups.len() - 1
            });
            total += units;
            groups[index].total += units;
            actions.push(index);
        }
        Self {
            started: Instant::now(),
            elapsed: 0,
            groups,
            actions,
            total,
            cursor: 0,
            partial: Counts::default(),
            completed: Counts::default(),
            stopping: false,
            finished: false,
            change: None,
            visible: Cell::new((0, 0)),
            scroll: None,
            wheel: 0,
        }
    }
    fn active(&self) -> Option<usize> {
        if self.finished {
            None
        } else {
            self.actions.get(self.cursor).copied()
        }
    }
    fn counts(&self) -> Counts {
        self.completed.plus(self.partial)
    }
    pub(in super::super) fn progress(&mut self, ok: usize, skipped: usize, bytes: u64) {
        self.partial = Counts { ok, skipped, bytes };
    }
    pub(in super::super) fn settle(&mut self, ok: usize, skipped: usize, bytes: u64) {
        let old = self.active();
        let part = Counts { ok, skipped, bytes };
        if let Some(i) = self.active() {
            self.groups[i].settled = self.groups[i].settled.plus(part);
        }
        self.completed = self.completed.plus(part);
        self.cursor += 1;
        if self.active() != old {
            self.scroll = None;
        }
        self.partial = Counts::default();
    }
    pub(in super::super) fn finish(&mut self, before: Option<u64>, after: Option<u64>) {
        self.finished = true;
        self.scroll = None;
        self.elapsed = self.started.elapsed().as_secs();
        self.change = before
            .zip(after)
            .map(|(x, y)| i128::from(y) - i128::from(x));
    }
    fn description(&self) -> String {
        let count = self.counts();
        zsdesk_core::tr_format!(
            "已处理 {} / {} 项，跳过 {} 项",
            count.processed(),
            self.total,
            count.skipped
        )
    }
    pub(in super::super) fn scroll_by_wheel(&mut self, delta: i16) -> bool {
        let (first, rows) = self.visible.get();
        if rows == 0 || rows >= self.groups.len() {
            return false;
        }
        self.wheel += i32::from(delta);
        let steps = self.wheel / 120;
        self.wheel %= 120;
        if steps == 0 {
            return false;
        }
        let next = self
            .scroll
            .unwrap_or(first)
            .saturating_add_signed(-(steps as isize))
            .min(self.groups.len() - rows);
        self.scroll = Some(next);
        next != first
    }
    fn group_counts(&self, i: usize) -> Counts {
        let n = self.groups[i].settled;
        if self.active() == Some(i) {
            n.plus(self.partial)
        } else {
            n
        }
    }
    // Round down so that the final file cannot still be pending at 100%.
    fn percent(&self) -> usize {
        self.counts()
            .processed()
            .saturating_mul(100)
            .checked_div(self.total)
            .unwrap_or_default()
            .min(100)
    }
}

impl State {
    pub(in super::super) fn update_recycle(&self, changed: bool) {
        let mut slot = self.visual.cleanup.borrow_mut();
        let Some(report) = slot.as_mut() else { return };
        let elapsed = report.started.elapsed().as_secs();
        let stopping = self
            .job
            .as_ref()
            .is_some_and(|j| j.cancel.load(Ordering::Acquire));
        if !changed && report.elapsed == elapsed && report.stopping == stopping {
            return;
        }
        if !report.finished {
            report.elapsed = elapsed;
            report.stopping = stopping;
        }
        let desc = report.description();
        let processed = report.counts().processed();
        drop(slot);
        if self.visual.contrast.get() {
            set(
                self.status,
                if stopping {
                    tr("正在停止后续操作…")
                } else {
                    &desc
                },
            );
            unsafe {
                SendMessageW(self.progress_bar, PBM_SETPOS, Some(WPARAM(processed)), None);
            }
        } else {
            set(self.live_panel, &desc);
            // One invalidation for all progress packets drained on this tick.
            unsafe {
                let _ = InvalidateRect(Some(self.live_panel), None, false);
            }
        }
    }
}

pub(in super::super) fn paint(
    report: &Report,
    plan: &mut NativeDrawPlan,
    area: Rect,
    px: u32,
    palette: &mut WindowsGdiPalette,
) {
    use Align::{Center, End, Start};
    use Ink::{Accent, PrimaryText as Main, SecondaryText as Muted, Success, Surface, Warning};
    let (w, h) = (area.width, area.height);
    if w <= 0 || h <= 0 {
        return;
    }
    if px < 8 {
        return;
    }
    let s = |n| dip(n, px);
    let mut c = Canvas { plan, dpi: px };
    set_colors(palette);
    let h = if report.finished {
        let delta = match report.change {
            Some(n) if n >= 0 => format!("+{}", size(n as u64)),
            Some(n) => format!("−{}", size(n.unsigned_abs() as u64)),
            None => tr("未取得").to_owned(),
        };
        let info = zsdesk_core::tr_format!("本盘可用空间变化  {}", delta);
        c.label(&info, 0, h - s(12), w * 42 / 100, 13, true, Main, Start);
        c.label(
            tr("回收站仍可能占用本盘空间。可从回收站还原。"),
            w * 42 / 100,
            h - s(12),
            w * 58 / 100,
            13,
            false,
            Muted,
            End,
        );
        h - s(34)
    } else {
        h
    };
    let count = report.counts();
    let remaining = report.total.saturating_sub(count.processed());
    let complete = report.finished && remaining == 0 && count.skipped == 0;
    let ring_color = if complete {
        Success
    } else if report.finished || report.stopping {
        Warning
    } else {
        Accent
    };
    let compact = w < s(735);
    let pad = s(if compact { 14 } else { 20 });
    let gap = s(12);
    let summary = (h * 26 / 100).clamp(s(65), s(92));
    let y = summary / 2;
    c.round(0, 0, w, summary, 10, Fill::Role(Surface));
    let leading = if compact { pad } else { s(76) };
    let col = (w - leading) / 4;
    if !compact {
        c.round(pad, y - s(22), s(44), s(44), 22, tint(ring_color, 24));
        c.icon(
            if complete {
                ZsIcon::Check
            } else {
                ZsIcon::Delete
            },
            pad + s(22),
            y,
            23,
            ring_color,
        );
    }
    c.label(
        tr("已回收大小"),
        leading,
        y - s(15),
        col - s(4),
        13,
        false,
        Muted,
        Start,
    );
    c.label(
        &size(count.bytes),
        leading,
        y + s(11),
        col - s(4),
        if compact { 19 } else { 24 },
        true,
        ring_color,
        Start,
    );
    for (i, (label, n, ink)) in [
        (tr("已移入回收站"), count.ok, Success),
        (tr("已跳过"), count.skipped, Warning),
        (
            if report.finished {
                tr("未处理")
            } else {
                tr("剩余")
            },
            remaining,
            Muted,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let x = leading + (i as i32 + 1) * col;
        let text = x + pad;
        c.line(x, y - s(17), 1, s(34));
        c.round(text, y - s(17), s(7), s(7), 4, Fill::Role(ink));
        c.label(
            label,
            text + s(13),
            y - s(14),
            col - pad - s(14),
            13,
            false,
            Muted,
            Start,
        );
        c.label(
            &metric_count(n),
            text,
            y + s(11),
            col - pad - s(3),
            if compact { 17 } else { 20 },
            true,
            Main,
            Start,
        );
    }

    let top = summary + gap;
    let body = h - top;
    let left = (w * 30 / 100).clamp(s(172), s(286));
    c.round(0, top, w, body, 10, Fill::Role(Surface));
    c.line(left, top + s(14), 1, body - s(28));
    let cx = left / 2;
    let diameter = (body - s(84)).clamp(s(54), s(140)).min(left - s(40));
    let cy = top + body / 2 - s(23);
    let rect = Rect {
        x: cx - diameter / 2,
        y: cy - diameter / 2,
        width: diameter,
        height: diameter,
    };
    let thick = (diameter / 13).clamp(s(4), s(10));
    // StrokeArc centres the pen on its bounds. Use the same path for the
    // track and the value so the ring stays aligned at every scale.
    let arc = Rect {
        x: rect.x + thick / 2,
        y: rect.y + thick / 2,
        width: diameter - thick,
        height: diameter - thick,
    };
    let sweep = (count.processed() as u64 * 360 / report.total.max(1) as u64).min(360) as i16;
    for (angle, stroke) in [(360, tint(Muted, 32)), (sweep, Fill::Role(ring_color))] {
        if angle == 0 {
            continue;
        }
        c.plan.push(Draw::StrokeArc {
            rect: arc,
            stroke,
            width: thick,
            start_degrees: -90,
            sweep_degrees: angle,
        });
    }
    c.label(
        &format!("{}%", report.percent()),
        rect.x,
        cy,
        diameter,
        if diameter >= s(110) {
            28
        } else if diameter >= s(78) {
            21
        } else {
            14
        },
        true,
        ring_color,
        Center,
    );
    c.label(
        &zsdesk_core::tr_format!("已处理 {} / {} 项", count.processed(), report.total),
        s(4),
        cy + diameter / 2 + s(18),
        left - s(8),
        14,
        true,
        Main,
        Center,
    );
    c.label(
        &format!("{}  {}", tr("已用时"), duration(report.elapsed)),
        s(4),
        cy + diameter / 2 + s(41),
        left - s(8),
        13,
        false,
        Muted,
        Center,
    );

    let start = left + pad;
    let right = w - pad;
    let width = right - start;
    let max_rows = ((body - s(52)) / s(32)).clamp(1, 10) as usize;
    let len = report.groups.len();
    let first = report
        .scroll
        .unwrap_or_else(|| {
            if report.finished {
                report
                    .groups
                    .iter()
                    .position(|g| g.settled.skipped > 0 || g.settled.processed() < g.total)
                    .unwrap_or(0)
            } else {
                report
                    .active()
                    .unwrap_or_else(|| len.saturating_sub(1))
                    .saturating_sub(max_rows / 2)
            }
        })
        .min(len.saturating_sub(max_rows));
    report.visible.set((first, max_rows));
    let end = (first + max_rows).min(len);
    let head = if report.stopping && !report.finished {
        tr("正在停止后续操作…")
    } else {
        tr("分类进度")
    };
    c.label(head, start, top + s(22), width / 2, 15, true, Main, Start);
    let subtitle = if len > max_rows {
        zsdesk_core::tr_format!("第 {}–{} 类，共 {} 类", first + 1, end, len)
    } else {
        zsdesk_core::tr_format!("共 {} 类", len)
    };
    c.label(
        &subtitle,
        start + width / 2,
        top + s(22),
        width / 2,
        13,
        false,
        Muted,
        End,
    );
    let row_h = ((body - s(50)) / (end - first).max(1) as i32).min(s(56));
    for i in first..end {
        let group = &report.groups[i];
        let group_counts = report.group_counts(i);
        let processed = group_counts.processed().min(group.total);
        let done = processed == group.total;
        let current = Some(i) == report.active();
        let (caption, ink, glyph) = if done && group_counts.skipped > 0 {
            (tr("有跳过项"), Warning, ZsIcon::Warning)
        } else if done {
            (tr("已完成"), Success, ZsIcon::Check)
        } else if report.finished {
            (tr("未完成"), Muted, ZsIcon::Stop)
        } else if current && report.stopping {
            (tr("正在停止"), Warning, ZsIcon::Stop)
        } else if current {
            (tr("处理中"), Accent, ZsIcon::Refresh)
        } else {
            (tr("等待中"), Muted, ZsIcon::History)
        };
        let y = top + s(41) + row_h * (i - first) as i32 + row_h / 2;
        if current {
            c.round(
                start - s(7),
                y - row_h / 2 + s(1),
                width + s(14),
                row_h - s(2),
                6,
                tint(Accent, 17),
            );
        }
        c.icon(glyph, start + s(10), y, 17, ink);
        let title_width = width * if compact { 46 } else { 40 } / 100;
        c.label(
            tr(group.title),
            start + s(26),
            y,
            title_width - s(29),
            14,
            current,
            if done || current { Main } else { Muted },
            Start,
        );
        let count_w = s(if compact { 90 } else { 104 });
        let caption_w = s(if compact { 68 } else { 85 });
        let count_x = right - count_w - caption_w;
        let bar_x = start + title_width + s(4);
        let bar_w = count_x - bar_x - s(4);
        if bar_w >= s(28) {
            c.round(bar_x, y - s(3), bar_w, s(6), 3, tint(Muted, 28));
            let used = (bar_w as u64 * processed as u64 / group.total.max(1) as u64) as i32;
            c.round(bar_x, y - s(3), used, s(6), 3, Fill::Role(ink));
        }
        c.label(
            &format!("{} / {}", processed, group.total),
            count_x,
            y,
            count_w,
            13,
            false,
            Main,
            End,
        );
        c.label(
            caption,
            right - caption_w,
            y,
            caption_w,
            13,
            current,
            ink,
            End,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_counts_are_replaced_and_only_settled_once() {
        let mut r = Report::fixture();
        for n in [12, 20, 29, 102] {
            r.settle(n, 0, n as u64);
        }
        r.progress(13, 0, 13);
        r.progress(21, 0, 21);
        assert_eq!(
            (r.counts().processed(), r.total, r.percent()),
            (184, 248, 74)
        );
        assert_eq!(r.group_counts(4).ok, 21);
        r.settle(21, 1, 21);
        r.finish(Some(120), Some(108));
        assert_eq!(
            r.counts(),
            Counts {
                ok: 184,
                skipped: 1,
                bytes: 184
            }
        );
        assert_eq!(r.total - r.counts().processed(), 63);
        assert_eq!(r.change, Some(-12));
        assert_eq!(r.active(), None);
    }
    #[test]
    fn repeated_labels_share_totals_and_keep_worker_order() {
        let mut r = Report::from_groups([("A", 100), ("B", 1), ("A", 1)].into_iter());
        r.settle(100, 0, 200);
        r.settle(0, 1, 0);
        assert_eq!(r.percent(), 99);
        assert_eq!(r.active(), Some(0));
        r.progress(1, 0, 2);
        r.settle(1, 0, 2);
        r.finish(None, None);
        assert_eq!(r.groups.len(), 2);
        assert_eq!(r.group_counts(0).ok, 101);
        assert_eq!(r.counts().bytes, 202);
        assert_eq!(r.percent(), 100);
    }
}
