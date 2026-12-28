//! The iOS services on one screen of buttons: share sheet, clipboard, a local
//! notification, a haptic pattern, a purchase and restore (the stand-in store unless
//! `PK_STORE` is unset on a device), an HTTP request, and the accessibility settings.
//! Each button is a named target, so an input script can press it.
//!
//! `cargo run --release -p palmkiln --example services`
//! `PK_STORE=fake EXAMPLE=services FEATURES= scripts/ios_sim.sh "iPhone 17"`

use palmkiln::camera::ui_uniform;
use palmkiln::font::Font;
use palmkiln::haptics::{self, Pattern};
use palmkiln::http::{self, Request};
use palmkiln::image::{Image, ShelfPacker};
use palmkiln::store::{self, StoreEvent};
use palmkiln::ui::{ThemeArt, UiFont};
use palmkiln::{notify, platform, Config, Ctx, Filter, Frame, Game, Theme, Ui, UiInput, UiState};

const FULL: &str = "com.palmkiln.services.full";
const COINS: &str = "com.palmkiln.services.coins";

struct Demo {
    theme: Option<Theme>,
    font: Option<Font>,
    ui: UiState,
    log: Vec<String>,
    coins: u32,
    request: Option<Request>,
}

impl Demo {
    fn note(&mut self, s: impl Into<String>) {
        let s = s.into();
        println!("[services] {s}");
        self.log.push(s);
        if self.log.len() > 6 {
            self.log.remove(0);
        }
    }
}

impl Game for Demo {
    fn init(&mut self, ctx: &mut Ctx) {
        let mut img = Image::new(256, 256);
        let mut packer = ShelfPacker::new(256, 256);
        let art = ThemeArt::bake(&mut img, &mut packer);
        self.font = Some(Font::bake(&mut img, &mut packer));
        self.theme = Some(Theme::new(ctx.gfx.create_texture(256, 256, &img.data, Filter::Linear), art));
        store::start(&[FULL], &[COINS]);
        // MetricKit crash and hang reports, saved in the save folder (iOS; delivered daily).
        platform::start_diagnostics();
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        for e in store::poll() {
            match &e {
                StoreEvent::Purchased(id) if id == COINS => {
                    // Save the coins first in a real game; then StoreKit can forget the purchase.
                    self.coins += 100;
                    store::finish(id);
                }
                _ => {}
            }
            self.note(format!("store {e:?}"));
        }
        if let Some(r) = self.request {
            if let Some(res) = http::poll(r) {
                self.request = None;
                let msg = match res {
                    Ok(r) => format!("http {} {} bytes", r.status, r.body.len()),
                    Err(e) => format!("http error {e}"),
                };
                self.note(msg);
            }
        }
        frame.clear = [0.05, 0.06, 0.09, 1.0];
        frame.ui = ui_uniform(ctx.screen);
        let (Some(theme), Some(font)) = (self.theme.as_ref(), self.font.as_mut()) else { return };
        let font: &mut dyn UiFont = font;
        let a11y = platform::accessibility();
        let mut ui = Ui::new(UiInput::of(ctx), frame, &mut self.ui, font, theme);
        let area = ui.area().inset(ui.pt(12.0));
        let mut pressed = Vec::new();
        ui.panel(area, |ui| {
            ui.columns(4, |ui| {
                for name in ["Share", "Copy", "Notify", "Haptic"] {
                    if ui.button(name) {
                        pressed.push(name);
                    }
                }
            });
            ui.columns(4, |ui| {
                for name in ["Buy full", "Buy coins", "Restore", "HTTP"] {
                    if ui.button(name) {
                        pressed.push(name);
                    }
                }
            });
            ui.caption(&format!("full {}  coins {}  motion {}  text x{:.2}  reports {}", if store::owned(FULL) { "yes" } else { "no" }, self.coins, if a11y.reduce_motion { "reduced" } else { "on" }, a11y.text_scale, platform::diagnostics().len()));
        });
        let log_top = area.y + ui.pt(14.0 * 2.0 + 44.0 * 2.0 + 8.0 * 2.0 + 24.0);
        let log: Vec<String> = self.log.clone();
        ui.column(palmkiln::Rect::new(area.x + ui.pt(14.0), log_top, area.w, area.h), |ui| {
            for l in &log {
                ui.caption(l);
            }
        });
        drop(ui);
        for p in pressed {
            match p {
                "Share" => platform::share("I held the wall for 12 nights in Palmkiln.", Some(&tiny_png())),
                "Copy" => {
                    platform::set_clipboard("palmkiln");
                    let back = platform::clipboard();
                    self.note(format!("clipboard {back:?}"));
                }
                "Notify" => {
                    notify::request_permission();
                    notify::schedule("demo", "Palmkiln", "Your colony needs you.", 5.0);
                    self.note(format!("notify pending {}", notify::pending().len()));
                }
                "Haptic" => {
                    haptics::play(&Pattern::explosion());
                    self.note(format!("haptics supported {}", haptics::supported()));
                }
                "Buy full" => store::buy(FULL),
                "Buy coins" => store::buy(COINS),
                "Restore" => store::restore(),
                "HTTP" => self.request = Some(http::get("https://www.apple.com/library/test/success.html")),
                _ => {}
            }
        }
    }

    fn inspect(&self) -> Option<String> {
        let log: Vec<String> = self.log.iter().map(|l| format!("\"{}\"", l.replace('"', "'"))).collect();
        Some(format!("{{\"coins\":{},\"full\":{},\"log\":[{}]}}", self.coins, store::owned(FULL), log.join(",")))
    }
}

/// A 2 x 2 PNG to share.
fn tiny_png() -> Vec<u8> {
    let mut im = Image::new(2, 2);
    im.data.copy_from_slice(&[255, 160, 40, 255, 40, 40, 40, 255, 40, 40, 40, 255, 255, 160, 40, 255]);
    im.to_png()
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "PalmkilnServices", env_prefix: "PK" });
    palmkiln::run("Palmkiln services", Demo { theme: None, font: None, ui: UiState::default(), log: Vec::new(), coins: 0, request: None });
}

palmkiln::android_main!(main);
