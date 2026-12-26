//! Read-only scan feedback. No file checks, plan creation or selection changes here.
use super::*;
#[path = "live_recycle.rs"]
pub(super) mod recycle;
use std::{
    cell::Cell,
    collections::{BTreeMap, HashSet},
    time::Instant,
};
use zsui::{
    Color, ColorRole as Ink, HorizontalAlign as Align, NativeDrawCommand as Draw,
    NativeDrawFill as Fill, NativeDrawIconCommand as Icon, NativeDrawPlan, NativeDrawTextCommand,
    NativeIconColorMode, Rect, SemanticTextStyle, TextWeight, WindowsGdiPalette, ZsIcon,
};

#[derive(Clone, Copy, Default)]
struct Count {
    bytes: u64,
    units: usize,
}
impl Count {
    fn add(&mut self, bytes: u64, units: usize) {
        self.bytes = self.bytes.saturating_add(bytes);
        self.units = self.units.saturating_add(units);
    }
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    Recommended,
    Review,
    Kept,
}

pub(super) struct Snapshot {
    mode: Mode,
    pub stage: Mode,
    started: Instant,
    last_second: Cell<Option<u64>>,
    seen: HashSet<PathBuf>,
    groups: BTreeMap<(Tier, String), Count>,
    recommended: Count,
    review: Count,
    kept: Count,
    indicator: Cell<Option<Rect>>,
}
impl Snapshot {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            stage: mode,
            started: Instant::now(),
            last_second: Cell::new(None),
            seen: HashSet::new(),
            groups: BTreeMap::new(),
            recommended: Count::default(),
            review: Count::default(),
            kept: Count::default(),
            indicator: Cell::new(None),
        }
    }
    fn overview(&self) -> bool {
        matches!(
            self.mode,
            Mode::Development | Mode::Applications | Mode::Current
        )
    }
    fn total(&self) -> u64 {
        self.recommended.bytes.saturating_add(self.review.bytes)
    }
    fn stages(&self) -> &[Mode] {
        use Mode::*;
        match self.mode {
            Drive => &[Applications, Development, Zip, Versions, Duplicates],
            Example => &[Applications, Zip, Versions, Duplicates],
            Smart if self.stage != Applications => &[Zip, Versions, Duplicates],
            _ => std::slice::from_ref(&self.stage),
        }
    }
    fn active(&self) -> usize {
        self.stages()
            .iter()
            .position(|&s| s == self.stage)
            .unwrap_or(0)
    }
    pub fn record(&mut self, row: &Item) {
        if !self.seen.insert(row.result_path().to_owned()) {
            return;
        }
        let (mut title, mut units) = board::scan_group(row);
        let (tier, count) = if self.overview() {
            title = row.kind.clone();
            units = 1;
            (Tier::Kept, &mut self.kept)
        } else if preferred(row) {
            (Tier::Recommended, &mut self.recommended)
        } else if eligible(row) {
            (Tier::Review, &mut self.review)
        } else {
            (Tier::Kept, &mut self.kept)
        };
        count.add(row.bytes, units);
        self.groups
            .entry((tier, title))
            .or_default()
            .add(row.bytes, units);
    }
    fn ranked(&self) -> Vec<(&(Tier, String), &Count)> {
        let kept = self.overview() || self.total() == 0;
        let mut rows: Vec<_> = self
            .groups
            .iter()
            .filter(|((tier, _), _)| (*tier == Tier::Kept) == kept)
            .collect();
        rows.sort_by_key(|(_, count)| std::cmp::Reverse(count.bytes));
        rows
    }

    #[cfg(test)]
    pub(super) fn preview(&mut self) {
        self.started = Instant::now() - std::time::Duration::from_secs(8);
        self.last_second.set(None);
        for (title, tier, mib, units) in [
            ("VS 安装临时包", Tier::Review, 4588, 1027),
            ("NVIDIA DX 缓存", Tier::Review, 535, 29),
            ("过期临时文件", Tier::Recommended, 206, 12),
            ("NuGet HTTP 下载缓存", Tier::Review, 163, 102),
            ("DirectX 着色器", Tier::Review, 82, 18),
            ("Gradle 旧日志", Tier::Review, 35, 78),
            ("Autodesk 网页缓存", Tier::Recommended, 12, 20),
        ] {
            let bytes = mib * 1024u64 * 1024;
            if tier == Tier::Review {
                self.review.add(bytes, units);
            } else {
                self.recommended.add(bytes, units);
            }
            self.groups
                .entry((tier, title.into()))
                .or_default()
                .add(bytes, units);
        }
    }
}

fn duration(seconds: u64) -> String {
    if seconds < 3600 {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    } else {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn held_hits_are_deduplicated_and_never_inflate_available_space() {
        let mut progress = Snapshot::new(Mode::Drive);
        progress.stage = Mode::Development;
        let file = PathBuf::from(r"C:\test\one");
        let mut review = scan::skipped_detail("保留".to_owned());
        review.inspection = scan::Inspection::Retained("未满 14 天".into());
        let held = Item {
            path: file.clone(),
            sample: file,
            bytes: 1 << 32,
            kind: "Edge 网页缓存".into(),
            count: 415,
            days: 1,
            advice: "保留",
            review: Some(review),
        };
        progress.record(&held);
        progress.record(&held);
        assert_eq!((progress.total(), progress.kept.units), (0, 415));
        assert_eq!(progress.active(), 1);
        assert_eq!(progress.stages().len(), 5);
        assert_eq!(progress.ranked()[0].1.bytes, 1 << 32);
        progress.preview();
        assert_eq!(progress.total(), 5621 * 1024 * 1024);
        assert_eq!(progress.ranked().len(), 7);
        assert_eq!(progress.ranked()[0].0 .1, "VS 安装临时包");
        assert_eq!(progress.ranked()[2].0 .1, "过期临时文件");
        assert_eq!([8, 65, 3604].map(duration), ["00:08", "01:05", "1:00:04"]);
    }
}
impl State {
    pub(super) fn update_scan_status(&self, changed: bool) {
        let snapshot = self.visual.scan.borrow();
        let now = snapshot.started.elapsed().as_secs();
        let update_time = snapshot.last_second.replace(Some(now)) != Some(now);
        let dirty = snapshot.indicator.get();
        if changed || update_time {
            let target = if self.mode == Mode::Drive {
                let drive = self
                    .current_disk
                    .as_ref()
                    .and_then(|d| scan::drive::root_letter(&d.root))
                    .map(char::from)
                    .unwrap_or('?');
                zsdesk_core::tr_format!("正在扫描 {} 盘", drive)
            } else if self.mode == Mode::Example {
                tr("正在扫描体验样例").into()
            } else if scan_folder(self.mode) {
                format!(
                    "{}  ·  {}",
                    scan_name(self.mode),
                    self.folder
                        .as_deref()
                        .unwrap_or_else(|| Path::new(""))
                        .display()
                )
            } else {
                scan_name(self.mode).into()
            };
            let description = format!(
                "{}   {}/{}   ·   {}   {}",
                scan_name(snapshot.stage),
                snapshot.active() + 1,
                snapshot.stages().len(),
                if snapshot.overview() {
                    tr("已统计占用")
                } else {
                    tr("可清理空间")
                },
                size(if snapshot.overview() {
                    snapshot.kept.bytes
                } else {
                    snapshot.total()
                })
            );
            drop(snapshot);
            let scanned = if self.volume_mode()
                && self.progress > 0
                && matches!(self.stage, Mode::Applications | Mode::Development)
            {
                format!(
                    "    ·    {}",
                    zsdesk_core::tr_format!("已扫描 {} 个目录", self.progress)
                )
            } else {
                String::new()
            };
            let mut area = RECT::default();
            let _ = unsafe { GetClientRect(self.hwnd, &mut area) };
            let note = if !scanned.is_empty() && area.right < dip(800, self.dpi) {
                String::new()
            } else {
                format!("    ·    {}", tr("扫描不会修改文件"))
            };
            set(
                self.notice,
                &format!("{} {}{scanned}{note}", tr("已用时"), duration(now)),
            );
            if changed {
                set(self.title, &target);
                // Preserve a text equivalent for assistive technologies.
                set(self.live_panel, &description);
            }
        }
        let rect = dirty.filter(|_| !changed).map(|r| RECT {
            left: r.x,
            top: r.y,
            right: r.x + r.width,
            bottom: r.y + r.height,
        });
        unsafe {
            let _ = InvalidateRect(
                Some(self.live_panel),
                rect.as_ref().map(|r| r as *const RECT),
                false,
            );
        }
    }
}

struct Canvas<'a> {
    plan: &'a mut NativeDrawPlan,
    dpi: u32,
}
impl Canvas<'_> {
    fn s(&self, x: i32) -> i32 {
        dip(x, self.dpi)
    }
    fn round(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, fill: Fill) {
        if w > 0 && h > 0 {
            self.plan.push(Draw::RoundFill {
                rect: Rect {
                    x,
                    y,
                    width: w,
                    height: h,
                },
                fill,
                radius: self.s(radius),
            });
        }
    }
    fn label(
        &mut self,
        text: &str,
        x: i32,
        mid: i32,
        width: i32,
        font: i32,
        bold: bool,
        color: Ink,
        align: Align,
    ) {
        if width <= 0 {
            return;
        }
        let height = self.s(font + 8);
        let mut style = SemanticTextStyle::body();
        style.color = color;
        style.weight = if bold {
            TextWeight::Semibold
        } else {
            TextWeight::Regular
        };
        style.horizontal_align = align;
        self.plan.push(Draw::Text(
            NativeDrawTextCommand::new(
                text,
                Rect {
                    x,
                    y: mid - height / 2,
                    width,
                    height,
                },
                style,
            )
            .with_size(font as f32),
        ));
    }
    fn icon(&mut self, glyph: ZsIcon, x: i32, y: i32, side: i32, color: Ink) {
        let size = self.s(side);
        self.plan.push(Draw::Icon(
            Icon::new(
                glyph,
                Rect {
                    x: x - size / 2,
                    y: y - size / 2,
                    width: size,
                    height: size,
                },
                NativeIconColorMode::ThemeAware,
            )
            .with_color(color),
        ));
    }
    fn line(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.plan.push(Draw::FillRect {
            rect: Rect {
                x,
                y,
                width: w,
                height: h,
            },
            fill: tint(Ink::PrimaryText, 22),
        });
    }
}
fn tint(role: Ink, alpha: u8) -> Fill {
    Fill::RoleWithAlpha { role, alpha }
}
fn data_color(tier: Tier) -> Ink {
    match tier {
        Tier::Recommended => Ink::Success,
        Tier::Review => Ink::Warning,
        Tier::Kept => Ink::SecondaryText,
    }
}
fn metric_count(n: usize) -> String {
    zsdesk_core::tr_format!("{} 项", n)
}
fn icon_for(title: &str) -> ZsIcon {
    if title.contains("日志") {
        ZsIcon::History
    } else if title.contains("安装") || title.contains("ZIP") {
        ZsIcon::Folder
    } else if title.contains("开发") || title.contains("Rust") || title.contains("NuGet") {
        ZsIcon::Code
    } else if title.contains("缓存") || title.contains("着色") {
        ZsIcon::Window
    } else if title.contains("重复") || title.contains("版本") {
        ZsIcon::Copy
    } else {
        ZsIcon::File
    }
}
fn indicator(c: &mut Canvas<'_>, snapshot: &Snapshot, bounds: Rect) {
    let x = bounds.x + bounds.width / 2;
    let y = bounds.y + bounds.height / 2;
    let dpi = c.dpi;
    let s = |n| dip(n, dpi);
    c.plan.push(Draw::FillRect {
        rect: bounds,
        fill: Fill::Role(Ink::Surface),
    });
    c.round(x - s(8), y - s(8), s(16), s(16), 8, tint(Ink::Accent, 37));
    c.round(
        x - s(6),
        y - s(6),
        s(12),
        s(12),
        6,
        Fill::Role(Ink::Surface),
    );
    c.plan.push(Draw::StrokeArc {
        rect: Rect {
            x: x - s(8),
            y: y - s(8),
            width: s(16),
            height: s(16),
        },
        stroke: Fill::Role(Ink::Accent),
        width: s(2),
        start_degrees: ((snapshot.started.elapsed().as_millis() / 4) % 360) as i16,
        sweep_degrees: 244,
    });
}
pub(super) fn paint(
    snapshot: &Snapshot,
    plan: &mut NativeDrawPlan,
    area: Rect,
    dirty: RECT,
    px: u32,
    palette: &mut WindowsGdiPalette,
) {
    let s = |n| dip(n, px);
    let (w, h) = (area.width, area.height);
    if w < s(340) || h < s(100) {
        return;
    }
    set_colors(palette);
    let mut c = Canvas { plan, dpi: px };
    // Timer ticks repaint only the spinning marker. Avoid sorting the result
    // groups, measuring text, and painting the entire panel on every frame.
    if let Some(r) = snapshot.indicator.get().filter(|r| {
        dirty.left == r.x
            && dirty.top == r.y
            && dirty.right == r.x + r.width
            && dirty.bottom == r.y + r.height
    }) {
        indicator(&mut c, snapshot, r);
        return;
    }
    draw_scan(snapshot, c, w, h, px);
}
fn set_colors(palette: &mut WindowsGdiPalette) {
    let dark = palette.surface.r < 128;
    palette.success = if dark {
        Color::rgb(65, 205, 164)
    } else {
        Color::rgb(0, 135, 102)
    };
    palette.warning = if dark {
        Color::rgb(255, 191, 98)
    } else {
        Color::rgb(196, 117, 22)
    };
}
fn draw_scan(snapshot: &Snapshot, mut c: Canvas<'_>, w: i32, h: i32, px: u32) {
    use Align::{Center, End, Start};
    use Ink::{Accent, PrimaryText as Main, SecondaryText as Muted, Surface};
    let s = |n| dip(n, px);
    let compact = w < s(740);
    let pad = s(if compact { 14 } else { 20 });
    let summary_h = (h * 28 / 100).clamp(s(64), s(92));
    let top = summary_h + s(12);
    let middle = summary_h / 2;
    let left = (w * 29 / 100).clamp(s(172), s(282));
    let total = if snapshot.overview() {
        snapshot.kept.bytes
    } else {
        snapshot.total()
    };
    // One uninterrupted summary strip. Only the first three values refer to
    // actionable files. Protected material never increases the headline size.
    c.round(0, 0, w, summary_h, 10, Fill::Role(Surface));
    let leading = if compact { s(12) } else { s(76) };
    let column = if snapshot.overview() {
        (w - leading) / 3
    } else {
        (w - leading) / 4
    };
    if !compact {
        c.round(pad, middle - s(22), s(44), s(44), 22, tint(Accent, 24));
        c.icon(ZsIcon::Search, pad + s(22), middle, 24, Accent);
    }
    let summary = if snapshot.overview() {
        tr("已统计占用")
    } else {
        tr("可清理空间")
    };
    c.label(
        summary,
        leading,
        middle - s(15),
        column - s(6),
        13,
        false,
        Muted,
        Start,
    );
    c.label(
        &size(total),
        leading,
        middle + s(11),
        column - s(6),
        if compact { 20 } else { 25 },
        true,
        Accent,
        Start,
    );
    let metrics = if snapshot.overview() {
        vec![
            (tr("已发现项目"), metric_count(snapshot.seen.len()), Accent),
            (tr("已发现分类"), snapshot.groups.len().to_string(), Muted),
        ]
    } else {
        vec![
            (
                tr("推荐清理"),
                size(snapshot.recommended.bytes),
                Ink::Success,
            ),
            (tr("谨慎清理"), size(snapshot.review.bytes), Ink::Warning),
            (tr("强制保护"), metric_count(snapshot.kept.units), Muted),
        ]
    };
    for (i, (name, value, role)) in metrics.into_iter().enumerate() {
        let start = leading + column * (i as i32 + 1);
        let indent = if compact { s(12) } else { s(23) };
        c.line(start, middle - s(17), 1, s(34));
        c.round(
            start + indent,
            middle - s(17),
            s(7),
            s(7),
            4,
            Fill::Role(role),
        );
        c.label(
            name,
            start + indent + s(13),
            middle - s(14),
            column - indent - s(15),
            13,
            false,
            Muted,
            Start,
        );
        c.label(
            &value,
            start + indent,
            middle + s(11),
            column - indent - s(4),
            if compact { 17 } else { 20 },
            true,
            Main,
            Start,
        );
    }
    let body = h - top;
    if body < s(36) {
        return;
    }
    c.round(0, top, w, body, 10, Fill::Role(Surface));
    c.line(left, top + s(14), 1, body - s(28));
    let head = top + s(22);
    let stages = snapshot.stages();
    let active = snapshot.active();
    let single = stages.len() == 1;
    c.label(
        tr("扫描阶段"),
        pad,
        head,
        left - pad - s(56),
        15,
        true,
        Main,
        Start,
    );
    if !single {
        c.label(
            &format!("{} / {}", active + 1, stages.len()),
            left - s(64) - pad,
            head,
            s(64),
            13,
            true,
            Accent,
            End,
        );
    }
    let rows_top = top + s(42);
    let available = (h - rows_top - s(9)).max(0);
    let row = (available / stages.len() as i32).min(s(46));
    let dot_x = pad + s(9);
    // If DPI scaling or a small screen leaves insufficient height for all
    // stages, the current stage still fits and remains clearly identified.
    let current_only = single || row < s(20);
    let step_h = if current_only {
        s(32).min(available)
    } else {
        row
    };
    let first = rows_top + step_h / 2;
    let stages_to_draw = if current_only {
        &stages[active..=active]
    } else {
        stages
    };
    for (i, stage) in stages_to_draw.iter().enumerate() {
        let idx = if current_only { active } else { i };
        let y = first + i as i32 * step_h;
        if i + 1 < stages_to_draw.len() {
            c.round(
                dot_x - s(1),
                y + s(8),
                s(2),
                step_h - s(16),
                1,
                tint(if idx < active { Accent } else { Muted }, 62),
            );
        }
        let (ink, bold) = if idx == active {
            let bounds = Rect {
                x: dot_x - s(10),
                y: y - s(10),
                width: s(20),
                height: s(20),
            };
            snapshot.indicator.set(Some(bounds));
            indicator(&mut c, snapshot, bounds);
            (Accent, true)
        } else if idx < active {
            c.round(dot_x - s(8), y - s(8), s(16), s(16), 8, Fill::Role(Accent));
            c.icon(ZsIcon::Check, dot_x, y, 12, Ink::AccentText);
            (Main, false)
        } else {
            c.round(dot_x - s(5), y - s(5), s(10), s(10), 5, tint(Muted, 104));
            c.round(dot_x - s(3), y - s(3), s(6), s(6), 3, Fill::Role(Surface));
            (Muted, false)
        };
        c.label(
            scan_name(*stage),
            dot_x + s(19),
            y,
            left - dot_x - s(26),
            14,
            bold,
            ink,
            Start,
        );
    }
    if single && available > s(76) {
        c.label(
            tr("已发现项目"),
            pad,
            first + s(36),
            left - 2 * pad,
            13,
            false,
            Muted,
            Start,
        );
        c.label(
            &metric_count(snapshot.seen.len()),
            pad,
            first + s(62),
            left - 2 * pad,
            20,
            true,
            Main,
            Start,
        );
    }

    let x = left + pad;
    let right = w - pad;
    let width = right - x;
    let ranked = snapshot.ranked();
    let heading = if snapshot.overview() {
        tr("占用分类")
    } else if total == 0 && !ranked.is_empty() {
        tr("已保护分类")
    } else {
        tr("可清理分类")
    };
    let max_rows = (available / s(29).max(1)).clamp(1, 12) as usize;
    let limit = max_rows.min(ranked.len());
    let hint = if limit < ranked.len() {
        zsdesk_core::tr_format!("按大小显示前 {} 类", limit)
    } else if ranked.is_empty() {
        String::new()
    } else {
        tr("按大小排序").to_owned()
    };
    let heading = if total > 0 && !snapshot.overview() {
        zsdesk_core::tr_format!(
            "可清理项目（{}）",
            snapshot
                .recommended
                .units
                .saturating_add(snapshot.review.units)
        )
    } else {
        heading.to_owned()
    };
    c.label(&heading, x, head, width * 55 / 100, 15, true, Main, Start);
    c.label(
        &hint,
        x + width * 55 / 100,
        head,
        width * 45 / 100,
        12,
        false,
        Muted,
        End,
    );
    if ranked.is_empty() {
        let y = rows_top + available / 2;
        if available >= s(85) {
            c.icon(ZsIcon::Folder, x + width / 2, y - s(22), 30, Accent);
        }
        c.label(
            tr("正在核对文件…"),
            x,
            y + s(9),
            width,
            14,
            true,
            Main,
            Center,
        );
        if available >= s(85) {
            c.label(
                tr("找到符合条件的项目后会显示在这里"),
                x,
                y + s(33),
                width,
                13,
                false,
                Muted,
                Center,
            );
        }
        return;
    }
    let row_h = (available / max_rows as i32).min(s(46));
    let max_bytes = ranked[0].1.bytes.max(1);
    for (i, ((tier, title), count)) in ranked.into_iter().take(limit).enumerate() {
        let y = rows_top + row_h * i as i32 + row_h / 2;
        let color = data_color(*tier);
        let name_width = (width * 42 / 100).clamp(s(135), s(277));
        let icon_size = if row_h < s(34) { 22 } else { 26 };
        c.round(
            x,
            y - s(icon_size) / 2,
            s(icon_size),
            s(icon_size),
            6,
            tint(color, 22),
        );
        c.icon(icon_for(title), x + s(icon_size) / 2, y, 16, color);
        let name_start = x + s(icon_size + 9);
        c.label(
            tr(title),
            name_start,
            y,
            name_width - (name_start - x),
            14,
            false,
            Main,
            Start,
        );
        let bytes_w = s(105);
        c.label(
            &size(count.bytes),
            right - bytes_w,
            y,
            bytes_w,
            14,
            true,
            Main,
            End,
        );
        let mut bar_x = x + name_width + s(10);
        if right - bytes_w - bar_x > s(165) && *tier != Tier::Kept {
            let label = if *tier == Tier::Recommended {
                tr("推荐")
            } else {
                tr("谨慎")
            };
            c.label(label, bar_x, y, s(64), 13, false, color, Start);
            bar_x += s(if zsdesk_core::i18n::is_english() {
                66
            } else {
                44
            });
        }
        let bar_width = right - bytes_w - bar_x - s(10);
        if bar_width > s(35) {
            let bar_height = s(6);
            c.round(
                bar_x,
                y - bar_height / 2,
                bar_width,
                bar_height,
                3,
                tint(Muted, 29),
            );
            let filled = (bar_width as f64 * count.bytes as f64 / max_bytes as f64).round() as i32;
            c.round(
                bar_x,
                y - bar_height / 2,
                filled,
                bar_height,
                3,
                Fill::Role(color),
            );
        }
    }
}
