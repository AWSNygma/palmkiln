//! Immediate-mode UI: buttons, labels, panels, toggles, sliders, text fields, scrolling
//! lists, rows and columns, laid out inside the safe area. Every widget is a named
//! [`Target`](crate::sprite::Target), so input scripts tap it by name, `PK_DUMP` lists it
//! and VoiceOver reads it, and every widget can take focus from arrow keys, Tab or a
//! controller and be activated with Enter, Space or A.
//!
//! The game keeps a [`UiState`] and a [`Theme`], and builds the UI every frame:
//!
//! ```ignore
//! let mut ui = Ui::new(UiInput::of(ctx), frame, &mut self.ui, &mut self.font, &self.theme);
//! ui.panel(ui.area().place(ui.pt(320.0), ui.pt(260.0), 0.5, 0.5), |ui| {
//!     ui.label("Settings");
//!     ui.toggle("Music", &mut self.music);
//!     ui.slider("Volume", &mut self.volume, 0.0..=1.0);
//!     if ui.button("Done") { self.screen = Screen::Game; }
//! });
//! ```
//!
//! Sizes and rectangles are drawable pixels, like `ctx.screen`, touches and targets; the
//! theme's sizes are points and `Ui::pt` converts. A widget's name is its scope (`Ui::scope`)
//! and its label in lower case with `_` for spaces (`"settings.music"`); write
//! `"Label##name"` to choose the name yourself.

use crate::font::{Font, GLYPH_H};
use crate::image::{sd_box, Col, Image, ShelfPacker};
use crate::input::{Gesture, KeyCode, Keyboard, Mouse, V2};
use crate::math::Rect;
use crate::sprite::{Cam, Frame, Rgba, Role, TexId, Uv};
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::Mutex;

/// Text drawing for the UI: the engine's bitmap [`Font`], [`TtFont`] (feature `text`) or a
/// game's own.
pub trait UiFont {
    /// Size of `s` drawn at `px` pixels high.
    fn measure(&mut self, s: &str, px: f32) -> V2;
    /// Draw `s` with its top left at `x, y`. The frame's layer may change; the UI restores it.
    fn draw(&mut self, frame: &mut Frame, s: &str, x: f32, y: f32, px: f32, color: Rgba);
}

/// Whole font dots, so the 5x7 font stays crisp.
fn bitmap_dot(px: f32) -> f32 {
    (px / GLYPH_H).round().max(1.0)
}

/// The 5x7 bitmap font, which must be baked into the theme's texture.
impl UiFont for Font {
    fn measure(&mut self, s: &str, px: f32) -> V2 {
        let dot = bitmap_dot(px);
        V2::new(Font::measure(self, s, dot), Font::height(dot))
    }
    fn draw(&mut self, frame: &mut Frame, s: &str, x: f32, y: f32, px: f32, color: Rgba) {
        Font::draw(self, frame, s, x.round(), y.round(), bitmap_dot(px), color);
    }
}

/// TrueType text for the UI (feature `text`).
#[cfg(feature = "text")]
pub struct TtFont<'a> {
    pub text: &'a mut crate::text::Text,
    pub gfx: &'a mut crate::gfx::Renderer,
    pub font: crate::text::FontId,
}

#[cfg(feature = "text")]
impl UiFont for TtFont<'_> {
    fn measure(&mut self, s: &str, px: f32) -> V2 {
        let b = self.text.measure(s, &crate::text::Style::new(self.font, px));
        V2::new(b.w, b.h)
    }
    fn draw(&mut self, frame: &mut Frame, s: &str, x: f32, y: f32, px: f32, color: Rgba) {
        self.text.draw(self.gfx, frame, s, x, y, &crate::text::Style::new(self.font, px).color(color));
    }
}

/// A nine-slice source in the theme's texture (see `Frame::nine_slice`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slice {
    pub uv: Uv,
    pub tex_w: u32,
    pub tex_h: u32,
    /// Border in source pixels on every side.
    pub border: f32,
}

/// The pieces of the theme painted into the game's atlas (`ThemeArt::bake`), or a white
/// texel alone for flat rectangles (`ThemeArt::flat`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemeArt {
    pub white: Uv,
    /// Filled rounded rectangle, for panels, buttons and fields.
    pub round: Option<Slice>,
    /// Rounded outline, for the focus ring.
    pub ring: Option<Slice>,
    /// Filled circle, for slider knobs and toggle thumbs.
    pub dot: Option<Uv>,
}

/// Corner radius of the baked shapes, in source pixels.
const BAKE_R: f32 = 14.0;

impl ThemeArt {
    /// Flat rectangles from a white texel in the theme's texture.
    pub fn flat(white: Uv) -> ThemeArt {
        ThemeArt { white, round: None, ring: None, dot: None }
    }

    /// Paint a white texel, a rounded rectangle, a rounded outline and a circle into `img`
    /// (about 160 x 52 pixels of the packer), for a theme drawn from that atlas.
    pub fn bake(img: &mut Image, packer: &mut ShelfPacker) -> ThemeArt {
        let (tw, th) = (img.w, img.h);
        let white = Col(1.0, 1.0, 1.0, 1.0);
        let (wx, wy) = packer.alloc(4, 4).expect("ui theme: atlas full");
        img.rect(wx as f32, wy as f32, 4.0, 4.0, white);
        let s = 48.0;
        let mut piece = |paint: &dyn Fn(&mut Image, f32, f32)| {
            let (x, y) = packer.alloc(s as u32 + 2, s as u32 + 2).expect("ui theme: atlas full");
            paint(img, x as f32 + 1.0, y as f32 + 1.0);
            Uv::from_px(x + 1, y + 1, s as u32, s as u32, tw, th)
        };
        let round = piece(&|img, x, y| img.round_rect(x, y, s, s, BAKE_R, white));
        let ring = piece(&|img, x, y| {
            let (cx, cy, h) = (x + s * 0.5, y + s * 0.5, s * 0.5);
            img.sdf(x, y, x + s, y + s, white, |px, py| (sd_box(px - cx, py - cy, h - BAKE_R, h - BAKE_R) - BAKE_R + 1.5).abs() - 1.5);
        });
        let dot = piece(&|img, x, y| img.circle(x + s * 0.5, y + s * 0.5, s * 0.5 - 1.0, white));
        let slice = |uv| Some(Slice { uv, tex_w: tw, tex_h: th, border: BAKE_R + 2.0 });
        ThemeArt { white: Uv::from_px(wx + 1, wy + 1, 2, 2, tw, th), round: slice(round), ring: slice(ring), dot: Some(dot) }
    }
}

/// Colours, sizes (points) and art for the UI. Every field is public; start from `Theme::new`.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    /// The texture with the art and the font.
    pub tex: TexId,
    pub art: ThemeArt,
    pub text_pt: f32,
    /// Height of buttons, toggles, sliders, fields and list rows (44 is Apple's minimum
    /// tap target).
    pub row_pt: f32,
    pub gap_pt: f32,
    pub pad_pt: f32,
    pub radius_pt: f32,
    pub text: Rgba,
    pub text_dim: Rgba,
    pub panel: Rgba,
    pub button: Rgba,
    pub button_down: Rgba,
    pub accent: Rgba,
    pub field: Rgba,
    pub track: Rgba,
    pub focus: Rgba,
}

impl Theme {
    pub fn new(tex: TexId, art: ThemeArt) -> Theme {
        Theme {
            tex,
            art,
            text_pt: 17.0,
            row_pt: 44.0,
            gap_pt: 8.0,
            pad_pt: 14.0,
            radius_pt: 10.0,
            text: Rgba::rgb(240, 240, 245),
            text_dim: Rgba::rgb(150, 154, 168),
            panel: Rgba::new(22, 24, 32, 235),
            button: Rgba::rgb(58, 64, 84),
            button_down: Rgba::rgb(40, 44, 58),
            accent: Rgba::rgb(255, 170, 50),
            field: Rgba::rgb(12, 13, 18),
            track: Rgba::rgb(70, 74, 90),
            focus: Rgba::rgb(110, 190, 255),
        }
    }
}

/// What the UI reads from the frame's input, copied from `Ctx` (`UiInput::of(ctx)`), or
/// built by hand in tests.
#[derive(Clone, Copy, Debug)]
pub struct UiInput<'a> {
    pub screen: V2,
    pub ppp: f32,
    pub safe: crate::core::Insets,
    pub dt: f32,
    pub gestures: &'a [Gesture],
    pub keyboard: &'a Keyboard,
    pub mouse: Mouse,
    pub hover: Option<V2>,
    pub touches: &'a [(u64, V2)],
    /// Controller or game-defined navigation this frame, added to the keyboard's.
    pub nav: Nav,
}

impl<'a> UiInput<'a> {
    pub fn of(ctx: &crate::core::Ctx<'a>) -> UiInput<'a> {
        UiInput {
            screen: ctx.screen,
            ppp: ctx.ppp,
            safe: ctx.safe,
            dt: ctx.dt,
            gestures: ctx.gestures,
            keyboard: ctx.keyboard,
            mouse: ctx.mouse,
            hover: ctx.hover,
            touches: ctx.touches,
            nav: Nav::from_pads(&crate::pads::pads()),
        }
    }

    /// Add navigation from a controller or the game's own bindings.
    pub fn with_nav(mut self, nav: Nav) -> UiInput<'a> {
        self.nav = self.nav.or(nav);
        self
    }
}

/// Focus navigation for one frame: move, activate, go back, adjust.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Nav {
    pub next: bool,
    pub prev: bool,
    /// Left and right: adjust a focused slider or toggle (focus moves with up, down and Tab).
    pub left: bool,
    pub right: bool,
    pub activate: bool,
    pub back: bool,
}

impl Nav {
    pub fn or(self, o: Nav) -> Nav {
        Nav {
            next: self.next || o.next,
            prev: self.prev || o.prev,
            left: self.left || o.left,
            right: self.right || o.right,
            activate: self.activate || o.activate,
            back: self.back || o.back,
        }
    }

    fn any(self) -> bool {
        self != Nav::default()
    }

    /// Any controller: the D-pad or left stick moves (up and down move focus, left and right
    /// adjust), A activates, B goes back.
    pub fn from_pads(pads: &crate::pads::Pads) -> Nav {
        use crate::pads::Button as B;
        let mut n = Nav::default();
        for p in pads.iter() {
            n = n.or(Nav {
                next: p.pressed(B::Down) || p.pressed(B::LeftStickDown),
                prev: p.pressed(B::Up) || p.pressed(B::LeftStickUp),
                left: p.pressed(B::Left) || p.pressed(B::LeftStickLeft),
                right: p.pressed(B::Right) || p.pressed(B::LeftStickRight),
                activate: p.pressed(B::A),
                back: p.pressed(B::B),
            });
        }
        n
    }

    /// Arrows, Tab and Shift+Tab, Enter and Space, Escape.
    pub fn from_keyboard(k: &Keyboard) -> Nav {
        let p = |c| k.pressed_or_repeated(c);
        let tab = k.presses.iter().find(|p| p.code == KeyCode::Tab);
        Nav {
            next: p(KeyCode::Down) || tab.is_some_and(|t| !t.mods.shift),
            prev: p(KeyCode::Up) || tab.is_some_and(|t| t.mods.shift),
            left: p(KeyCode::Left),
            right: p(KeyCode::Right),
            activate: k.pressed(KeyCode::Enter) || k.pressed(KeyCode::Space) || k.pressed(KeyCode::NumpadEnter),
            back: k.pressed(KeyCode::Escape),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ScrollState {
    offset: f32,
    vel: f32,
    content: f32,
    /// Seconds a finger has rested on it since it last moved.
    still: f32,
}

/// What a drag in progress belongs to.
#[derive(Clone, Debug, PartialEq)]
enum DragOwner {
    Slider(String),
    Scroll(String),
    Nothing,
}

/// The UI's memory between frames. Keep one in the game and pass it to `Ui::new`.
#[derive(Debug, Default)]
pub struct UiState {
    focus: Option<String>,
    /// Draw the focus ring (after a key or controller press; a touch hides it).
    focus_visible: bool,
    /// Focusable widgets in the order the last frame drew them.
    order: Vec<String>,
    /// The text field taking typed text.
    editing: Option<String>,
    keyboard_shown: bool,
    /// Frames left to keep the field being edited in view (while the keyboard slides in).
    reveal_frames: u32,
    drag: Option<DragOwner>,
    scroll: HashMap<String, ScrollState>,
    /// Widgets and panels drawn last frame, for `over`.
    hits: Vec<Rect>,
    time: f32,
    /// The focused widget a scroll area was last moved to show (reveal once per move, so
    /// the wheel can scroll away from it).
    revealed: Option<String>,
    /// Frames the field being edited hasn't been drawn.
    editing_missing: u32,
    /// Buffers reused from frame to frame.
    scratch_names: HashMap<String, u32>,
    scratch_order: Vec<String>,
    scratch_hits: Vec<Rect>,
}

impl UiState {
    /// A point (drawable pixels) is over a widget or panel drawn last frame: the game
    /// should not treat a touch there as a touch on the world.
    pub fn over(&self, p: V2) -> bool {
        self.hits.iter().any(|r| r.contains(p))
    }

    /// Name of the focused widget.
    pub fn focused(&self) -> Option<&str> {
        self.focus.as_deref()
    }

    /// Give a widget focus by name (shows the focus ring), or clear it.
    pub fn set_focus(&mut self, name: Option<&str>) {
        self.focus = name.map(str::to_string);
        self.focus_visible = self.focus.is_some();
    }

    /// The text field being typed into, if any.
    pub fn editing(&self) -> Option<&str> {
        self.editing.as_deref()
    }

    /// Stop typing into a text field (hides the on-screen keyboard).
    pub fn stop_editing(&mut self) {
        self.editing = None;
    }
}

/// VoiceOver adjustments (swipe up or down on a slider) waiting for the slider they name:
/// (name, direction, frame queued). The slider that draws with that name takes its own, so
/// a game with several `Ui`s a frame (a HUD and a menu) gets each to the right one.
static ADJUST: Mutex<Vec<(String, i8, u64)>> = Mutex::new(Vec::new());

/// Called by the iOS host when VoiceOver adjusts the target `name` up (+1) or down (-1).
#[allow(dead_code)]
pub(crate) fn queue_adjust(name: &str, dir: i8) {
    if let Ok(mut q) = ADJUST.lock() {
        q.push((name.to_string(), dir, crate::log::frame()));
    }
}

/// Take the waiting adjustments for `name` (and drop any no slider claimed for a few frames).
fn take_adjust(name: &str) -> i32 {
    let Ok(mut q) = ADJUST.lock() else { return 0 };
    if q.is_empty() {
        return 0;
    }
    let now = crate::log::frame();
    let mut sum = 0;
    q.retain(|(n, d, f)| {
        if n == name {
            sum += *d as i32;
            false
        } else {
            now.saturating_sub(*f) < 3
        }
    });
    sum
}

/// The frame a `Ui` last finished, and whether a `Ui` showed the on-screen keyboard: if no
/// `Ui` runs for a frame while it's up (the game left the screen mid-edit), the engine hides it.
static UI_FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static UI_KEYBOARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// After a frame (the host): hide a keyboard a `Ui` showed if no `Ui` ran this frame.
pub(crate) fn after_frame(frame: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if UI_KEYBOARD.load(Relaxed) && UI_FRAME.load(Relaxed) < frame {
        UI_KEYBOARD.store(false, Relaxed);
        crate::platform::set_text_input(false);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Dir {
    Column,
    Row,
    /// Equal cells of this width.
    Cells(f32),
}

#[derive(Clone, Copy, Debug)]
struct Layout {
    rect: Rect,
    dir: Dir,
    cursor: f32,
}

/// Result of a text field this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FieldResult {
    pub changed: bool,
    /// Enter (or Done on the on-screen keyboard) was pressed.
    pub submitted: bool,
}

/// One frame's UI. Build it, call widgets, drop it (or call `end`).
pub struct Ui<'a> {
    input: UiInput<'a>,
    frame: &'a mut Frame,
    st: &'a mut UiState,
    font: &'a mut dyn UiFont,
    theme: &'a Theme,
    layouts: Vec<Layout>,
    scopes: Vec<String>,
    /// Rect for the next widget (`place`).
    placed: Option<Rect>,
    clip: Option<Rect>,
    /// Scroll areas the next widgets are in (name, visible rect).
    scrolls: Vec<(String, Rect)>,
    order: Vec<String>,
    names: HashMap<String, u32>,
    hits: Vec<Rect>,
    nav: Nav,
    /// The focused widget should act this frame.
    activate: bool,
    /// Drag candidates this frame: (owner, rect, priority).
    drag_claims: Vec<(DragOwner, Rect)>,
    back: bool,
    ended: bool,
    /// 0 left, 0.5 centre, 1 right: where labels sit in their row.
    pub align: f32,
    /// Text size for the next widgets, in points (starts at `theme.text_pt`).
    pub text_pt: f32,
}

impl<'a> Ui<'a> {
    pub fn new(input: UiInput<'a>, frame: &'a mut Frame, st: &'a mut UiState, font: &'a mut dyn UiFont, theme: &'a Theme) -> Ui<'a> {
        st.time += input.dt;
        let mut nav = Nav::from_keyboard(input.keyboard).or(input.nav);
        if st.editing.is_some() {
            // Typing: Space and Enter belong to the field, arrows to the caret, and Escape
            // (or a controller's B) ends the editing instead of going back.
            if nav.back {
                st.editing = None;
            }
            nav = Nav { activate: false, left: false, right: false, back: false, ..nav };
        }
        let touched = input.gestures.iter().any(|g| matches!(g, Gesture::Down { .. }));
        if touched {
            st.focus_visible = false;
            st.revealed = None;
        }
        // Move focus through last frame's order.
        let mut activate = false;
        if nav.any() {
            let first = st.focus.is_none() || !st.focus_visible;
            let pos = st.focus.as_ref().and_then(|f| st.order.iter().position(|o| o == f));
            let n = st.order.len();
            if n > 0 && (nav.next || nav.prev) {
                let i = match (pos, first) {
                    (Some(i), false) if nav.next => (i + 1) % n,
                    (Some(i), false) => (i + n - 1) % n,
                    (Some(i), true) => i,
                    (None, _) if nav.prev => n - 1,
                    (None, _) => 0,
                };
                if st.focus.as_deref() != Some(&st.order[i]) {
                    st.editing = None;
                }
                st.focus = Some(st.order[i].clone());
            } else if n > 0 && first && (nav.left || nav.right || nav.activate) && pos.is_none() {
                st.focus = Some(st.order[0].clone());
            } else {
                activate = nav.activate && pos.is_some() && !first;
            }
            st.focus_visible = st.focus.is_some();
            if first {
                // This press only shows where the focus is; it doesn't act on it unseen.
                nav = Nav { activate: false, left: false, right: false, ..nav };
            }
        }
        let theme_pt = theme.text_pt;
        let mut names = std::mem::take(&mut st.scratch_names);
        names.clear();
        let mut order = std::mem::take(&mut st.scratch_order);
        order.clear();
        let mut hits = std::mem::take(&mut st.scratch_hits);
        hits.clear();
        let mut ui = Ui {
            input,
            frame,
            st,
            font,
            theme,
            layouts: Vec::new(),
            scopes: Vec::new(),
            placed: None,
            clip: None,
            scrolls: Vec::new(),
            order,
            names,
            hits,
            nav,
            activate,
            drag_claims: Vec::new(),
            back: nav.back,
            ended: false,
            align: 0.0,
            text_pt: theme_pt,
        };
        let area = ui.area();
        ui.layouts.push(Layout { rect: area, dir: Dir::Column, cursor: area.y });
        ui.frame.layer(theme.tex, Cam::Ui);
        ui
    }

    /// Points to drawable pixels.
    pub fn pt(&self, points: f32) -> f32 {
        points * self.input.ppp
    }

    /// The screen inside the safe area and above the on-screen keyboard, in drawable pixels.
    pub fn area(&self) -> Rect {
        let s = self.input.safe;
        let kb = crate::platform::keyboard_inset().max(s.bottom);
        Rect::new(s.left, s.top, self.input.screen.x - s.left - s.right, self.input.screen.y - s.top - kb)
    }

    /// Escape, B on a controller, or the `back` navigation was pressed this frame.
    pub fn back(&self) -> bool {
        self.back
    }

    /// The frame the UI draws into, for the game's own drawing between widgets. Call
    /// `frame.layer(theme.tex, Cam::Ui)` afterwards if you changed the layer.
    pub fn frame(&mut self) -> &mut Frame {
        &mut *self.frame
    }

    // ---- names and layout ----

    /// Prefix the names of the widgets in `f` with `name` (`"settings"` makes `"settings.music"`).
    pub fn scope<R>(&mut self, name: &str, f: impl FnOnce(&mut Ui<'a>) -> R) -> R {
        self.scopes.push(name.to_string());
        let r = f(self);
        self.scopes.pop();
        r
    }

    /// Split `"Label##name"` into what is shown and the target name.
    fn name_of(&mut self, label: &str) -> (String, String) {
        let (shown, own) = match label.split_once("##") {
            Some((s, n)) => (s, Some(n)),
            None => (label, None),
        };
        let base = own.map(str::to_string).unwrap_or_else(|| slug(shown));
        let mut name = String::new();
        for s in &self.scopes {
            name.push_str(s);
            name.push('.');
        }
        name.push_str(&base);
        let n = self.names.entry(name.clone()).or_insert(0);
        *n += 1;
        if *n > 1 {
            name = format!("{name}#{n}");
        }
        (shown.to_string(), name)
    }

    /// Use `rect` for the next widget instead of the layout's next slot.
    pub fn place(&mut self, rect: Rect) -> &mut Self {
        self.placed = Some(rect);
        self
    }

    /// Leave `px` of space in the current column or row.
    pub fn space(&mut self, px: f32) {
        if let Some(l) = self.layouts.last_mut() {
            l.cursor += px;
        }
    }

    /// Where the next `h`-high widget will go, when that doesn't depend on its width (a
    /// column, nothing placed).
    fn peek_column(&self, h: f32) -> Option<Rect> {
        let l = self.layouts.last()?;
        (self.placed.is_none() && l.dir == Dir::Column).then(|| Rect::new(l.rect.x, l.cursor, l.rect.w, h))
    }

    /// Next slot of `w` x `h` (a column fills its width; a row uses `w`).
    fn alloc(&mut self, w: f32, h: f32) -> Rect {
        if let Some(r) = self.placed.take() {
            return r;
        }
        let gap = self.pt(self.theme.gap_pt);
        let l = self.layouts.last_mut().expect("layout");
        match l.dir {
            Dir::Column => {
                let r = Rect::new(l.rect.x, l.cursor, l.rect.w, h);
                l.cursor += h + gap;
                r
            }
            Dir::Row => {
                let r = Rect::new(l.cursor, l.rect.y, w.min(l.rect.right() - l.cursor).max(0.0), l.rect.h);
                l.cursor += r.w + gap;
                r
            }
            Dir::Cells(cw) => {
                let r = Rect::new(l.cursor, l.rect.y, cw, l.rect.h);
                l.cursor += cw + gap;
                r
            }
        }
    }

    fn with_layout<R>(&mut self, rect: Rect, dir: Dir, f: impl FnOnce(&mut Ui<'a>) -> R) -> (R, f32) {
        let start = match dir {
            Dir::Column => rect.y,
            _ => rect.x,
        };
        self.layouts.push(Layout { rect, dir, cursor: start });
        let r = f(self);
        let l = self.layouts.pop().expect("layout");
        let gap = self.pt(self.theme.gap_pt);
        (r, (l.cursor - start - gap).max(0.0))
    }

    /// Lay out `f`'s widgets top to bottom inside `rect` (anywhere on screen, such as a HUD
    /// corner). Returns `f`'s result.
    pub fn column<R>(&mut self, rect: Rect, f: impl FnOnce(&mut Ui<'a>) -> R) -> R {
        self.with_layout(rect, Dir::Column, f).0
    }

    /// A row the height of a widget, in the current column; `f`'s widgets go left to right
    /// at their own widths.
    pub fn row<R>(&mut self, f: impl FnOnce(&mut Ui<'a>) -> R) -> R {
        let h = self.pt(self.theme.row_pt);
        let r = self.alloc(0.0, h);
        self.with_layout(r, Dir::Row, f).0
    }

    /// A row of `n` equal cells, one per widget.
    pub fn columns<R>(&mut self, n: usize, f: impl FnOnce(&mut Ui<'a>) -> R) -> R {
        let h = self.pt(self.theme.row_pt);
        let r = self.alloc(0.0, h);
        let n = n.max(1) as f32;
        let gap = self.pt(self.theme.gap_pt);
        let cw = ((r.w - gap * (n - 1.0)) / n).max(0.0);
        self.with_layout(r, Dir::Cells(cw), f).0
    }

    // ---- drawing helpers ----

    fn layer(&mut self) {
        self.frame.layer(self.theme.tex, Cam::Ui);
    }

    fn fill(&mut self, r: Rect, color: Rgba) {
        self.layer();
        match self.theme.art.round {
            Some(s) => {
                let scale = self.pt(self.theme.radius_pt) / BAKE_R;
                self.frame.nine_slice(r.x, r.y, r.w, r.h, s.uv, s.tex_w, s.tex_h, [s.border; 4], scale, color);
            }
            None => self.frame.rect(r.x, r.y, r.w, r.h, self.theme.art.white, color),
        }
    }

    fn ring(&mut self, r: Rect, color: Rgba) {
        self.layer();
        match self.theme.art.ring {
            Some(s) => {
                let scale = self.pt(self.theme.radius_pt) / BAKE_R;
                self.frame.nine_slice(r.x, r.y, r.w, r.h, s.uv, s.tex_w, s.tex_h, [s.border; 4], scale, color);
            }
            None => {
                let t = self.pt(2.0);
                let w = self.theme.art.white;
                self.frame.rect(r.x, r.y, r.w, t, w, color);
                self.frame.rect(r.x, r.bottom() - t, r.w, t, w, color);
                self.frame.rect(r.x, r.y, t, r.h, w, color);
                self.frame.rect(r.right() - t, r.y, t, r.h, w, color);
            }
        }
    }

    fn disc(&mut self, c: V2, d: f32, color: Rgba) {
        self.layer();
        match self.theme.art.dot {
            Some(uv) => self.frame.quad(c.x, c.y, d, d, uv, color),
            None => self.frame.quad(c.x, c.y, d, d, self.theme.art.white, color),
        }
    }

    fn text_size(&mut self, s: &str) -> V2 {
        let px = self.pt(self.text_pt);
        self.font.measure(s, px)
    }

    /// Draw text inside `r` at horizontal anchor `ax` (0 left, 0.5 centre), vertically centred.
    fn text_in(&mut self, r: Rect, s: &str, ax: f32, color: Rgba) {
        if s.is_empty() {
            return;
        }
        let px = self.pt(self.text_pt);
        let size = self.font.measure(s, px);
        let x = r.x + (r.w - size.x) * ax;
        let y = r.y + (r.h - size.y) * 0.5;
        self.font.draw(self.frame, s, x, y, px, color);
        self.layer();
    }

    // ---- interaction ----

    /// The part of `r` that can be touched (inside the clip of a scroll area).
    fn visible(&self, r: Rect) -> Option<Rect> {
        match self.clip {
            Some(c) => r.intersection(c),
            None => (r.w > 0.0 && r.h > 0.0).then_some(r),
        }
    }

    fn tapped(&self, r: Option<Rect>) -> Option<V2> {
        let r = r?;
        // Holding a button before letting go still presses it.
        self.input.gestures.iter().find_map(|g| match g {
            Gesture::Tap { pos } | Gesture::LongPressEnd { pos } if r.contains(*pos) => Some(*pos),
            _ => None,
        })
    }

    /// A finger (or the mouse button) is down inside.
    fn held(&self, r: Option<Rect>) -> bool {
        r.is_some_and(|r| self.input.touches.iter().any(|(_, p)| r.contains(*p)))
    }

    fn hovered(&self, r: Option<Rect>) -> bool {
        r.is_some_and(|r| self.input.hover.is_some_and(|p| r.contains(p)))
    }

    /// Register a focusable, named widget: target, focus order, hit rect. Returns whether it
    /// has focus.
    fn widget(&mut self, name: &str, r: Rect, label: &str, role: Role, value: Option<String>, enabled: bool) -> bool {
        let vis = self.visible(r);
        if let Some(v) = vis {
            self.hits.push(v);
            let t = self.frame.target(name, v.x, v.y, v.w, v.h);
            t.label = (!label.is_empty()).then(|| label.to_string());
            t.role = role;
            t.value = value;
            t.enabled = enabled;
        }
        if enabled {
            self.order.push(name.to_string());
        }
        let focused = enabled && self.st.focus.as_deref() == Some(name);
        let editing = self.st.reveal_frames > 0 && self.st.editing.as_deref() == Some(name);
        // Scroll to the focused widget when focus arrives, not every frame after.
        let arrived = focused && self.st.focus_visible && self.st.revealed.as_deref() != Some(name);
        if arrived || editing {
            self.reveal(r);
            if arrived {
                self.st.revealed = Some(name.to_string());
            }
        }
        focused
    }

    /// Scroll the innermost scroll area so `r` is visible (focus moved to it).
    fn reveal(&mut self, r: Rect) {
        // Leave room for the focus ring.
        let r = r.inset(-self.pt(5.0));
        if let Some((name, view)) = self.scrolls.last().cloned() {
            let s = self.st.scroll.entry(name).or_default();
            if r.y < view.y {
                s.offset -= view.y - r.y;
            } else if r.bottom() > view.bottom() {
                s.offset += r.bottom() - view.bottom();
            }
        }
    }

    fn focus_ring(&mut self, r: Rect) {
        if self.st.focus_visible {
            let g = self.pt(3.0);
            let c = self.theme.focus;
            self.ring(r.inset(-g), c);
        }
    }

    // ---- widgets ----

    /// A line of text in the next row of the current layout (not focusable).
    pub fn label(&mut self, text: &str) {
        let size = self.text_size(text);
        let r = self.alloc(size.x, size.y);
        let c = self.theme.text;
        let ax = self.align;
        self.text_in(r, text, ax, c);
    }

    /// A label in the theme's dimmer colour.
    pub fn caption(&mut self, text: &str) {
        let size = self.text_size(text);
        let r = self.alloc(size.x, size.y);
        let c = self.theme.text_dim;
        let ax = self.align;
        self.text_in(r, text, ax, c);
    }

    /// A button; true the frame it is tapped or activated.
    pub fn button(&mut self, label: &str) -> bool {
        self.button_enabled(label, true)
    }

    /// A button that can be shown disabled (dimmed, not tappable, listed with `enabled: false`).
    pub fn button_enabled(&mut self, label: &str, enabled: bool) -> bool {
        let (shown, name) = self.name_of(label);
        let size = self.text_size(&shown);
        let pad = self.pt(self.theme.pad_pt);
        let h = self.pt(self.theme.row_pt);
        let r = self.alloc(size.x + pad * 2.0, h);
        let focused = self.widget(&name, r, &shown, Role::Button, None, enabled);
        let vis = self.visible(r);
        let clicked = enabled && (self.tapped(vis).is_some() || (focused && self.activate));
        let down = enabled && self.held(vis);
        let mut bg = if down { self.theme.button_down } else { self.theme.button };
        if enabled && self.hovered(vis) && !down {
            bg = bg.mul_rgb(1.15);
        }
        if !enabled {
            bg = bg.fade(0.5);
        }
        self.fill(r, bg);
        let tc = if enabled { self.theme.text } else { self.theme.text_dim };
        self.text_in(r, &shown, 0.5, tc);
        if focused {
            self.focus_ring(r);
        }
        clicked
    }

    /// A row that can be selected (lists, tabs); true when tapped.
    pub fn selectable(&mut self, label: &str, selected: bool) -> bool {
        let (shown, name) = self.name_of(label);
        self.selectable_named(shown, name, selected)
    }

    fn selectable_named(&mut self, shown: String, name: String, selected: bool) -> bool {
        let size = self.text_size(&shown);
        let pad = self.pt(self.theme.pad_pt);
        let h = self.pt(self.theme.row_pt);
        let r = self.alloc(size.x + pad * 2.0, h);
        let value = selected.then(|| "selected".to_string());
        let focused = self.widget(&name, r, &shown, Role::Button, value, true);
        let vis = self.visible(r);
        let clicked = self.tapped(vis).is_some() || (focused && self.activate);
        if selected || self.held(vis) {
            let c = if selected { self.theme.accent.fade(0.35) } else { self.theme.button_down };
            self.fill(r, c);
        }
        let c = self.theme.text;
        self.text_in(r.inset_by(pad, 0.0, pad, 0.0), &shown, 0.0, c);
        if focused {
            self.focus_ring(r);
        }
        clicked
    }

    /// An on/off switch with a label; true the frame it changes.
    pub fn toggle(&mut self, label: &str, on: &mut bool) -> bool {
        let (shown, name) = self.name_of(label);
        let size = self.text_size(&shown);
        let h = self.pt(self.theme.row_pt);
        let sw = self.pt(52.0);
        let gap = self.pt(self.theme.gap_pt);
        let r = self.alloc(size.x + gap + sw, h);
        let value = Some(if *on { "on" } else { "off" }.to_string());
        let focused = self.widget(&name, r, &shown, Role::Toggle, value, true);
        let vis = self.visible(r);
        let flip = self.tapped(vis).is_some() || (focused && (self.activate || self.nav.left || self.nav.right));
        if flip {
            *on = !*on;
        }
        let c = self.theme.text;
        self.text_in(r, &shown, 0.0, c);
        let th = self.pt(30.0);
        let track = Rect::new(r.right() - sw, r.y + (r.h - th) * 0.5, sw, th);
        let tc = if *on { self.theme.accent } else { self.theme.track };
        self.fill(track, tc);
        let d = th - self.pt(4.0);
        let cx = if *on { track.right() - th * 0.5 } else { track.x + th * 0.5 };
        self.disc(V2::new(cx, track.center().y), d, Rgba::WHITE);
        if focused {
            self.focus_ring(track);
        }
        flip
    }

    /// A horizontal slider for `value` in `range`, with a label above; true while it changes.
    pub fn slider(&mut self, label: &str, value: &mut f32, range: RangeInclusive<f32>) -> bool {
        let (shown, name) = self.name_of(label);
        let (lo, hi) = (*range.start(), *range.end());
        let span = (hi - lo).max(f32::EPSILON);
        let h = self.pt(self.theme.row_pt);
        let lh = if shown.is_empty() { 0.0 } else { self.text_size(&shown).y + self.pt(4.0) };
        let r = self.alloc(self.pt(200.0), h + lh);
        let pct = format!("{}%", (((*value - lo) / span) * 100.0).round());
        let focused = self.widget(&name, r, &shown, Role::Adjustable, Some(pct), true);
        let knob = self.pt(26.0);
        let track = Rect::new(r.x + knob * 0.5, r.y + lh, (r.w - knob).max(1.0), h);
        let old = *value;
        let vis = self.visible(r);
        if let Some(v) = vis {
            self.drag_claims.push((DragOwner::Slider(name.clone()), v));
        }
        let to_value = |x: f32| lo + ((x - track.x) / track.w).clamp(0.0, 1.0) * span;
        if let Some(p) = self.tapped(vis) {
            *value = to_value(p.x);
        }
        if self.st.drag.as_ref() == Some(&DragOwner::Slider(name.clone())) {
            for g in self.input.gestures {
                if let Gesture::Drag { pos, .. } | Gesture::DragEnd { pos, .. } = g {
                    *value = to_value(pos.x);
                }
            }
        }
        let step = span / 20.0;
        if focused {
            if self.nav.right {
                *value += step;
            }
            if self.nav.left {
                *value -= step;
            }
        }
        let adjust = take_adjust(&name);
        if adjust != 0 {
            *value += step * 2.0 * adjust as f32;
        }
        // Not `clamp`, which panics when the range is empty (a list with nothing in it).
        *value = value.max(lo).min(hi.max(lo));
        if !shown.is_empty() {
            let c = self.theme.text;
            let lr = Rect::new(r.x, r.y, r.w, lh);
            self.text_in(lr, &shown, 0.0, c);
        }
        let t = (*value - lo) / span;
        let bar = self.pt(6.0);
        let cy = track.center().y;
        let (tc, ac) = (self.theme.track, self.theme.accent);
        self.fill(Rect::new(track.x, cy - bar * 0.5, track.w, bar), tc);
        self.fill(Rect::new(track.x, cy - bar * 0.5, track.w * t, bar), ac);
        self.disc(V2::new(track.x + track.w * t, cy), knob, Rgba::WHITE);
        if focused {
            self.focus_ring(Rect::new(r.x, track.y, r.w, track.h));
        }
        *value != old
    }

    /// A one-line text field; `label` is shown when it is empty. Tapping it shows the
    /// on-screen keyboard on iOS (a Mac or iPad keyboard types into it directly); Enter or
    /// Done ends editing. `max_chars` limits the length.
    pub fn text_field(&mut self, label: &str, text: &mut String, max_chars: usize) -> FieldResult {
        let (shown, name) = self.name_of(label);
        let h = self.pt(self.theme.row_pt);
        let r = self.alloc(self.pt(200.0), h);
        let focused = self.widget(&name, r, &shown, Role::TextField, Some(text.clone()), true);
        let vis = self.visible(r);
        let mut res = FieldResult::default();
        let editing = self.st.editing.as_deref() == Some(name.as_str());
        if (self.tapped(vis).is_some() || (focused && self.activate)) && !editing {
            self.st.editing = Some(name.clone());
            self.st.focus = Some(name.clone());
            self.st.time = 0.0;
            self.st.reveal_frames = 30;
        } else if editing {
            let kb = self.input.keyboard;
            for c in kb.text.chars() {
                if text.chars().count() < max_chars && !c.is_control() {
                    text.push(c);
                    res.changed = true;
                }
            }
            for p in &kb.presses {
                match p.code {
                    KeyCode::Backspace => {
                        res.changed |= text.pop().is_some();
                    }
                    KeyCode::Enter | KeyCode::NumpadEnter => res.submitted = true,
                    KeyCode::Escape => self.st.editing = None,
                    _ => {}
                }
            }
            if res.submitted {
                self.st.editing = None;
            }
            // A tap anywhere else ends editing.
            let elsewhere = self.input.gestures.iter().any(|g| matches!(g, Gesture::Tap { pos } | Gesture::LongPressEnd { pos } if !r.contains(*pos)));
            if elsewhere {
                self.st.editing = None;
            }
        }
        let editing = self.st.editing.as_deref() == Some(name.as_str());
        let field = self.theme.field;
        self.fill(r, field);
        let pad = self.pt(self.theme.pad_pt);
        let inner = r.inset_by(pad, 0.0, pad, 0.0);
        let (s, c) = if text.is_empty() { (shown.as_str(), self.theme.text_dim) } else { (text.as_str(), self.theme.text) };
        let s = s.to_string();
        // Text longer than the field is clipped to it; while typing, it slides left so the
        // end (and the caret) stay in view.
        // A TrueType line is measured without its trailing spaces, which the caret should
        // follow: measure them against a full stop.
        let tw = if s.ends_with(' ') { self.text_size(&format!("{s}.")).x - self.text_size(".").x } else { self.text_size(&s).x };
        let shift = if editing && !text.is_empty() { (tw + self.pt(4.0) - inner.w).max(0.0) } else { 0.0 };
        let clip = match self.clip {
            Some(c) => inner.intersection(c),
            None => Some(inner),
        };
        let prev = self.frame.clip();
        if tw > inner.w {
            if let Some(cr) = clip {
                self.frame.set_clip(Some(cr.to_array()));
            }
        }
        self.text_in(Rect::new(inner.x - shift, inner.y, inner.w + shift, inner.h), &s, 0.0, c);
        if tw > inner.w {
            self.frame.set_clip(prev.map(|c| c.map(|v| v as f32)));
            self.layer();
        }
        if editing {
            let w = if text.is_empty() { 0.0 } else { tw - shift };
            let blink = (self.st.time * 2.0).fract() < 0.6;
            if blink {
                let ch = self.text_size("M").y * 1.2;
                let (white, ac) = (self.theme.art.white, self.theme.accent);
                self.layer();
                self.frame.rect(inner.x + w + self.pt(1.0), r.y + (r.h - ch) * 0.5, self.pt(2.0), ch, white, ac);
            }
            let ac = self.theme.accent;
            self.ring(r, ac);
        } else if focused {
            self.focus_ring(r);
        }
        res
    }

    /// An image from any texture, `w` x `h`, in the next slot.
    pub fn image(&mut self, tex: TexId, uv: Uv, w: f32, h: f32, color: Rgba) {
        let r = self.alloc(w, h);
        let r = r.place(w.min(r.w), h.min(r.h), self.align, 0.5);
        self.frame.layer(tex, Cam::Ui);
        self.frame.rect(r.x, r.y, r.w, r.h, uv, color);
        self.layer();
    }

    /// A panel at `rect` (the theme's rounded rectangle), its widgets laid out top to bottom
    /// inside its padding. Touches on it count as on the UI (`UiState::over`).
    pub fn panel<R>(&mut self, rect: Rect, f: impl FnOnce(&mut Ui<'a>) -> R) -> R {
        if let Some(v) = self.visible(rect) {
            self.hits.push(v);
        }
        let c = self.theme.panel;
        self.fill(rect, c);
        let pad = self.pt(self.theme.pad_pt);
        self.column(rect.inset(pad), f)
    }

    /// A vertically scrolling area in the next slot of height `h` (or `place` it): drag or
    /// use the wheel to scroll; focus moving to a widget scrolls it into view.
    pub fn scroll<R>(&mut self, name: &str, h: f32, f: impl FnOnce(&mut Ui<'a>) -> R) -> R {
        let (_, name) = self.name_of(&format!("##{name}"));
        let r = self.alloc(0.0, h.max(0.0));
        let vis = self.visible(r);
        if let Some(v) = vis {
            self.hits.push(v);
            self.drag_claims.push((DragOwner::Scroll(name.clone()), v));
        }
        let dt = self.input.dt.max(1e-4);
        let mut s = self.st.scroll.get(&name).copied().unwrap_or_default();
        if self.st.drag.as_ref() == Some(&DragOwner::Scroll(name.clone())) {
            let moved: Vec<f32> = self.input.gestures.iter().filter_map(|g| if let Gesture::Drag { delta, .. } = g { Some(delta.y) } else { None }).collect();
            if moved.is_empty() {
                // Resting before letting go doesn't fling. A frame or two without movement is
                // only the touch screen and the display out of step.
                s.still += dt;
                if s.still > 0.05 {
                    s.vel = 0.0;
                }
            } else {
                let dy: f32 = moved.iter().sum();
                s.offset -= dy;
                s.vel = -dy / dt;
                s.still = 0.0;
            }
        } else if s.vel.abs() > 1.0 {
            s.offset += s.vel * dt;
            s.vel *= (-5.0 * dt).exp();
        } else {
            s.vel = 0.0;
        }
        if self.hovered(vis) {
            s.offset -= self.input.mouse.wheel.y;
        }
        let max = (s.content - r.h).max(0.0);
        s.offset = s.offset.clamp(0.0, max);
        if s.offset <= 0.0 || s.offset >= max {
            s.vel = 0.0;
        }
        // Children may move the offset to reveal focus (`reveal`).
        self.st.scroll.insert(name.clone(), s);
        // Children: clipped, shifted by the offset.
        let prev_clip = self.clip;
        let clip = match prev_clip {
            Some(c) => r.intersection(c).unwrap_or(Rect::new(r.x, r.y, 0.0, 0.0)),
            None => r,
        };
        self.clip = Some(clip);
        let prev_frame_clip = self.frame.clip();
        self.frame.set_clip(Some(clip.to_array()));
        self.scrolls.push((name.clone(), clip));
        // Room for the scroll bar when the content overflows.
        let bar = if s.content > r.h { self.pt(10.0) } else { 0.0 };
        let inner = Rect::new(r.x, r.y - s.offset, (r.w - bar).max(0.0), f32::MAX / 4.0);
        let (out, content) = self.with_layout(inner, Dir::Column, f);
        self.scrolls.pop();
        self.frame.set_clip(prev_frame_clip.map(|c| c.map(|v| v as f32)));
        self.clip = prev_clip;
        // Focus may have moved the offset while laying out.
        let after = self.st.scroll.get(&name).map_or(s.offset, |x| x.offset);
        if after != s.offset {
            s.offset = after.clamp(0.0, (content - r.h).max(0.0));
            s.vel = 0.0;
        }
        s.content = content;
        if content > r.h {
            // Scroll bar.
            let bw = self.pt(3.0);
            let bh = (r.h * r.h / content).max(self.pt(24.0));
            let by = r.y + (r.h - bh) * (s.offset / (content - r.h)).clamp(0.0, 1.0);
            let c = self.theme.text_dim.fade(0.6);
            let white = self.theme.art.white;
            self.layer();
            self.frame.rect(r.right() - bw - self.pt(2.0), by, bw, bh, white, c);
        }
        self.st.scroll.insert(name, s);
        out
    }

    /// A scrolling list of `items` of height `h`; `selected` follows taps. True when the
    /// selection changes.
    pub fn list<S: AsRef<str>>(&mut self, name: &str, h: f32, items: &[S], selected: &mut Option<usize>) -> bool {
        let mut changed = false;
        let n = name.to_string();
        self.scroll(name, h, |ui| {
            ui.scope(&n, |ui| {
                let row = ui.pt(ui.theme.row_pt);
                for (i, it) in items.iter().enumerate() {
                    // The item is shown as it is, `##` and all.
                    let shown = it.as_ref().to_string();
                    let (_, name) = ui.name_of(&format!("##{i}"));
                    // Rows scrolled out of view take their space and their place in the
                    // focus order, but aren't measured or drawn.
                    if let Some(r) = ui.peek_column(row) {
                        if ui.visible(r).is_none() && ui.st.focus.as_deref() != Some(name.as_str()) {
                            ui.alloc(0.0, row);
                            ui.order.push(name);
                            continue;
                        }
                    }
                    if ui.selectable_named(shown, name, *selected == Some(i)) && *selected != Some(i) {
                        *selected = Some(i);
                        changed = true;
                    }
                }
            })
        });
        changed
    }

    /// Finish the frame's UI (dropping the `Ui` does the same).
    pub fn end(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        if self.ended {
            return;
        }
        self.ended = true;
        // A drag starting this frame belongs to the innermost widget under it (sliders
        // before the scroll area they sit in).
        for g in self.input.gestures {
            match g {
                Gesture::DragStart { start, .. } => {
                    let owner = self.drag_claims.iter().rev().find(|(o, r)| matches!(o, DragOwner::Slider(_)) && r.contains(*start)).or_else(|| self.drag_claims.iter().rev().find(|(_, r)| r.contains(*start)));
                    self.st.drag = Some(owner.map_or(DragOwner::Nothing, |o| o.0.clone()));
                }
                Gesture::DragEnd { .. } | Gesture::Cancel | Gesture::Pinch { .. } => self.st.drag = None,
                _ => {}
            }
        }
        if self.input.gestures.iter().any(|g| matches!(g, Gesture::Tap { .. } | Gesture::LongPressEnd { .. })) && self.st.editing.as_ref().is_some_and(|e| !self.order.contains(e)) {
            self.st.editing = None;
        }
        // The field being edited is no longer drawn (the screen changed): stop editing.
        if self.st.editing.as_ref().is_some_and(|e| !self.order.contains(e)) {
            self.st.editing_missing += 1;
            if self.st.editing_missing >= 2 {
                self.st.editing = None;
            }
        } else {
            self.st.editing_missing = 0;
        }
        if let Some(f) = &self.st.focus {
            if !self.order.contains(f) && !self.st.order.contains(f) {
                // The focused widget is gone for two frames: drop focus.
                self.st.focus = None;
            }
        }
        self.st.reveal_frames = self.st.reveal_frames.saturating_sub(1);
        std::mem::swap(&mut self.st.order, &mut self.order);
        self.st.scratch_order = std::mem::take(&mut self.order);
        std::mem::swap(&mut self.st.hits, &mut self.hits);
        self.st.scratch_hits = std::mem::take(&mut self.hits);
        self.st.scratch_names = std::mem::take(&mut self.names);
        let want = self.st.editing.is_some();
        {
            use std::sync::atomic::Ordering::Relaxed;
            UI_FRAME.store(crate::log::frame(), Relaxed);
            let up = UI_KEYBOARD.load(Relaxed);
            if want && (!self.st.keyboard_shown || !up) {
                UI_KEYBOARD.store(true, Relaxed);
                crate::platform::set_text_input(true);
            } else if !want && self.st.keyboard_shown && up {
                UI_KEYBOARD.store(false, Relaxed);
                crate::platform::set_text_input(false);
            }
            self.st.keyboard_shown = want;
        }
        self.frame.set_clip(None);
    }
}

impl Drop for Ui<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

/// `"Sound FX"` -> `"sound_fx"`.
fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.trim().chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if (c == ' ' || c == '_' || c == '-' || c == '.') && !out.ends_with('_') {
            out.push('_');
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("item");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Insets;

    /// Monospace test font: 10 px per character, `px` high.
    struct Mono;
    impl UiFont for Mono {
        fn measure(&mut self, s: &str, px: f32) -> V2 {
            V2::new(s.chars().count() as f32 * 10.0, px)
        }
        fn draw(&mut self, frame: &mut Frame, s: &str, x: f32, y: f32, px: f32, _c: Rgba) {
            frame.note_text(s, x, y, s.chars().count() as f32 * 10.0, px);
        }
    }

    fn input<'a>(gestures: &'a [Gesture], kb: &'a Keyboard) -> UiInput<'a> {
        UiInput {
            screen: V2::new(800.0, 600.0),
            ppp: 1.0,
            safe: Insets { left: 40.0, top: 0.0, right: 0.0, bottom: 20.0 },
            dt: 1.0 / 60.0,
            gestures,
            keyboard: kb,
            mouse: Mouse::default(),
            hover: None,
            touches: &[],
            nav: Nav::default(),
        }
    }

    fn theme() -> Theme {
        Theme::new(TexId(1), ThemeArt::flat(Uv::FULL))
    }

    /// Run a frame of a small menu; returns (play clicked, frame).
    fn menu(st: &mut UiState, g: &[Gesture], kb: &Keyboard, music: &mut bool, vol: &mut f32, name: &mut String) -> (bool, Frame) {
        let mut frame = Frame::default();
        let th = theme();
        let mut font = Mono;
        let mut ui = Ui::new(input(g, kb), &mut frame, st, &mut font, &th);
        let mut play = false;
        ui.scope("menu", |ui| {
            ui.label("Title");
            play = ui.button("Play");
            ui.toggle("Music", music);
            ui.slider("Volume", vol, 0.0..=1.0);
            ui.text_field("Name", name, 12);
            ui.button_enabled("Locked##lock", false);
        });
        ui.end();
        (play, frame)
    }

    #[test]
    fn widgets_are_named_targets_in_the_safe_area() {
        let mut st = UiState::default();
        let kb = Keyboard::default();
        let (mut m, mut v, mut n) = (false, 0.5, String::new());
        let (_, f) = menu(&mut st, &[], &kb, &mut m, &mut v, &mut n);
        let names: Vec<_> = f.targets.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["menu.play", "menu.music", "menu.volume", "menu.name", "menu.lock"]);
        let play = f.find_target("menu.play").unwrap();
        assert_eq!(play.rect[0], 40.0, "column starts at the left safe inset");
        assert_eq!(play.role, Role::Button);
        assert_eq!(play.label.as_deref(), Some("Play"));
        assert_eq!(f.find_target("menu.music").unwrap().value.as_deref(), Some("off"));
        assert!(!f.find_target("menu.lock").unwrap().enabled);
        assert!(st.over(V2::new(50.0, play.rect[1] + 5.0)));
        assert!(!st.over(V2::new(5.0, 590.0)));
        // Disabled widgets are not in the focus order.
        assert_eq!(st.order, ["menu.play", "menu.music", "menu.volume", "menu.name"]);
    }

    #[test]
    fn taps_click_toggle_and_slide() {
        let mut st = UiState::default();
        let kb = Keyboard::default();
        let (mut m, mut v, mut n) = (false, 0.5, String::new());
        let (_, f) = menu(&mut st, &[], &kb, &mut m, &mut v, &mut n);
        let at = |name: &str| {
            let c = f.find_target(name).unwrap().center();
            V2::new(c[0], c[1])
        };
        let tap = |p: V2| [Gesture::Tap { pos: p }];
        let (clicked, _) = menu(&mut st, &tap(at("menu.play")), &kb, &mut m, &mut v, &mut n);
        assert!(clicked);
        menu(&mut st, &tap(at("menu.music")), &kb, &mut m, &mut v, &mut n);
        assert!(m);
        // Disabled: no click.
        let lock = at("menu.lock");
        let (clicked, _) = menu(&mut st, &tap(lock), &kb, &mut m, &mut v, &mut n);
        assert!(!clicked);
        // Slider: tap near the right end, then drag to the left end.
        let t = f.find_target("menu.volume").unwrap().rect;
        let right = V2::new(t[0] + t[2] - 2.0, t[1] + t[3] - 5.0);
        menu(&mut st, &tap(right), &kb, &mut m, &mut v, &mut n);
        assert!(v > 0.95, "{v}");
        let start = [Gesture::DragStart { start: right, pos: right, long: false }];
        menu(&mut st, &start, &kb, &mut m, &mut v, &mut n);
        let left = V2::new(t[0], right.y);
        menu(&mut st, &[Gesture::Drag { pos: left, delta: left - right, long: false }, Gesture::DragEnd { pos: left, long: false }], &kb, &mut m, &mut v, &mut n);
        assert!(v < 0.05, "{v}");
        assert_eq!(st.drag, None);
    }

    #[test]
    fn keyboard_moves_focus_and_activates() {
        let mut st = UiState::default();
        let none = Keyboard::default();
        let (mut m, mut v, mut n) = (false, 0.5, String::new());
        menu(&mut st, &[], &none, &mut m, &mut v, &mut n);
        let mut down = Keyboard::default();
        down.key(KeyCode::Down, true, false);
        menu(&mut st, &[], &down, &mut m, &mut v, &mut n);
        assert_eq!(st.focused(), Some("menu.play"), "first press focuses the first widget");
        let mut enter = Keyboard::default();
        enter.key(KeyCode::Enter, true, false);
        let (clicked, _) = menu(&mut st, &[], &enter, &mut m, &mut v, &mut n);
        assert!(clicked);
        menu(&mut st, &[], &down, &mut m, &mut v, &mut n);
        assert_eq!(st.focused(), Some("menu.music"));
        let mut right = Keyboard::default();
        right.key(KeyCode::Right, true, false);
        menu(&mut st, &[], &right, &mut m, &mut v, &mut n);
        assert!(m, "left/right flips a focused toggle");
        menu(&mut st, &[], &down, &mut m, &mut v, &mut n);
        menu(&mut st, &[], &right, &mut m, &mut v, &mut n);
        assert!((v - 0.55).abs() < 1e-4, "{v}");
        // Up from the first wraps to the last enabled widget.
        let mut up = Keyboard::default();
        up.key(KeyCode::Up, true, false);
        st.set_focus(Some("menu.play"));
        menu(&mut st, &[], &up, &mut m, &mut v, &mut n);
        assert_eq!(st.focused(), Some("menu.name"));
    }

    #[test]
    fn text_field_types_and_submits() {
        let mut st = UiState::default();
        let kb = Keyboard::default();
        let (mut m, mut v, mut n) = (false, 0.5, String::new());
        let (_, f) = menu(&mut st, &[], &kb, &mut m, &mut v, &mut n);
        let c = f.find_target("menu.name").unwrap().center();
        menu(&mut st, &[Gesture::Tap { pos: V2::new(c[0], c[1]) }], &kb, &mut m, &mut v, &mut n);
        assert_eq!(st.editing(), Some("menu.name"));
        let mut typing = Keyboard::default();
        typing.text.push_str("Mark B");
        menu(&mut st, &[], &typing, &mut m, &mut v, &mut n);
        let mut bs = Keyboard::default();
        bs.key(KeyCode::Backspace, true, false);
        bs.key(KeyCode::Space, true, false);
        menu(&mut st, &[], &bs, &mut m, &mut v, &mut n);
        assert_eq!(n, "Mark ");
        assert!(!m, "Space while typing doesn't activate");
        let mut long = Keyboard::default();
        long.text.push_str("abcdefghijklmnop");
        menu(&mut st, &[], &long, &mut m, &mut v, &mut n);
        assert_eq!(n.chars().count(), 12);
        let mut enter = Keyboard::default();
        enter.key(KeyCode::Enter, true, false);
        menu(&mut st, &[], &enter, &mut m, &mut v, &mut n);
        assert_eq!(st.editing(), None);
    }

    #[test]
    fn scroll_list_clips_targets_and_follows_drags() {
        let items: Vec<String> = (0..30).map(|i| format!("Item {i}")).collect();
        let mut st = UiState::default();
        let kb = Keyboard::default();
        let mut sel = None;
        let run = |st: &mut UiState, g: &[Gesture], sel: &mut Option<usize>| {
            let mut frame = Frame::default();
            let th = theme();
            let mut font = Mono;
            let mut ui = Ui::new(input(g, &kb), &mut frame, st, &mut font, &th);
            let changed = ui.list("saves", 200.0, &items, sel);
            drop(ui);
            (changed, frame)
        };
        let (_, f) = run(&mut st, &[], &mut sel);
        // 44 px rows with 8 px gaps in 200 px: four rows are (at least partly) visible.
        assert_eq!(f.targets.len(), 4);
        assert_eq!(f.targets[0].name, "saves.0");
        assert!(f.targets.iter().all(|t| t.rect[1] + t.rect[3] <= 200.0));
        assert_eq!(f.batches.last().unwrap().clip, None, "clip ends with the list");
        let c = f.find_target("saves.2").unwrap().center();
        let (changed, _) = run(&mut st, &[Gesture::Tap { pos: V2::new(c[0], c[1]) }], &mut sel);
        assert!(changed && sel == Some(2));
        // Drag up by 300 px: rows from about the sixth on show.
        let p = V2::new(100.0, 150.0);
        run(&mut st, &[Gesture::DragStart { start: p, pos: p, long: false }], &mut sel);
        let q = p - V2::new(0.0, 300.0);
        let (_, f) = run(&mut st, &[Gesture::Drag { pos: q, delta: q - p, long: false }, Gesture::DragEnd { pos: q, long: false }], &mut sel);
        assert_eq!(f.targets[0].name, "saves.5");
        // The fling carries on after the finger lifts.
        let (_, f) = run(&mut st, &[], &mut sel);
        assert!(f.targets[0].name != "saves.5");
        // Content is 30 rows; offset clamps at the end.
        for _ in 0..5 {
            let q = p - V2::new(0.0, 900.0);
            run(&mut st, &[Gesture::DragStart { start: p, pos: p, long: false }], &mut sel);
            run(&mut st, &[Gesture::Drag { pos: q, delta: q - p, long: false }, Gesture::DragEnd { pos: q, long: false }], &mut sel);
        }
        let (_, f) = run(&mut st, &[], &mut sel);
        assert_eq!(f.targets.last().unwrap().name, "saves.29");
    }

    #[test]
    fn a_resting_finger_does_not_fling() {
        let items: Vec<String> = (0..30).map(|i| format!("Base ##{i}")).collect();
        let mut st = UiState::default();
        let kb = Keyboard::default();
        let mut sel = None;
        let mut run = |st: &mut UiState, g: &[Gesture]| {
            let mut frame = Frame::default();
            let th = theme();
            let mut font = Mono;
            let mut ui = Ui::new(input(g, &kb), &mut frame, st, &mut font, &th);
            ui.list("saves", 200.0, &items, &mut sel);
            drop(ui);
            frame
        };
        let f = run(&mut st, &[]);
        assert_eq!(f.targets[3].label.as_deref(), Some("Base ##3"), "an item is text, not a label with a name");
        let p = V2::new(100.0, 150.0);
        run(&mut st, &[Gesture::DragStart { start: p, pos: p, long: false }]);
        // Two moves in one frame count together.
        let d = V2::new(0.0, -30.0);
        run(&mut st, &[Gesture::Drag { pos: p + d, delta: d, long: false }, Gesture::Drag { pos: p + d * 2.0, delta: d, long: false }]);
        assert!((st.scroll["saves"].vel - 3600.0).abs() < 1.0, "{}", st.scroll["saves"].vel);
        run(&mut st, &[]);
        assert!(st.scroll["saves"].vel > 0.0, "one frame without a move isn't a stop");
        for _ in 0..5 {
            run(&mut st, &[]);
        }
        let at = st.scroll["saves"].offset;
        run(&mut st, &[Gesture::DragEnd { pos: p + d * 2.0, long: false }]);
        run(&mut st, &[]);
        assert_eq!(st.scroll["saves"].offset, at);
    }

    #[test]
    fn long_presses_press_and_hidden_focus_only_shows() {
        let mut st = UiState::default();
        let kb = Keyboard::default();
        let (mut music, mut vol, mut name) = (true, 0.5, String::new());
        let (_, f) = menu(&mut st, &[], &kb, &mut music, &mut vol, &mut name);
        let at = |n: &str| {
            let [x, y] = f.find_target(n).unwrap().center();
            V2::new(x, y)
        };
        let (play, _) = menu(&mut st, &[Gesture::LongPressEnd { pos: at("menu.play") }], &kb, &mut music, &mut vol, &mut name);
        assert!(play, "held a moment, then let go");
        // The focus was left on the toggle, unseen since the last touch.
        st.focus = Some("menu.music".into());
        st.focus_visible = false;
        let mut right = Keyboard::default();
        right.key(KeyCode::Right, true, false);
        menu(&mut st, &[], &right, &mut music, &mut vol, &mut name);
        assert!(music && st.focus_visible, "the first press shows the focus");
        menu(&mut st, &[], &right, &mut music, &mut vol, &mut name);
        assert!(!music, "the second acts");
        // A field that was typed in doesn't start again on a hidden Enter.
        st.focus = Some("menu.name".into());
        st.focus_visible = false;
        let mut enter = Keyboard::default();
        enter.key(KeyCode::Enter, true, false);
        menu(&mut st, &[], &enter, &mut music, &mut vol, &mut name);
        assert!(st.editing.is_none());
        // An empty range doesn't panic.
        let mut frame = Frame::default();
        let (th, mut font, mut v) = (theme(), Mono, 3.0);
        let mut ui = Ui::new(input(&[], &kb), &mut frame, &mut st, &mut font, &th);
        ui.slider("Slot", &mut v, 0.0..=-1.0);
        assert_eq!(v, 0.0);
    }

    #[test]
    fn rows_columns_and_names() {
        let mut st = UiState::default();
        let kb = Keyboard::default();
        let mut frame = Frame::default();
        let th = theme();
        let mut font = Mono;
        let mut ui = Ui::new(input(&[], &kb), &mut frame, &mut st, &mut font, &th);
        ui.columns(3, |ui| {
            ui.button("A");
            ui.button("B");
            ui.button("C##third");
        });
        ui.row(|ui| {
            ui.button("Sound FX");
            ui.button("Sound FX");
        });
        drop(ui);
        let t: Vec<_> = frame.targets.iter().map(|t| (t.name.as_str(), t.rect[0], t.rect[2])).collect();
        // 760 px wide minus two 8 px gaps, in thirds.
        assert_eq!(t[0], ("a", 40.0, 248.0));
        assert_eq!(t[1], ("b", 296.0, 248.0));
        assert_eq!(t[2].0, "third");
        assert_eq!((t[3].0, t[3].2), ("sound_fx", 80.0 + 28.0));
        assert_eq!(t[4].0, "sound_fx#2");
        assert_eq!(slug("  Hello, World! "), "hello_world");
    }

    #[test]
    fn escape_while_typing_ends_editing_without_going_back() {
        let mut st = UiState::default();
        let (mut m, mut v, mut n) = (false, 0.5, String::new());
        let kb = Keyboard::default();
        let (_, f) = menu(&mut st, &[], &kb, &mut m, &mut v, &mut n);
        let c = f.find_target("menu.name").unwrap().center();
        menu(&mut st, &[Gesture::Tap { pos: V2::new(c[0], c[1]) }], &kb, &mut m, &mut v, &mut n);
        assert_eq!(st.editing(), Some("menu.name"));
        let mut esc = Keyboard::default();
        esc.key(KeyCode::Escape, true, false);
        let mut frame = Frame::default();
        let th = theme();
        let mut font = Mono;
        let ui = Ui::new(input(&[], &esc), &mut frame, &mut st, &mut font, &th);
        assert!(!ui.back(), "Escape belonged to the field");
        drop(ui);
        assert_eq!(st.editing(), None);
        // The next Escape goes back.
        let mut frame = Frame::default();
        let ui = Ui::new(input(&[], &esc), &mut frame, &mut st, &mut font, &th);
        assert!(ui.back());
    }

    #[test]
    fn lists_draw_only_visible_rows_and_the_wheel_leaves_focus() {
        let items: Vec<String> = (0..500).map(|i| format!("Save {i}")).collect();
        let mut st = UiState::default();
        let mut sel = None;
        let run = |st: &mut UiState, kb: &Keyboard, mouse: Mouse, sel: &mut Option<usize>| {
            let mut frame = Frame::default();
            frame.record_text = true;
            let th = theme();
            let mut font = Mono;
            let mut inp = input(&[], kb);
            inp.mouse = mouse;
            inp.hover = Some(V2::new(100.0, 100.0));
            let mut ui = Ui::new(inp, &mut frame, st, &mut font, &th);
            ui.list("saves", 300.0, &items, sel);
            ui.end();
            frame
        };
        let kb = Keyboard::default();
        let f = run(&mut st, &kb, Mouse::default(), &mut sel);
        assert!(f.texts.len() < 12, "only the rows in view are drawn: {}", f.texts.len());
        assert_eq!(st.order.len(), 500, "every row can still take focus");
        // Focus the first row with a key, then wheel down: the list moves away from it.
        let mut down = Keyboard::default();
        down.key(KeyCode::Down, true, false);
        run(&mut st, &down, Mouse::default(), &mut sel);
        assert_eq!(st.focused(), Some("saves.0"));
        let before = st.scroll.get("saves").map_or(0.0, |s| s.offset);
        for _ in 0..5 {
            let m = Mouse { wheel: V2::new(0.0, -120.0), ..Mouse::default() };
            run(&mut st, &kb, m, &mut sel);
        }
        let after = st.scroll.get("saves").map_or(0.0, |s| s.offset);
        assert!(after > before + 100.0, "the wheel scrolled: {before} -> {after}");
    }
}
