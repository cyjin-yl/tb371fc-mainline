// SPDX-License-Identifier: AGPL-3.0-only
//! The menu screens as SVG documents, rendered with resvg.
//!
//! Design rules (the owner's "native feel, kill AI slop"):
//! - Device firmware, not a web page: a flat field, at most two rows of line icons,
//!   a label under each. No gradients, glow, glass, shadows or emoji.
//! - One accent: the focused item gets a quiet raised plate and full-contrast
//!   ink; everything else recedes. Day and night palettes share the layout.
//! - Type: a string with any CJK in it is set entirely in Source Han Sans (its
//!   own Latin glyphs share the CJK baseline and size), a pure-Latin string in
//!   Inter. Mixing the two faces inside one line puts the halves on visibly
//!   different optical baselines.
//! - Centring is optical. The block sits a little above the geometric middle,
//!   and every icon is drawn so its visual mass centres on (12, 12) of a
//!   24-unit grid with round caps and joins. No icon copies vendor artwork.
//! - Sizes come from a 1840 px-high reference and scale with the panel.

use std::fmt::Write as _;
use std::sync::Arc;

use resvg::{tiny_skia, usvg};

static INTER_REGULAR: &[u8] = include_bytes!("../fonts/Inter-Regular-latin.otf");
static INTER_MEDIUM: &[u8] = include_bytes!("../fonts/Inter-Medium-latin.otf");
static HAN_REGULAR: &[u8] = include_bytes!("../fonts/SourceHanSansCN-Regular-ui.otf");

pub struct Palette {
    bg: &'static str,
    plate: &'static str,
    ink: &'static str,
    muted: &'static str,
    faint: &'static str,
    accent: &'static str,
}

pub const DARK: Palette = Palette { bg: "#101318", plate: "#1e2939", ink: "#f5f7fa", muted: "#b3bdcb", faint: "#8d99ab", accent: "#8fc4ff" };
pub const LIGHT: Palette = Palette { bg: "#f7f8fa", plate: "#e1edff", ink: "#121b27", muted: "#485669", faint: "#59697f", accent: "#135cae" };

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Sd,
    Img,
    Android,
    Recovery,
    Fastboot,
    Shell,
    Power,
    Xnu,
    Windows,
    Firmware,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "sd" => Kind::Sd,
            "img" => Kind::Img,
            "android" => Kind::Android,
            "recovery" => Kind::Recovery,
            "fastboot" => Kind::Fastboot,
            "shell" => Kind::Shell,
            "power" => Kind::Power,
            "xnu" => Kind::Xnu,
            "windows" => Kind::Windows,
            "firmware" => Kind::Firmware,
            _ => return None,
        })
    }

    /// Icon strokes on a 24x24 grid, optically centred on (12, 12).
    fn icon(self) -> &'static str {
        match self {
            // microSD card: clipped corner, three contacts
            Kind::Sd => "<path d='M8 3h7.5L19 6.5V20a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V6z'/><path d='M9 6.5v3M12 6.5v3M15 7.5v2'/>",
            // a disk image: stacked platters
            Kind::Img => "<ellipse cx='12' cy='6' rx='7.5' ry='2.8'/><path d='M4.5 6v12c0 1.55 3.36 2.8 7.5 2.8s7.5-1.25 7.5-2.8V6'/><path d='M4.5 12c0 1.55 3.36 2.8 7.5 2.8s7.5-1.25 7.5-2.8'/>",
            // the tablet itself
            Kind::Android => "<rect x='5' y='2.5' width='14' height='19' rx='2.2'/><path d='M10.5 18.5h3'/>",
            // circular arrow; the circle sits low-left so arrow + circle balance
            Kind::Recovery => "<path d='M19 12.5a7.5 7.5 0 1 1-2.2-5.3'/><path d='M19 4v4.2h-4.2'/>",
            // flash: arrow into a tray
            Kind::Fastboot => "<path d='M12 3.5v11M7.8 10.3 12 14.5l4.2-4.2'/><path d='M4.5 16.5v2a2 2 0 0 0 2 2h11a2 2 0 0 0 2-2v-2'/>",
            // terminal
            Kind::Shell => "<rect x='3' y='4.5' width='18' height='15' rx='2'/><path d='M7 9.5l3 2.5-3 2.5M12.5 15H17'/>",
            // power: the gap's weight sits high, so the ring drops half a unit
            Kind::Power => "<path d='M12 4v8'/><path d='M7.4 7.1a7 7 0 1 0 9.2 0'/>",
            // a processor die: another kernel (UniXNU)
            Kind::Xnu => "<rect x='6.5' y='6.5' width='11' height='11' rx='1.6'/><rect x='9.5' y='9.5' width='5' height='5' rx='.6'/><path d='M9.5 3.5v3M14.5 3.5v3M9.5 17.5v3M14.5 17.5v3M3.5 9.5h3M3.5 14.5h3M17.5 9.5h3M17.5 14.5h3'/>",
            // a generic application window with a title bar (UEFI desktop OS)
            Kind::Windows => "<rect x='3' y='4.5' width='18' height='15' rx='2'/><path d='M3 8.5h18'/><path d='M6 6.5h.01M8.5 6.5h.01'/>",
            // stacked layers: firmware / another boot stage
            Kind::Firmware => "<path d='M12 3.5 3.5 8 12 12.5 20.5 8z'/><path d='M3.5 12 12 16.5 20.5 12'/><path d='M3.5 16 12 20.5 20.5 16'/>",
        }
    }
}

/// Settings glyph: two sliders.
const SLIDERS: &str = "<path d='M4 8h9M17 8h3M4 16h3M11 16h9'/><circle cx='15' cy='8' r='2'/><circle cx='9' cy='16' r='2'/>";
const CHEVRON: &str = "<path d='M9.5 6.5 15 12l-5.5 5.5'/>";

pub struct Tile<'a> {
    pub kind: Kind,
    pub label: &'a str,
    pub sub: &'a str,
}

pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

pub enum Screen<'a> {
    /// `cur == tiles.len()` focuses the settings button.
    Main { tiles: &'a [Tile<'a>], cur: usize, status: &'a str, debug: bool, card: bool },
    Settings { rows: &'a [(&'a str, String)], cur: usize, note: Option<&'a str> },
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{2e80}'..='\u{9fff}').contains(&c) || ('\u{ff00}'..='\u{ffef}').contains(&c))
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '\'' => o.push_str("&apos;"),
            '"' => o.push_str("&quot;"),
            c if c.is_control() => {}
            c => o.push(c),
        }
    }
    o
}

/// Shortens `s` with an ellipsis to fit `max` units at `size` (a file name
/// can be any length). Widths are estimates: a Han glyph is one em, Latin
/// averages 0.56 em in Inter.
fn fit(s: &str, size: f32, max: f32) -> String {
    let wch = |c: char| size * match c {
        'i' | 'l' | '.' | ' ' => 0.35,
        'W' | 'M' | 'w' | 'm' | '@' => 1.0,
        'A'..='Z' => 0.8,
        c if c.is_ascii() => 0.65,
        _ => 1.0,
    };
    if s.chars().map(wch).sum::<f32>() <= max {
        return s.to_owned();
    }
    let mut w = size; // the ellipsis
    let mut o: String = s.chars().take_while(|&c| {
        w += wch(c);
        w <= max
    }).collect();
    o.push('…');
    o
}

/// One line of text; `anchor` is start, middle or end.
fn text(o: &mut String, x: f32, y: f32, size: f32, medium: bool, fill: &str, anchor: &str, s: &str) {
    let family = if has_cjk(s) { "Source Han Sans CN" } else { "Inter" };
    // Source Han has one weight here; Inter Medium carries emphasis for Latin.
    let weight = if medium && family == "Inter" { 500 } else { 400 };
    // Source Han's U+00B7 is full-width in the CN locale; a separator dot takes
    // Inter's proportional one so "SD 卡 · btrfs" keeps even spacing.
    let body = if family == "Inter" { esc(s) } else { esc(s).replace('·', "<tspan font-family='Inter'>·</tspan>") };
    let _ = write!(
        o,
        "<text x='{x}' y='{y}' font-family='{family}' font-size='{size}' font-weight='{weight}' fill='{fill}' text-anchor='{anchor}'>{body}</text>"
    );
}

fn icon(o: &mut String, x: f32, y: f32, px: f32, ink: &str, body: &str) {
    let k = px / 24.0;
    let _ = write!(
        o,
        "<g transform='translate({x} {y}) scale({k})' fill='none' stroke='{ink}' stroke-width='{}' stroke-linecap='round' stroke-linejoin='round'>{body}</g>",
        // 10 px at the 168 px tile size, never thinner than 3.2 px on screen
        (px * 0.06).max(3.2) / k
    );
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Item(usize),
    Prev,
    Next,
}

pub struct Hit {
    pub target: Target,
    rect: [f32; 4],
}

impl Hit {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let [left, top, width, height] = self.rect;
        x >= left && x < left + width && y >= top && y < top + height
    }
}

pub type Hits = Vec<Hit>;

fn scale(w: f32, h: f32) -> f32 {
    (h / 1840.0).min(w / 1520.0)
}

pub fn page_size(w: f32, h: f32) -> usize {
    let width = w / scale(w, h);
    2 * (((width - 220.0) / 480.0) as usize).clamp(2, 6)
}

/// The SVG document for one frame, and the tap targets on it.
pub fn svg(screen: &Screen, battery: Option<&Battery>, p: &Palette, w: u32, h: u32) -> (String, Hits) {
    let s = scale(w as f32, h as f32);
    let mut hits = Hits::new();
    let (rw, rh) = (w as f32 / s, h as f32 / s);
    let mut o = String::with_capacity(8192);
    let _ = write!(o, "<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}' viewBox='0 0 {rw} {rh}'><rect width='100%' height='100%' fill='{}'/>", p.bg);

    // status line: model at left, battery at right
    text(&mut o, 96.0, 104.0, 30.0, true, p.faint, "start", "TB371FC");
    if let Some(b) = battery {
        let (bx, by) = (rw - 96.0 - 56.0, 80.0);
        let fill_w = 44.0 * b.percent.min(100) as f32 / 100.0;
        let _ = write!(
            o,
            "<rect x='{bx}' y='{by}' width='52' height='26' rx='5' fill='none' stroke='{m}' stroke-width='2.5'/>\
             <rect x='{}' y='{}' width='4' height='10' rx='1.5' fill='{m}'/>\
             <rect x='{}' y='{}' width='{fill_w}' height='18' rx='2.5' fill='{m}'/>",
            bx + 54.0,
            by + 8.0,
            bx + 4.0,
            by + 4.0,
            m = p.muted
        );
        let label = if b.charging { format!("充电中 {}%", b.percent) } else { format!("{}%", b.percent) };
        text(&mut o, bx - 20.0, 104.0, 30.0, false, p.muted, "end", &label);
    }

    match screen {
        Screen::Main { tiles, cur, status, debug, card } => {
            let mut state = if *card { "SD 卡".to_owned() } else { "无 SD 启动项".to_owned() };
            if *debug {
                state.push_str("  ·  USB 串口调试");
            }
            text(&mut o, 300.0, 104.0, 30.0, false, p.muted, "start", &state);
            main_screen(&mut o, &mut hits, tiles, *cur, status, p, rw, rh);
        }
        Screen::Settings { rows, cur, note } => settings_screen(&mut o, &mut hits, rows, *cur, *note, p, rw, rh),
    }
    o.push_str("</svg>");
    for r in &mut hits {
        r.rect.iter_mut().for_each(|v| *v *= s);
    }
    (o, hits)
}

fn main_screen(o: &mut String, hits: &mut Hits, tiles: &[Tile], cur: usize, status: &str, p: &Palette, rw: f32, rh: f32) {
    let n = tiles.len().max(1);
    let capacity = page_size(rw, rh);
    let page = cur.min(n - 1) / capacity;
    let start = page * capacity;
    let visible = (n - start).min(capacity);
    let rows = visible.div_ceil(capacity / 2);
    let cols = visible.div_ceil(rows);
    let pitch = ((rw - 220.0) / cols as f32).min(520.0);
    let tile = pitch - 32.0;
    let middle = rh * 0.48;
    let top = middle - rows as f32 * 233.0;
    let heading = tiles.get(cur).map_or("启动设置", |t| t.label);
    text(o, rw / 2.0, top - 96.0, 62.0, true, p.ink, "middle", &fit(heading, 62.0, rw - 260.0));
    for (j, t) in tiles.iter().skip(start).take(visible).enumerate() {
        let i = start + j;
        let (row, col) = (j / cols, j % cols);
        let in_row = cols.min(visible - row * cols);
        let cx = rw / 2.0 + (col as f32 + 0.5 - in_row as f32 / 2.0) * pitch;
        let x = cx - tile / 2.0;
        let y = top + row as f32 * 466.0;
        let sel = i == cur;
        hits.push(Hit { target: Target::Item(i), rect: [x, y, tile, 420.0] });
        if sel {
            let _ = write!(o, "<rect x='{x}' y='{y}' width='{tile}' height='420' rx='54' fill='{}' stroke='{}' stroke-width='4'/>", p.plate, p.accent);
        }
        let ink = if sel { p.ink } else { p.muted };
        icon(o, cx - 78.0, y + 60.0, 156.0, if sel { p.accent } else { ink }, t.kind.icon());
        let label = t.label.strip_suffix(".recovery").unwrap_or(t.label);
        text(o, cx, y + 300.0, 40.0, sel, ink, "middle", &fit(label, 40.0, tile - 32.0));
        text(o, cx, y + 356.0, 30.0, false, p.faint, "middle", &fit(t.sub, 30.0, tile - 32.0));
    }
    if n > capacity {
        let pages = n.div_ceil(capacity);
        let cx = rw / 2.0;
        let y = middle + 540.0;
        text(o, cx, y + 12.0, 34.0, true, p.muted, "middle", &format!("{} / {pages}", page + 1));
        if page > 0 {
            icon(o, cx - 176.0, y - 24.0, 48.0, p.muted, "<path d='M14.5 6.5 9 12l5.5 5.5'/>");
            hits.push(Hit { target: Target::Prev, rect: [cx - 220.0, y - 56.0, 136.0, 112.0] });
        }
        if page + 1 < pages {
            icon(o, cx + 128.0, y - 24.0, 48.0, p.muted, CHEVRON);
            hits.push(Hit { target: Target::Next, rect: [cx + 84.0, y - 56.0, 136.0, 112.0] });
        }
    }
    if !status.is_empty() {
        text(o, rw / 2.0, rh - 214.0, 38.0, false, p.ink, "middle", &fit(status, 38.0, rw - 300.0));
    }
    text(o, rw / 2.0, rh - 112.0, 32.0, false, p.faint, "middle", "音量键选择 · 电源键确认");

    // settings, bottom right: a quiet button that reads as part of the chrome
    let sel = cur == tiles.len();
    // padding 28 | icon 40 | 16 | four 30 px glyphs | 28
    let (bw, bh) = (232.0, 84.0);
    let (bx, by) = (rw - 72.0 - bw, rh - 112.0 - 56.0);
    hits.push(Hit { target: Target::Item(tiles.len()), rect: [bx, by, bw, bh] });
    if sel {
        let _ = write!(o, "<rect x='{bx}' y='{by}' width='{bw}' height='{bh}' rx='22' fill='{}'/>", p.plate);
    }
    let ink = if sel { p.ink } else { p.muted };
    icon(o, bx + 28.0, by + (bh - 40.0) / 2.0, 40.0, ink, SLIDERS);
    text(o, bx + 84.0, by + bh / 2.0 + 11.0, 30.0, false, ink, "start", "启动设置");
}

fn settings_screen(o: &mut String, hits: &mut Hits, rows: &[(&str, String)], cur: usize, note: Option<&str>, p: &Palette, rw: f32, rh: f32) {
    let half = (rw / 2.0 - 120.0).min(760.0);
    let (x0, x1) = (rw / 2.0 - half, rw / 2.0 + half);
    let row_h = 132.0;
    let block = rows.len() as f32 * row_h;
    let top = rh * 0.48 - block / 2.0;
    text(o, x0, top - 96.0, 60.0, false, p.ink, "start", "启动设置");
    text(o, x0, top - 40.0, 28.0, false, p.faint, "start", note.unwrap_or("保存在平板上，串口调试下次启动生效"));
    for (i, (k, v)) in rows.iter().enumerate() {
        let y = top + 24.0 + i as f32 * row_h;
        let sel = i == cur;
        hits.push(Hit { target: Target::Item(i), rect: [x0 - 40.0, y, x1 - x0 + 80.0, row_h - 16.0] });
        if sel {
            let _ = write!(o, "<rect x='{}' y='{y}' width='{}' height='{}' rx='28' fill='{}'/>", x0 - 40.0, x1 - x0 + 80.0, row_h - 16.0, p.plate);
        }
        let ink = if sel { p.ink } else { p.muted };
        let base = y + (row_h - 16.0) / 2.0 + 14.0;
        text(o, x0, base, 40.0, sel, ink, "start", k);
        if v.is_empty() {
            continue;
        }
        text(o, x1 - 44.0, base, 40.0, false, ink, "end", &fit(v, 40.0, x1 - x0 - 420.0));
        icon(o, x1 - 34.0, base - 28.0, 36.0, if sel { p.ink } else { p.faint }, CHEVRON);
    }
    text(o, rw / 2.0, rh - 112.0, 30.0, false, p.faint, "middle", "音量键选择 · 电源键更改");
}

pub struct Renderer {
    fonts: usvg::FontdbResolver,
}

impl Renderer {
    pub fn new() -> Renderer {
        Renderer {
            fonts: usvg::FontdbResolver::new(|| {
                let mut db = usvg::fontdb::Database::new();
                for f in [INTER_REGULAR, INTER_MEDIUM, HAN_REGULAR] {
                    db.load_font_source(usvg::fontdb::Source::Binary(Arc::new(f)));
                }
                db
            }),
        }
    }

    pub fn render(&self, svg: &str, w: u32, h: u32) -> Option<tiny_skia::Pixmap> {
        let resolvers = usvg::Resolvers { font: &self.fonts, ..Default::default() };
        let tree = usvg::Tree::from_str(svg, &usvg::Options::default(), &resolvers).ok()?;
        let mut pm = tiny_skia::Pixmap::new(w, h)?;
        resvg::render(&tree, tiny_skia::Transform::identity(), &mut pm.as_mut());
        Some(pm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paging_keeps_selection_visible_and_taps_use_global_indexes() {
        let tiles: Vec<_> = (0..27).map(|_| Tile {
            kind: Kind::Recovery, label: "xnu-macos-v83.recovery", sub: "boot v2",
        }).collect();
        for (w, h) in [(2944, 1840), (1280, 720), (1024, 768), (720, 1280)] {
            for cur in 0..=tiles.len() {
                let screen = Screen::Main { tiles: &tiles, cur, status: "", card: true, debug: true };
                let (_, hits) = svg(&screen, None, &DARK, w, h);
                assert!(hits.iter().any(|hit| hit.target == Target::Item(cur)));
                for hit in &hits {
                    let [x, y, width, height] = hit.rect;
                    assert!(x >= 0.0 && y >= 0.0 && x + width <= w as f32 && y + height <= h as f32);
                    let center = (x + width / 2.0, y + height / 2.0);
                    assert_eq!(hits.iter().filter(|r| r.contains(center.0, center.1)).count(), 1);
                }
            }
        }
    }
}
