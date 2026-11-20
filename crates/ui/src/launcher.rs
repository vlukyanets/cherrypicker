//! The launcher view: a search field over a list of results.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use cherrypicker_match::{Haystack, rank};
use egui::{
    Align2, Color32, CornerRadius, FontId, Key, Modifiers, Rect, RichText, Sense, Stroke, TextEdit,
    TextureHandle, TextureOptions, pos2, vec2,
};

use crate::icons;
use crate::shell::{Flow, View};

/// Finds the icon file of every item, in item order, for an icon of `size` logical pixels
/// at an integer `scale`. Runs on a background thread: theme lookup takes a while.
pub type IconSource = Box<dyn FnOnce(u32, u32) -> Vec<Option<PathBuf>> + Send>;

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
    styled: bool,
    icon_source: Option<IconSource>,
    /// Decoded icons arriving from the loading thread.
    icon_receiver: Option<Receiver<(usize, egui::ColorImage)>>,
    icons: Vec<Option<TextureHandle>>,
}

const ROW_HEIGHT: f32 = 48.0;
const ICON_SIZE: f32 = 32.0;
const ROW_PADDING: f32 = 12.0;
/// How many rows one wheel notch scrolls.
const ROWS_PER_NOTCH: f32 = 2.0;
const QUERY_SIZE: f32 = 20.0;
const TITLE_SIZE: f32 = 16.0;
const DETAIL_SIZE: f32 = 13.0;
const BACKGROUND: Color32 = Color32::from_rgb(0x1e, 0x1f, 0x24);
const BORDER: Color32 = Color32::from_rgb(0x3a, 0x3c, 0x45);
const SELECTED: Color32 = Color32::from_rgb(0x34, 0x4a, 0x7a);
const HOVERED: Color32 = Color32::from_rgb(0x2a, 0x2c, 0x34);
const TITLE: Color32 = Color32::from_rgb(0xec, 0xee, 0xf2);
const DETAIL: Color32 = Color32::from_rgb(0x9a, 0x9e, 0xaa);

impl Launcher {
    pub fn new(items: Vec<Item>) -> Launcher {
        let icons = vec![None; items.len()];
        let haystacks: Vec<Haystack> = items.iter().map(|item| item.haystack.clone()).collect();
        let weights: Vec<f64> = items.iter().map(|item| item.weight).collect();
        let results = rank("", &haystacks, &weights);
        Launcher {
            items,
            haystacks,
            weights,
            query: String::new(),
            results,
            selected: 0,
            scroll_to_selected: false,
            scroll_offset: 0.0,
            chosen: None,
            styled: false,
            icon_source: None,
            icon_receiver: None,
            icons,
        }
    }

    /// Shows icons, found by `source` once the window knows its scale.
    pub fn with_icons(
        mut self,
        source: impl FnOnce(u32, u32) -> Vec<Option<PathBuf>> + Send + 'static,
    ) -> Launcher {
        self.icon_source = Some(Box::new(source));
        self
    }

    /// Finds and decodes the icons on a background thread, so the window shows at once
    /// and icons appear as they are ready.
    fn start_loading_icons(&mut self, ctx: &egui::Context, source: IconSource) {
        let scale = ctx.pixels_per_point().ceil().max(1.0) as u32;
        let pixels = ICON_SIZE as u32 * scale;
        let (sender, receiver) = channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("icons".into()).spawn(move || {
            let paths = source(ICON_SIZE as u32, scale);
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
    fn ui(&mut self, ui: &mut egui::Ui) -> Flow {
        if !self.styled {
            ui.ctx().set_visuals(egui::Visuals::dark());
            ui.ctx().options_mut(|options| {
                options.input_options.line_scroll_speed = ROW_HEIGHT * ROWS_PER_NOTCH;
            });
            self.styled = true;
        }
        if let Some(source) = self.icon_source.take() {
            self.start_loading_icons(ui.ctx(), source);
        }
        self.receive_icons(ui.ctx());
        let page = ((ui.available_height() / ROW_HEIGHT) as isize - 2).max(1);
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
        if enter && let Some(&index) = self.results.get(self.selected) {
            self.chosen = Some(index);
            return Flow::Exit;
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
            .fill(BACKGROUND)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let field = ui.add(
                    TextEdit::singleline(&mut self.query)
                        // The hint is laid out on its own and ignores `font`, so it
                        // gets the same font explicitly.
                        .hint_text(
                            RichText::new("Search applications")
                                .font(FontId::monospace(QUERY_SIZE)),
                        )
                        .font(FontId::monospace(QUERY_SIZE))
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
                            RichText::new("No matching applications")
                                .font(FontId::monospace(TITLE_SIZE))
                                .color(DETAIL),
                        )
                    });
                    return;
                }
                let scrolled = egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    for (row, &index) in self.results.iter().enumerate() {
                        let item = &self.items[index];
                        let (rect, response) = ui.allocate_exact_size(
                            vec2(ui.available_width(), ROW_HEIGHT),
                            Sense::click(),
                        );
                        let fill = if row == self.selected {
                            Some(SELECTED)
                        } else if response.hovered() {
                            Some(HOVERED)
                        } else {
                            None
                        };
                        if let Some(fill) = fill {
                            ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
                        }
                        let icon_rect = Rect::from_center_size(
                            pos2(rect.left() + ROW_PADDING + ICON_SIZE / 2.0, rect.center().y),
                            vec2(ICON_SIZE, ICON_SIZE),
                        );
                        if let Some(icon) = &self.icons[index] {
                            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                            ui.painter().image(icon.id(), icon_rect, uv, Color32::WHITE);
                        }
                        let left = icon_rect.right() + ROW_PADDING;
                        match &item.detail {
                            Some(detail) => {
                                ui.painter().text(
                                    egui::pos2(left, rect.top() + 15.0),
                                    Align2::LEFT_CENTER,
                                    &item.title,
                                    FontId::monospace(TITLE_SIZE),
                                    TITLE,
                                );
                                ui.painter().text(
                                    egui::pos2(left, rect.bottom() - 13.0),
                                    Align2::LEFT_CENTER,
                                    detail,
                                    FontId::monospace(DETAIL_SIZE),
                                    DETAIL,
                                );
                            }
                            None => {
                                ui.painter().text(
                                    egui::pos2(left, rect.center().y),
                                    Align2::LEFT_CENTER,
                                    &item.title,
                                    FontId::monospace(TITLE_SIZE),
                                    TITLE,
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
            return Flow::Exit;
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
    ) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 440.0))),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            launcher.ui(ui);
        });
        output.textures_delta.clear();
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
        let expected = ROW_HEIGHT * ROWS_PER_NOTCH;
        assert!(
            (launcher.scroll_offset - expected).abs() < 0.5,
            "scrolled {}",
            launcher.scroll_offset
        );
    }
}
