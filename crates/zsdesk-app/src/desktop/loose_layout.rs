//! Resolve saved loose icons against the current inventory and monitor layout.
//! Temporary screen changes must not overwrite a disconnected display's layout.
use super::super::drag_placement;
use super::*;

/// Exact Shell keys win. A historical spelling may be used only when there
/// is one unambiguous live file and it has no other visible representation.
pub(super) fn live_indices(items: &[Fence], entries: &[ShellEntry]) -> HashMap<u64, usize> {
    if items.is_empty() || entries.is_empty() {
        return HashMap::new();
    }
    let exact: HashMap<_, _> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| (e.key.as_str(), i))
        .collect();
    let mut aliases = HashMap::new();
    for (i, entry) in entries.iter().enumerate() {
        aliases
            .entry(entry.key.to_ascii_lowercase())
            .and_modify(|v| *v = None)
            .or_insert(Some(i));
    }
    let mut claimed = HashSet::new();
    let mut live = HashMap::new();
    for alias in [false, true] {
        for item in items {
            let Some(key) = item.members.first() else {
                continue;
            };
            let index = if alias {
                aliases.get(&key.to_ascii_lowercase()).copied().flatten()
            } else {
                exact.get(key.as_str()).copied()
            };
            if let Some(i) = index.filter(|&i| claimed.insert(i)) {
                live.insert(item.id, i);
            }
        }
    }
    live
}

fn relative(r: RECT, work: RECT) -> Bounds {
    Bounds::new(
        r.left - work.left,
        r.top - work.top,
        r.right - r.left,
        r.bottom - r.top,
    )
}

/// Reserve unaffected positions first. A file returning to an occupied cell
/// must not displace the rest of its column. Use the actual scaled, clamped
/// screen rectangles, including the fallback for a disconnected monitor.
fn arrange(
    config: &DesktopConfig,
    live: &HashSet<u64>,
    displays: &[Monitor],
) -> Option<HashMap<u64, RECT>> {
    let primary = displays.iter().position(|m| m.primary).unwrap_or(0);
    if displays.is_empty() {
        return None;
    }
    let screen = |p: &Placement| {
        displays
            .iter()
            .position(|m| m.name == p.monitor)
            .unwrap_or(primary)
    };
    let mut occupied = vec![Vec::<Bounds>::new(); displays.len()];
    let mut result = HashMap::new();
    let mut displaced = Vec::new();
    let mut items: Vec<_> = config
        .released_items
        .iter()
        .filter(|f| live.contains(&f.id))
        .collect();
    items.sort_by_key(|item| {
        let p = &item.placement;
        let m = &displays[screen(p)];
        (m.name != p.monitor, item.auto_released)
    });
    let mut reserve = |id, idx: usize, b: Bounds| {
        let work = displays[idx].work;
        result.insert(
            id,
            RECT {
                left: work.left + b.x,
                top: work.top + b.y,
                right: work.left + b.right(),
                bottom: work.top + b.bottom(),
            },
        );
    };
    for item in items {
        let p = &item.placement;
        let i = screen(p);
        let m = &displays[i];
        let b = relative(screen_frame_on(p, false, true, m).0, m.work);
        // Independently rounded adjacent DIP edges can share one pixel.
        let collision = occupied[i].iter().any(|a| {
            a.x + 1 < b.right()
                && a.right() > b.x + 1
                && a.y + 1 < b.bottom()
                && a.bottom() > b.y + 1
        });
        if collision {
            displaced.push((item, i));
        } else {
            occupied[i].push(b);
            reserve(item.id, i, b);
        }
    }
    if !displaced.is_empty() && !config.settings.hidden {
        for fence in config.fences.iter().filter(|f| !f.is_hidden_tab()) {
            let i = screen(&fence.placement);
            let m = &displays[i];
            occupied[i].push(relative(
                screen_frame_on(&fence.placement, fence.collapsed, false, m).0,
                m.work,
            ));
        }
    }
    for (item, preferred) in displaced {
        let (index, cell) = std::iter::once(preferred)
            .chain((0..displays.len()).filter(|&i| i != preferred))
            .find_map(|i| {
                let m = &displays[i];
                let b = relative(screen_frame_on(&item.placement, false, true, m).0, m.work);
                let area = (m.work.right - m.work.left, m.work.bottom - m.work.top);
                let cells = drag_placement::place(
                    &[Bounds::new(0, 0, b.w, b.h)],
                    (b.x, b.y),
                    area,
                    &occupied[i],
                )?;
                Some((i, cells[0]))
            })?;
        occupied[index].push(cell);
        reserve(item.id, index, cell);
    }
    Some(result)
}

impl DesktopHost {
    pub(super) fn position_loose_icons(&mut self) {
        if !self.config.settings.organize {
            return;
        }
        let live: HashSet<_> = self
            .fences
            .iter()
            .filter(|w| w.standalone)
            .map(|w| w.id)
            .collect();
        if live.is_empty() {
            return;
        }
        let displays = monitors();
        if displays.is_empty() {
            return;
        }
        let Some(frames) = arrange(&self.config, &live, &displays) else {
            if self.config.settings.icons_hidden_by_zsdesk {
                self.restore_desktop();
                self.notify_error(zsdesk_core::i18n::text(
                    "桌面空间不足，已恢复系统桌面图标；原格子布局仍保留。",
                ));
            }
            return;
        };
        for win in self.fences.iter_mut().filter(|w| w.standalone) {
            if let Some(&r) = frames.get(&win.id) {
                if win.window_rect() != r {
                    let _ = super::super::layer::move_child(win.hwnd, r);
                }
                win.dpi = fence_dpi(win.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn display(name: &str, left: i32, width: i32, dpi: u32) -> Monitor {
        Monitor {
            name: name.into(),
            work: RECT {
                left,
                top: 0,
                right: left + width,
                bottom: 720,
            },
            primary: left == 0,
            dpi,
        }
    }
    fn cell(monitor: &str, x: i32, y: i32) -> Placement {
        Placement {
            monitor: monitor.into(),
            x,
            y,
            width: 96,
            height: 104,
        }
    }
    #[test]
    fn returning_documents_and_clamped_positions_reserve_unaffected_rows_first() {
        let mut config = DesktopConfig::default();
        let a = config.release_item_exact("交底.docx".into(), cell("main", 0, 104));
        let b = config.release_item_exact("交底(副本).docx".into(), cell("main", 0, 104));
        let c = config.release_item_exact("第三行.docx".into(), cell("main", 0, 208));
        let d = config.release_item_exact("D".into(), cell("main", 1600, 104));
        let e = config.release_item_exact("E".into(), cell("main", 1900, 104));
        let before = config.released_items.clone();
        let monitors = [display("main", 0, 1280, 120)];
        let frames = arrange(&config, &HashSet::from([a, b, c, d, e]), &monitors).unwrap();
        assert_eq!(frames[&a].top, 130);
        assert_eq!(frames[&c].top, 260);
        for (&i, r) in &frames {
            assert!(frames.iter().all(|(&j, other)| i == j
                || r.right <= other.left
                || r.left >= other.right
                || r.bottom <= other.top
                || r.top >= other.bottom));
        }
        assert_eq!(before, config.released_items);
        let frames = arrange(&config, &HashSet::from([b, c]), &monitors).unwrap();
        assert_eq!(frames[&b].top, 130);
    }
    #[test]
    fn unplugging_a_monitor_does_not_stack_icons_or_rewrite_the_saved_monitor() {
        let mut config = DesktopConfig::default();
        let other = config.release_item_exact("other".into(), cell("left", 0, 0));
        let first = config.release_item_exact("main".into(), cell("main", 0, 0));
        let monitors = [
            display("main", 0, 1280, 96),
            display("left", -1920, 1920, 144),
        ];
        let live = HashSet::from([first, other]);
        let one = arrange(&config, &live, &monitors[..1]).unwrap();
        assert_eq!(one[&first].left, 0);
        assert_ne!(one[&first], one[&other]);
        let two = arrange(&config, &live, &monitors).unwrap();
        assert_eq!(two[&other].left, -1920);
        assert_eq!(two[&other].right, -1920 + 144);
    }
}
