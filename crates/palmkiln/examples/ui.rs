//! The UI widgets: a settings panel (toggles, a slider, a text field, a row of choices, a
//! button that is disabled until a name is typed) and a scrolling list of saves, laid out
//! in the safe area, translated from string tables (`PK_LANG=fr` for French), driven by
//! touch, arrow keys and Tab, or an input script by target name.
//!
//! `cargo run --release -p palmkiln --example ui`
//! `EXAMPLE=ui FEATURES= scripts/ios_sim.sh "iPhone 17"`

use palmkiln::camera::ui_uniform;
use palmkiln::font::Font;
use palmkiln::i18n::{self, Strings};
use palmkiln::image::{Image, ShelfPacker};
use palmkiln::ui::{ThemeArt, UiFont};
use palmkiln::{platform, tr, tr_n, Config, Ctx, Filter, Frame, Game, Rect, Theme, Ui, UiInput, UiState};

const EN: &str = r#"{
  "settings": { "title": "Settings", "music": "Music", "haptics": "Haptics", "volume": "Volume",
                "name": "Your name", "easy": "Easy", "normal": "Normal", "hard": "Hard", "play": "Play" },
  "saves": { "title": "Saved games", "slot": "Colony {n}" },
  "played": { "one": "Played {n} time", "other": "Played {n} times" }
}"#;

const FR: &str = r#"{
  "settings": { "title": "Options", "music": "Musique", "haptics": "Vibrations", "volume": "Volume",
                "name": "Votre nom", "easy": "Facile", "normal": "Normal", "hard": "Dur", "play": "Jouer" },
  "saves": { "title": "Parties", "slot": "Colonie {n}" },
  "played": { "one": "{n} partie jouee", "other": "{n} parties jouees" }
}"#;

struct Demo {
    theme: Option<Theme>,
    font: Option<Font>,
    ui: UiState,
    music: bool,
    haptics: bool,
    volume: f32,
    name: String,
    difficulty: usize,
    saves: Vec<String>,
    selected: Option<usize>,
    plays: i64,
}

impl Game for Demo {
    fn init(&mut self, ctx: &mut Ctx) {
        let langs = [("en", EN), ("fr", FR)];
        i18n::install(Strings::pick(&langs, &platform::preferred_languages()).expect("string tables"));
        // Tilt is reported in `inspect` (none on the Mac or in the simulator unless a script tilts).
        palmkiln::motion::set_enabled(true);
        let mut img = Image::new(256, 256);
        let mut packer = ShelfPacker::new(256, 256);
        let art = ThemeArt::bake(&mut img, &mut packer);
        self.font = Some(Font::bake(&mut img, &mut packer));
        let tex = ctx.gfx.create_texture(256, 256, &img.data, Filter::Linear);
        self.theme = Some(Theme::new(tex, art));
        self.saves = (1..=24).map(|n| i18n::format(&tr("saves.slot"), &[("n", &n.to_string())])).collect();
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        frame.clear = [0.05, 0.06, 0.09, 1.0];
        frame.ui = ui_uniform(ctx.screen);
        let (Some(theme), Some(font)) = (self.theme.as_ref(), self.font.as_mut()) else { return };
        let font: &mut dyn UiFont = font;
        let mut ui = Ui::new(UiInput::of(ctx), frame, &mut self.ui, font, theme);
        let area = ui.area().inset(ui.pt(16.0));
        let (left, right) = area.cut_left(area.w * 0.55);
        let gap = ui.pt(16.0);
        let right = Rect::new(right.x + gap, right.y, right.w - gap, right.h);

        let mut play = false;
        ui.scope("settings", |ui| {
            ui.panel(left, |ui| {
                ui.text_pt = 24.0;
                ui.label(&tr("settings.title"));
                ui.text_pt = 17.0;
                // Title, gaps and the Play button stay put; the options scroll if the
                // screen is short (iPhone landscape).
                let h = left.h - ui.pt(14.0 * 2.0 + 25.0 + 8.0 * 3.0 + 44.0);
                ui.scroll("options", h, |ui| {
                ui.toggle(&format!("{}##music", tr("settings.music")), &mut self.music);
                ui.toggle(&format!("{}##haptics", tr("settings.haptics")), &mut self.haptics);
                ui.slider(&format!("{}##volume", tr("settings.volume")), &mut self.volume, 0.0..=1.0);
                ui.text_field(&format!("{}##name", tr("settings.name")), &mut self.name, 16);
                ui.columns(3, |ui| {
                    for (i, key) in ["easy", "normal", "hard"].iter().enumerate() {
                        if ui.selectable(&format!("{}##{key}", tr(&format!("settings.{key}"))), self.difficulty == i) {
                            self.difficulty = i;
                        }
                    }
                });
                });
                play = ui.button_enabled(&format!("{}##play", tr("settings.play")), !self.name.trim().is_empty());
            });
        });
        if play {
            self.plays += 1;
        }
        let list_h = right.h - ui.pt(14.0 * 2.0 + 24.0 + 8.0 + 17.0 + 8.0);
        ui.panel(right, |ui| {
            ui.text_pt = 24.0;
            ui.label(&tr("saves.title"));
            ui.text_pt = 17.0;
            ui.list("saves", list_h, &self.saves, &mut self.selected);
            ui.caption(&tr_n("played", self.plays));
        });
        let back = ui.back();
        drop(ui);
        if back {
            self.ui.stop_editing();
        }
    }

    fn inspect(&self) -> Option<String> {
        // ObjWriter escapes whatever the player typed.
        let mut s = String::new();
        let mut w = palmkiln::json::ObjWriter::new(&mut s);
        w.bool("music", self.music).bool("haptics", self.haptics).num("volume", (self.volume as f64 * 100.0).round() / 100.0).str("name", &self.name);
        w.num("difficulty", self.difficulty as f64).num("selected", self.selected.map_or(-1.0, |s| s as f64)).num("plays", self.plays as f64);
        w.str("focus", self.ui.focused().unwrap_or("")).num("pads", palmkiln::pads().iter().count() as f64);
        w.raw("tilt", &palmkiln::motion::motion().map_or("null".to_string(), |m| format!("[{:.2},{:.2}]", m.tilt.x, m.tilt.y)));
        w.end();
        Some(s)
    }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "PalmkilnUi", env_prefix: "PK" });
    palmkiln::run(
        "Palmkiln UI",
        Demo { theme: None, font: None, ui: UiState::default(), music: true, haptics: false, volume: 0.7, name: String::new(), difficulty: 1, saves: Vec::new(), selected: None, plays: 0 },
    );
}

palmkiln::android_main!(main);
