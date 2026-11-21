//! The launcher view: a search field over a list of results.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use cherrypicker_match::{Haystack, rank};
use egui::{
    Align2, Color32, CornerRadius, FontId, Key, Modifiers, Rect, RichText, Sense, Stroke, TextEdit,
    TextureHandle, TextureOptions, pos2, vec2,
};

use crate::fonts::{FallbackFonts, FontFace};
use crate::icons;
use crate::shell::{Flow, View};

/// Finds the icon file of every item, in item order, for an icon of `size` logical pixels
/// at an integer `scale`. Runs on a background thread: theme lookup takes a while.
/// Called again when the scale changes.
pub type IconSource = Arc<dyn Fn(u32, u32) -> Vec<Option<PathBuf>> + Send + Sync>;

/// Reads the items; runs on a background thread while the window is already shown.
type Loader = Box<dyn FnOnce() -> Vec<Item> + Send>;

/// How long the first frame waits for the items. When they come this soon (from a warm
/// disk cache they usually do), the list is in the first frame instead of a "loading"
/// frame followed by the list one refresh later.
const FIRST_FRAME_WAIT: std::time::Duration = std::time::Duration::from_millis(30);

/// One launchable item as the view shows it.
#[derive(Debug, Clone)]
pub struct Item {
    pub title: String,
    pub detail: Option<String>,
    pub haystack: Haystack,
    /// The launch history weight; more used items rank higher.
    pub weight: f64,
}

pub struct Launcher {
    /// Started in `setup`, when there is a context to wake when the items are read.
    loader: Option<Loader>,
    item_receiver: Option<Receiver<Vec<Item>>>,
    /// The items are there (perhaps none); until then the list says it is loading.
    loaded: bool,
    /// Enter was pressed before the items were read: launch the best match once they are.
    launch_when_loaded: bool,
    items: Vec<Item>,
    /// The items' haystacks and weights, kept apart so ranking needs no copies.
    haystacks: Vec<Haystack>,
    weights: Vec<f64>,
    query: String,
    /// Indexes into `items`, best first.
    results: Vec<usize>,
    /// Row in `results`.
    selected: usize,
    scroll_to_selected: bool,
    /// How far the list is scrolled, for tests.
    scroll_offset: f32,
    chosen: Option<usize>,
    icon_source: Option<IconSource>,
    /// The pixels per point the icons were (or are being) drawn for.
    icon_scale: Option<f32>,
    /// Decoded icons arriving from the loading thread.
    icon_receiver: Option<Receiver<(usize, egui::ColorImage)>>,
    icons: Vec<Option<TextureHandle>>,
    style: Style,
    fallback_font: Option<FontFace>,
}

/// Space between the row edge, the icon and the text.
const ROW_PADDING: f32 = 12.0;
/// Space between the title and the detail line.
const LINE_GAP: f32 = 4.0;

/// How the launcher looks; sizes in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub row_height: f32,
    pub icon_size: f32,
    pub query_size: f32,
    pub title_size: f32,
    pub detail_size: f32,
    /// How many rows one wheel notch scrolls.
    pub rows_per_notch: f32,
    pub corner_radius: u8,
    pub background: Color32,
    pub border: Color32,
    pub selected: Color32,
    pub hovered: Color32,
    pub text: Color32,
    pub dim_text: Color32,
}

impl Default for Style {
    fn default() -> Style {
        Style {
            row_height: 48.0,
            icon_size: 32.0,
            query_size: 20.0,
            title_size: 16.0,
            detail_size: 13.0,
            rows_per_notch: 2.0,
            corner_radius: 14,
            background: Color32::from_rgb(0x1e, 0x1f, 0x24),
            border: Color32::from_rgb(0x3a, 0x3c, 0x45),
            selected: Color32::from_rgb(0x34, 0x4a, 0x7a),
            hovered: Color32::from_rgb(0x2a, 0x2c, 0x34),
            text: Color32::from_rgb(0xec, 0xee, 0xf2),
            dim_text: Color32::from_rgb(0x9a, 0x9e, 0xaa),
        }
    }
}

impl Launcher {
    pub fn new(items: Vec<Item>) -> Launcher {
        let mut launcher = Launcher::empty();
        launcher.set_items(items);
        launcher
    }

    /// A launcher whose items `load` reads on a background thread. The window shows at
    /// once; what is typed meanwhile filters the items when they arrive, and Enter
    /// pressed meanwhile launches the best match then.
    pub fn loading(load: impl FnOnce() -> Vec<Item> + Send + 'static) -> Launcher {
        Launcher { loader: Some(Box::new(load)), ..Launcher::empty() }
    }

    fn empty() -> Launcher {
        Launcher {
            loader: None,
            item_receiver: None,
            loaded: false,
            launch_when_loaded: false,
            items: Vec::new(),
            haystacks: Vec::new(),
            weights: Vec::new(),
            query: String::new(),
            results: Vec::new(),
            selected: 0,
            scroll_to_selected: false,
            scroll_offset: 0.0,
            chosen: None,
            icon_source: None,
            icon_scale: None,
            icon_receiver: None,
            icons: Vec::new(),
            style: Style::default(),
            fallback_font: None,
        }
    }

    fn set_items(&mut self, items: Vec<Item>) {
        self.icons = vec![None; items.len()];
        self.haystacks = items.iter().map(|item| item.haystack.clone()).collect();
        self.weights = items.iter().map(|item| item.weight).collect();
        self.items = items;
        self.loaded = true;
        self.refilter();
    }

    fn start_loading_items(&mut self, ctx: &egui::Context, load: Loader) {
        let (sender, receiver) = channel();
        // The loader is handed over only once the thread runs, so it is still here to
        // be run in place if there is no thread.
        let (job_sender, job) = channel::<Loader>();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("apps".into()).spawn(move || {
            if let Ok(load) = job.recv() {
                let _ = sender.send(load());
                ctx.request_repaint();
            }
        });
        match spawned {
            Ok(_) => {
                let _ = job_sender.send(load);
                self.item_receiver = Some(receiver);
            }
            Err(_) => self.set_items(load()),
        }
    }

    fn receive_items(&mut self) {
        let Some(receiver) = &self.item_receiver else { return };
        if let Ok(items) = receiver.try_recv() {
            self.item_receiver = None;
            self.set_items(items);
        }
    }

    /// The font for characters the built-in fonts lack; `fc-match` finds one when
    /// this is not set.
    pub fn with_fallback_font(mut self, face: Option<FontFace>) -> Launcher {
        self.fallback_font = face;
        self
    }

    pub fn with_style(mut self, style: Style) -> Launcher {
        self.style = style;
        self
    }

    /// Shows icons, found by `source` once the window knows its scale.
    pub fn with_icons(
        mut self,
        source: impl Fn(u32, u32) -> Vec<Option<PathBuf>> + Send + Sync + 'static,
    ) -> Launcher {
        self.icon_source = Some(Arc::new(source));
        self
    }

    /// Finds and decodes the icons on a background thread, so the window shows at once
    /// and icons appear as they are ready.
    /// Icons already shown stay until their replacements arrive. A previous loading
    /// thread stops at its next icon, as nobody receives them any more.
    fn start_loading_icons(&mut self, ctx: &egui::Context, source: IconSource) {
        let pixels_per_point = ctx.pixels_per_point();
        self.icon_scale = Some(pixels_per_point);
        // Drawn at exactly the size shown (40 px for 32 at 1.25), from the theme's
        // icon for the next integer scale, so it is scaled down, never up.
        let theme_scale = pixels_per_point.ceil().max(1.0) as u32;
        let size = self.style.icon_size.round().max(1.0) as u32;
        let pixels = ((size as f32 * pixels_per_point).round() as u32).max(1);
        let (sender, receiver) = channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("icons".into()).spawn(move || {
            let paths = source(size, theme_scale);
            for (index, path) in paths.into_iter().enumerate() {
                let Some(image) = path.and_then(|path| icons::render(&path, pixels)) else {
                    continue;
                };
                if sender.send((index, image)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        // Without the thread there are simply no icons.
        if spawned.is_ok() {
            self.icon_receiver = Some(receiver);
        }
    }

    fn receive_icons(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.icon_receiver else { return };
        while let Ok((index, image)) = receiver.try_recv() {
            if let Some(slot) = self.icons.get_mut(index) {
                *slot =
                    Some(ctx.load_texture(format!("icon-{index}"), image, TextureOptions::LINEAR));
            }
        }
    }

    /// The index of the item the user picked, once the view has exited.
    pub fn chosen(&self) -> Option<usize> {
        self.chosen
    }

    fn refilter(&mut self) {
        self.results = rank(&self.query, &self.haystacks, &self.weights);
        self.selected = 0;
        self.scroll_to_selected = true;
    }

    fn move_selection(&mut self, by: isize) {
        if self.results.is_empty() {
            return;
        }
        let last = self.results.len() as isize - 1;
        self.selected = (self.selected as isize + by).clamp(0, last) as usize;
        self.scroll_to_selected = true;
    }
}

impl View for Launcher {
    fn setup(&mut self, ctx: &egui::Context) {
        let style = self.style;
        ctx.set_visuals(egui::Visuals::dark());
        ctx.options_mut(|options| {
            options.input_options.line_scroll_speed = style.row_height * style.rows_per_notch;
        });
        ctx.add_font_provider(Arc::new(FallbackFonts::new(self.fallback_font.clone())));
        if let Some(load) = self.loader.take() {
            self.start_loading_items(ctx, load);
            if let Some(receiver) = &self.item_receiver
                && let Ok(items) = receiver.recv_timeout(FIRST_FRAME_WAIT)
            {
                self.item_receiver = None;
                self.set_items(items);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) -> Flow {
        let style = self.style;
        self.receive_items();
        if self.loaded
            && std::mem::take(&mut self.launch_when_loaded)
            && let Some(&index) = self.results.first()
        {
            self.chosen = Some(index);
            return Flow::Launch;
        }
        if let Some(source) = self.icon_source.clone()
            && self.loaded
            && self.icon_scale != Some(ui.ctx().pixels_per_point())
        {
            self.start_loading_icons(ui.ctx(), source);
        }
        self.receive_icons(ui.ctx());
        let page = ((ui.available_height() / style.row_height) as isize - 2).max(1);
        let (escape, enter, up, down, page_up, page_down) = ui.input_mut(|input| {
            (
                input.consume_key(Modifiers::NONE, Key::Escape),
                input.consume_key(Modifiers::NONE, Key::Enter),
                input.consume_key(Modifiers::NONE, Key::ArrowUp)
                    || input.consume_key(Modifiers::CTRL, Key::P),
                input.consume_key(Modifiers::NONE, Key::ArrowDown)
                    || input.consume_key(Modifiers::CTRL, Key::N),
                input.consume_key(Modifiers::NONE, Key::PageUp),
                input.consume_key(Modifiers::NONE, Key::PageDown),
            )
        });
        if escape {
            return Flow::Exit;
        }
        if enter && !self.loaded {
            self.launch_when_loaded = true;
        } else if enter && let Some(&index) = self.results.get(self.selected) {
            self.chosen = Some(index);
            return Flow::Launch;
        }
        match (up, down, page_up, page_down) {
            (true, ..) => self.move_selection(-1),
            (_, true, ..) => self.move_selection(1),
            (_, _, true, _) => self.move_selection(-page),
            (_, _, _, true) => self.move_selection(page),
            _ => {}
        }

        let mut clicked = None;
        egui::Frame::new()
            .fill(style.background)
            .stroke(Stroke::new(1.0, style.border))
            .corner_radius(CornerRadius::same(style.corner_radius))
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let field = ui.add(
                    TextEdit::singleline(&mut self.query)
                        // The hint is laid out on its own and ignores `font`, so it
                        // gets the same font explicitly.
                        .hint_text(
                            RichText::new("Search applications")
                                .font(FontId::monospace(style.query_size)),
                        )
                        .font(FontId::monospace(style.query_size))
                        .desired_width(f32::INFINITY)
                        .margin(vec2(8.0, 8.0)),
                );
                field.request_focus();
                if field.changed() {
                    self.refilter();
                }
                ui.add_space(8.0);
                if self.results.is_empty() {
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(if self.loaded {
                                "No matching applications"
                            } else {
                                "Loading applications…"
                            })
                            .font(FontId::monospace(style.title_size))
                            .color(style.dim_text),
                        )
                    });
                    return;
                }
                let scrolled = egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    for (row, &index) in self.results.iter().enumerate() {
                        let item = &self.items[index];
                        let (rect, response) = ui.allocate_exact_size(
                            vec2(ui.available_width(), style.row_height),
                            Sense::click(),
                        );
                        let fill = if row == self.selected {
                            Some(style.selected)
                        } else if response.hovered() {
                            Some(style.hovered)
                        } else {
                            None
                        };
                        if let Some(fill) = fill {
                            ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
                        }
                        let icon_rect = Rect::from_center_size(
                            pos2(
                                rect.left() + ROW_PADDING + style.icon_size / 2.0,
                                rect.center().y,
                            ),
                            vec2(style.icon_size, style.icon_size),
                        );
                        if let Some(icon) = &self.icons[index] {
                            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                            ui.painter().image(icon.id(), icon_rect, uv, Color32::WHITE);
                        }
                        let left = icon_rect.right() + ROW_PADDING;
                        let title_font = FontId::monospace(style.title_size);
                        match &item.detail {
                            Some(detail) => {
                                // Both lines together are centred in the row.
                                let top = rect.center().y
                                    - (style.title_size + LINE_GAP + style.detail_size) / 2.0;
                                ui.painter().text(
                                    pos2(left, top + style.title_size / 2.0),
                                    Align2::LEFT_CENTER,
                                    &item.title,
                                    title_font,
                                    style.text,
                                );
                                ui.painter().text(
                                    pos2(
                                        left,
                                        top + style.title_size + LINE_GAP + style.detail_size / 2.0,
                                    ),
                                    Align2::LEFT_CENTER,
                                    detail,
                                    FontId::monospace(style.detail_size),
                                    style.dim_text,
                                );
                            }
                            None => {
                                ui.painter().text(
                                    pos2(left, rect.center().y),
                                    Align2::LEFT_CENTER,
                                    &item.title,
                                    title_font,
                                    style.text,
                                );
                            }
                        }
                        if row == self.selected && self.scroll_to_selected {
                            response.scroll_to_me(None);
                        }
                        if response.clicked() {
                            clicked = Some(index);
                        }
                    }
                });
                self.scroll_offset = scrolled.state.clamped_offset().y;
                self.scroll_to_selected = false;
            });
        if let Some(index) = clicked {
            self.chosen = Some(index);
            return Flow::Launch;
        }
        Flow::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_frame(
        ctx: &egui::Context,
        launcher: &mut Launcher,
        time: f64,
        events: Vec<egui::Event>,
    ) -> Flow {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 440.0))),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut flow = Flow::Continue;
        let mut output = ctx.run_ui(input, |ui| flow = launcher.ui(ui));
        output.textures_delta.clear();
        flow
    }

    fn app(title: &str) -> Item {
        Item { title: title.into(), detail: None, haystack: Haystack::new(title, []), weight: 0.0 }
    }

    fn key(key: Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    /// The window shows before the apps are read; what is typed meanwhile counts.
    #[test]
    fn keys_typed_before_the_apps_are_loaded_are_applied() {
        let (release, released) = channel::<()>();
        let mut launcher = Launcher::loading(move || {
            let _ = released.recv();
            vec![app("Files"), app("Firefox")]
        });
        let ctx = egui::Context::default();
        launcher.setup(&ctx);
        // The field takes focus in the first frame.
        run_frame(&ctx, &mut launcher, 0.0, Vec::new());
        run_frame(&ctx, &mut launcher, 0.1, vec![egui::Event::Text("fire".into())]);
        assert_eq!(run_frame(&ctx, &mut launcher, 0.2, vec![key(Key::Enter)]), Flow::Continue);
        assert_eq!(launcher.chosen(), None);

        release.send(()).expect("the loader waits");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut time = 0.3;
        while run_frame(&ctx, &mut launcher, time, Vec::new()) == Flow::Continue {
            assert!(std::time::Instant::now() < deadline, "the apps never arrived");
            std::thread::yield_now();
            time += 0.01;
        }
        assert_eq!(launcher.chosen(), Some(1));
    }

    #[test]
    fn one_wheel_notch_scrolls_two_rows() {
        let items = (0..50)
            .map(|i| Item {
                title: format!("App {i}"),
                detail: None,
                haystack: Haystack::new("app", []),
                weight: 0.0,
            })
            .collect();
        let mut launcher = Launcher::new(items);
        let ctx = egui::Context::default();
        launcher.setup(&ctx);
        run_frame(
            &ctx,
            &mut launcher,
            0.0,
            vec![egui::Event::PointerMoved(egui::pos2(300.0, 200.0))],
        );
        let notch = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0.0, -1.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        };
        run_frame(&ctx, &mut launcher, 0.016, vec![notch]);
        // egui eases a notch in over a few frames.
        for frame in 2..60 {
            run_frame(&ctx, &mut launcher, frame as f64 * 0.016, Vec::new());
        }
        let style = Style::default();
        let expected = style.row_height * style.rows_per_notch;
        assert!(
            (launcher.scroll_offset - expected).abs() < 0.5,
            "scrolled {}",
            launcher.scroll_offset
        );
    }
}
