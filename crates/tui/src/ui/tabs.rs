//! The device tab strip (shared by the dashboard and the timeline overview).
//!
//! Overflow: when every tab does not fit, names shorten in steps ("GeForce RTX 40…") down
//! to [`NAME_MIN`] characters; if even that does not fit, the strip scrolls so the
//! SELECTED tab is always visible, with "‹N" / "N›" markers counting the tabs hidden on
//! each side — a clipped strip says so, it never silently drops a device. In live mode the
//! selected tab also carries its "why" badge (see `overview::why_badge`).

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use super::overview::live_badge;
use super::vendor_color;
use crate::app::{App, Mode};
use crate::collector::Shared;

/// Name-length caps tried in order before the strip resorts to scrolling.
const NAME_CAPS: [usize; 5] = [usize::MAX, 24, 16, 12, NAME_MIN];
/// The shortest a name gets: past this a name stops identifying anything.
const NAME_MIN: usize = 8;
/// The divider between tabs, and its width in cells.
const DIVIDER: &str = "│";
const DIVIDER_W: usize = 1;

/// Which tabs are drawn, and how far names are cut.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct TabPlan {
    pub name_cap: usize,
    /// Drawn tabs: `[start, end)`.
    pub start: usize,
    pub end: usize,
}

fn marker_w(hidden: usize) -> usize {
    // "‹N " / " N›"
    hidden.to_string().len() + 2
}

/// Plan the strip: `tabs[i] = (fixed width, name width)` — the fixed part is everything
/// but the name (index chip, padding, LOST flag, badge). Shorten names first, then scroll
/// around `selected`.
pub(super) fn plan_tabs(tabs: &[(usize, usize)], selected: usize, avail: usize) -> TabPlan {
    let n = tabs.len();
    if n == 0 {
        return TabPlan {
            name_cap: usize::MAX,
            start: 0,
            end: 0,
        };
    }
    let total = |cap: usize, s: usize, e: usize| {
        (s..e)
            .map(|i| tabs[i].0 + tabs[i].1.min(cap))
            .sum::<usize>()
            + (e - s).saturating_sub(1) * DIVIDER_W
    };
    for cap in NAME_CAPS {
        if total(cap, 0, n) <= avail {
            return TabPlan {
                name_cap: cap,
                start: 0,
                end: n,
            };
        }
    }
    let cap = NAME_MIN;
    let fits = |s: usize, e: usize| {
        let left = if s > 0 { marker_w(s) } else { 0 };
        let right = if e < n { marker_w(n - e) } else { 0 };
        total(cap, s, e) + left + right <= avail
    };
    let sel = selected.min(n - 1);
    let (mut s, mut e) = (sel, sel + 1);
    loop {
        let mut grew = false;
        if e < n && fits(s, e + 1) {
            e += 1;
            grew = true;
        }
        if s > 0 && fits(s - 1, e) {
            s -= 1;
            grew = true;
        }
        if !grew {
            break;
        }
    }
    TabPlan {
        name_cap: cap,
        start: s,
        end: e,
    }
}

/// `name` cut to `cap` characters, the cut marked with "…".
pub(super) fn shorten(name: &str, cap: usize) -> String {
    if name.chars().count() <= cap {
        return name.to_string();
    }
    let mut s: String = name.chars().take(cap.saturating_sub(1)).collect();
    s.push('…');
    s
}

pub(super) fn render_tabs(f: &mut Frame, area: Rect, app: &App, shared: &Shared) {
    let (line, _) = strip(app, shared, area.width as usize);
    f.render_widget(line, area);
}

/// The device tab under column `x` of a strip drawn in `area`. Computed from the very
/// same [`strip`] plan the renderer draws (shortened names, scrolled window, badge), so
/// a click maps onto exactly what is on screen; the dividers and the ‹N / N› markers
/// select nothing.
pub(super) fn tab_at(app: &App, shared: &Shared, area: Rect, x: u16) -> Option<usize> {
    if x < area.x || x >= area.right() {
        return None;
    }
    let col = (x - area.x) as usize;
    let (_, hits) = strip(app, shared, area.width as usize);
    hits.into_iter()
        .find(|&(_, s, e)| col >= s && col < e)
        .map(|(i, _, _)| i)
}

/// The strip as one line, plus each drawn tab's `(index, start, end)` column span
/// (relative to the strip's left edge, end exclusive).
fn strip(app: &App, shared: &Shared, width: usize) -> (Line<'static>, Vec<(usize, usize, usize)>) {
    let now = gpuviewer_core::now_ms();
    // Per tab: (index chip, LOST flag, badge) — everything except the name.
    struct Tab<'a> {
        chip: String,
        name: &'a str,
        lost: bool,
        badge: Option<super::overview::WhyBadge>,
        color: Color,
    }
    let tabs: Vec<Tab> = shared
        .infos
        .iter()
        .enumerate()
        .map(|(i, info)| Tab {
            chip: format!(" {i} "),
            name: &info.name,
            // A lost device is flagged in the strip itself so the dead tab is visible
            // while ANOTHER device is selected — per-device loss must never hide behind
            // tab selection (the footer stays quiet: the other devices are still live).
            lost: shared.lost.get(i).copied().flatten().is_some(),
            // The badge describes the present, so only the live view carries it.
            badge: (i == app.selected && app.mode == Mode::Live)
                .then(|| live_badge(shared, i, now))
                .flatten(),
            color: vendor_color(info.vendor),
        })
        .collect();

    // Widths: " " + chip + " name " + "LOST " + "badge " + " ".
    let widths: Vec<(usize, usize)> = tabs
        .iter()
        .map(|t| {
            let fixed = 1
                + t.chip.chars().count()
                + 2
                + if t.lost { 5 } else { 0 }
                + t.badge.as_ref().map_or(0, |b| b.text.chars().count() + 1)
                + 1;
            (fixed, t.name.chars().count())
        })
        .collect();
    let plan = plan_tabs(&widths, app.selected, width);

    let marker = Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut hits = Vec::new();
    let mut col = 0usize;
    if plan.start > 0 {
        let m = format!("‹{} ", plan.start);
        col += m.chars().count();
        spans.push(Span::styled(m, marker));
    }
    for (k, i) in (plan.start..plan.end).enumerate() {
        let t = &tabs[i];
        if k > 0 {
            spans.push(Span::raw(DIVIDER));
            col += DIVIDER_W;
        }
        let tab_start = col;
        let sel = if i == app.selected {
            Modifier::BOLD | Modifier::UNDERLINED
        } else {
            Modifier::empty()
        };
        let name = format!(" {} ", shorten(t.name, plan.name_cap));
        col += 1 + t.chip.chars().count() + name.chars().count() + 1;
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            t.chip.clone(),
            Style::default()
                .fg(Color::Black)
                .bg(t.color)
                .add_modifier(sel),
        ));
        spans.push(Span::styled(name, Style::default().add_modifier(sel)));
        if t.lost {
            col += 5;
            spans.push(Span::styled(
                "LOST ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ));
        }
        if let Some(b) = &t.badge {
            col += b.text.chars().count() + 1;
            spans.push(Span::styled(b.text.clone(), b.style()));
            spans.push(Span::raw(" "));
        }
        spans.push(Span::raw(" "));
        hits.push((i, tab_start, col.min(width)));
    }
    if plan.end < tabs.len() {
        spans.push(Span::styled(format!(" {}›", tabs.len() - plan.end), marker));
    }
    (Line::from(spans), hits)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use gpuviewer_core::{DeviceId, StaticInfo, Vendor};
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;
    use ratatui::Terminal;

    use super::{plan_tabs, shorten, TabPlan};
    use crate::app::App;
    use crate::collector::{Collector, Shared};

    #[test]
    fn plan_fits_all_then_shortens_then_scrolls() {
        let tabs = vec![(6, 20); 3];
        // 3×26 + 2 dividers = 80.
        assert_eq!(
            plan_tabs(&tabs, 0, 80),
            TabPlan {
                name_cap: usize::MAX,
                start: 0,
                end: 3
            }
        );
        // Needs shortening: cap 16 → 3×22 + 2 = 68.
        assert_eq!(plan_tabs(&tabs, 0, 70).name_cap, 16);
        // Nine tabs at the minimum cap (14 each + dividers) cannot fit 40 cols: scroll,
        // and the selected tab is always inside the window.
        let nine = vec![(6, 20); 9];
        for sel in 0..9 {
            let p = plan_tabs(&nine, sel, 40);
            assert!(p.start <= sel && sel < p.end, "sel {sel} hidden: {p:?}");
            assert!(p.end - p.start < 9);
            let used: usize = (p.end - p.start) * 14
                + (p.end - p.start - 1)
                + if p.start > 0 { 3 } else { 0 }
                + if p.end < 9 { 3 } else { 0 };
            assert!(used <= 40, "{p:?} overflows");
        }
        assert_eq!(plan_tabs(&[], 0, 40).end, 0);
    }

    #[test]
    fn shorten_marks_the_cut() {
        assert_eq!(shorten("RTX 4090", 16), "RTX 4090");
        assert_eq!(shorten("GeForce RTX 4090 Laptop GPU", 12), "GeForce RTX…");
    }

    fn draw(app: &App, shared: &Arc<Mutex<Shared>>, w: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, 30)).unwrap();
        {
            let sh = shared.lock().unwrap();
            t.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
        }
        // The strip is the first row.
        t.backend().to_string().lines().next().unwrap().to_string()
    }

    /// Nine GPUs on an 80-column strip: names shorten, the strip scrolls with counted
    /// markers, and the selected tab stays visible wherever it is.
    #[test]
    fn nine_gpus_overflow_markers_and_selected_visible() {
        let infos = (0..9)
            .map(|i| StaticInfo {
                id: DeviceId(format!("0000:{:02x}:00.0", i + 1)),
                vendor: Vendor::Nvidia,
                name: format!("NVIDIA GeForce RTX 4090 #{i}"),
                backend: "test".into(),
                mem_total_bytes: None,
                power_limit_mw: None,
                max_sm_clock_mhz: None,
                temp_slowdown_c: None,
                driver_version: None,
                process_hint: None,
                source_caveat: None,
                pcie_max_gen: None,
                pcie_max_width: None,
                limits: Default::default(),
            })
            .collect();
        let collector = Collector::stationary(infos, None);
        let shared = Arc::clone(&collector.shared);
        let mut app = App::new(collector);
        let strip = draw(&app, &shared, 80);
        assert!(strip.contains("NVIDIA …"), "names shorten:\n{strip}");
        assert!(
            strip.contains('›'),
            "hidden tabs to the right are flagged:\n{strip}"
        );
        assert!(!strip.contains('‹'), "{strip}");

        app.handle_key(KeyCode::Char('8'));
        let strip = draw(&app, &shared, 80);
        assert!(
            strip.contains(" 8 "),
            "the selected tab is visible:\n{strip}"
        );
        assert!(
            strip.contains('‹'),
            "hidden tabs to the left are flagged:\n{strip}"
        );
        assert!(!strip.contains('›'), "{strip}");

        app.handle_key(KeyCode::Char('4'));
        let strip = draw(&app, &shared, 80);
        assert!(strip.contains(" 4 ") && strip.contains('‹') && strip.contains('›'));

        // Wide enough: all nine with full names, no markers.
        let strip = draw(&app, &shared, 400);
        assert!(strip.contains("NVIDIA GeForce RTX 4090 #8"), "{strip}");
        assert!(!strip.contains('‹') && !strip.contains('›'));
    }
}
