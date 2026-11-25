//! The launcher view: a search field over a list of results, in modes that Tab switches
//! between: the apps, and the open windows when the compositor lists them.

use std::collections::HashMap;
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
use crate::windows::{Window, WindowId};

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
    /// The titles of the item's actions ("New Private Window"), listed on Right.
    pub actions: Vec<String>,
    /// The app ids its windows may report (the desktop file ID without `.desktop`,
    /// `StartupWMClass`), to show the app's name and icon on them. Case does not matter.
    pub app_ids: Vec<String>,
}

/// What the list shows; Tab and Shift+Tab go through them in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Mode {
    Apps,
    Windows,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Apps => "Apps",
            Mode::Windows => "Windows",
        }
    }
}

/// An open window and the app it belongs to.
struct WindowRow {
    window: Window,
    /// Index into the items.
    item: Option<usize>,
}

/// The open windows, ready to rank.
#[derive(Default)]
struct WindowList {
    rows: Vec<WindowRow>,
    haystacks: Vec<Haystack>,
    weights: Vec<f64>,
}

/// What the user picked: an item, or one of its actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    /// Index into the items.
    pub item: usize,
    /// Index into the item's actions.
    pub action: Option<usize>,
}

/// The actions of one item, listed instead of the items.
struct ActionList {
    item: usize,
    haystacks: Vec<Haystack>,
    weights: Vec<f64>,
    /// The item list's query and selected row, back when the actions are left.
    query: String,
    selected: usize,
}

/// The search field, to move its cursor when the list changes.
fn field_id() -> egui::Id {
    egui::Id::unique("query")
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
    mode: Mode,
    /// Set while the actions of an item are listed.
    actions_of: Option<ActionList>,
    /// The open windows; `None` when the compositor does not list them.
    windows: Option<WindowList>,
    /// Lowercase app id → index into the items.
    items_by_app_id: HashMap<String, usize>,
    /// Indexes into `items` (or into the listed actions), best first.
    results: Vec<usize>,
    /// Row in `results`.
    selected: usize,
    scroll_to_selected: bool,
    /// How far the list is scrolled, for tests.
    scroll_offset: f32,
    chosen: Option<Choice>,
    icon_source: Option<IconSource>,
    /// The pixels per point the icons were (or are being) drawn for.
    icon_scale: Option<f32>,
    /// Decoded icons arriving from the loading thread.
    icon_receiver: Option<Receiver<(usize, egui::ColorImage)>>,
    icons: Vec<Option<TextureHandle>>,
    style: Style,
    fallback_font: Option<FontFace>,
}

/// Rows and labels take clicks but never the focus: the search field keeps it, so keys
/// always go there. (egui moves the focus to the next focusable widget on Tab or an arrow
/// before the field has locked it in, on the first key; typing was then lost.)
const CLICK_ONLY: Sense = Sense::CLICK;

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
            mode: Mode::Apps,
            actions_of: None,
            windows: None,
            items_by_app_id: HashMap::new(),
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
        self.items_by_app_id.clear();
        for (index, item) in items.iter().enumerate() {
            for app_id in &item.app_ids {
                self.items_by_app_id.entry(app_id.to_lowercase()).or_insert(index);
            }
        }
        self.items = items;
        self.loaded = true;
        // Windows listed before the apps were read get their apps now.
        if let Some(list) = self.windows.take() {
            self.windows = Some(self.window_list(list.rows.into_iter().map(|row| row.window)));
        }
        self.refilter();
    }

    fn window_list(&self, windows: impl IntoIterator<Item = Window>) -> WindowList {
        let mut list = WindowList::default();
        for window in windows {
            let item = self.items_by_app_id.get(&window.app_id.to_lowercase()).copied();
            // The app's name finds its windows too: "files" finds a Nautilus window.
            let app_name = item.map(|item| self.items[item].title.as_str());
            let others = app_name.into_iter().chain([window.app_id.as_str()]);
            list.haystacks.push(Haystack::new(&window.title, others));
            list.weights.push(0.0);
            list.rows.push(WindowRow { window, item });
        }
        list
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

    /// What the user picked, once the view has exited.
    pub fn chosen(&self) -> Option<Choice> {
        self.chosen
    }

    fn refilter(&mut self) {
        self.results = match (self.mode, &self.actions_of, &self.windows) {
            (Mode::Windows, _, Some(list)) => rank(&self.query, &list.haystacks, &list.weights),
            (Mode::Windows, _, None) => Vec::new(),
            (Mode::Apps, Some(list), _) => rank(&self.query, &list.haystacks, &list.weights),
            (Mode::Apps, None, _) => rank(&self.query, &self.haystacks, &self.weights),
        };
        self.selected = 0;
        self.scroll_to_selected = true;
    }

    /// The modes there is something to show in.
    fn modes(&self) -> &'static [Mode] {
        if self.windows.is_some() { &[Mode::Apps, Mode::Windows] } else { &[Mode::Apps] }
    }

    /// The next mode (or the previous one), keeping the query.
    fn switch_mode(&mut self, ctx: &egui::Context, forward: bool) {
        let modes = self.modes();
        let at = modes.iter().position(|&mode| mode == self.mode).unwrap_or(0);
        let next = if forward { at + 1 } else { at + modes.len() - 1 };
        self.set_mode(ctx, modes[next % modes.len()]);
    }

    fn set_mode(&mut self, ctx: &egui::Context, mode: Mode) {
        // The actions belong to the apps; their query is not the one to search with.
        self.close_actions(ctx);
        if mode != self.mode {
            self.mode = mode;
            self.refilter();
            self.cursor_to_end(ctx);
        }
    }

    /// The window in `row`, in the window mode.
    fn window_at(&self, row: usize) -> Option<WindowId> {
        let list = self.windows.as_ref().filter(|_| self.mode == Mode::Windows)?;
        Some(list.rows[*self.results.get(row)?].window.id)
    }

    /// What the row stands for, in the app mode.
    fn choice(&self, row: usize) -> Option<Choice> {
        if self.mode != Mode::Apps {
            return None;
        }
        let &index = self.results.get(row)?;
        Some(match &self.actions_of {
            Some(list) => Choice { item: list.item, action: Some(index) },
            None => Choice { item: index, action: None },
        })
    }

    fn has_actions(&self, row: usize) -> bool {
        self.mode == Mode::Apps
            && self.actions_of.is_none()
            && self.results.get(row).is_some_and(|&index| !self.items[index].actions.is_empty())
    }

    /// Lists the actions of the item in `row`, with a new query.
    fn open_actions(&mut self, ctx: &egui::Context, row: usize) {
        if !self.has_actions(row) {
            return;
        }
        let item = self.results[row];
        let haystacks: Vec<Haystack> =
            self.items[item].actions.iter().map(|action| Haystack::new(action, [])).collect();
        let weights = vec![0.0; haystacks.len()];
        let query = std::mem::take(&mut self.query);
        self.actions_of = Some(ActionList { item, haystacks, weights, query, selected: row });
        self.refilter();
        self.cursor_to_end(ctx);
    }

    /// Back to the items, with the query and the selection they had.
    fn close_actions(&mut self, ctx: &egui::Context) {
        let Some(list) = self.actions_of.take() else { return };
        self.query = list.query;
        self.refilter();
        self.selected = list.selected.min(self.results.len().saturating_sub(1));
        self.cursor_to_end(ctx);
    }

    fn cursor_to_end(&self, ctx: &egui::Context) {
        let mut state = egui::text_edit::TextEditState::load(ctx, field_id()).unwrap_or_default();
        let end = egui::text::CCursor::new(self.query.chars().count());
        state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ctx, field_id());
    }

    /// Where the cursor of the search field is, with no text selected: at the start,
    /// at the end.
    fn cursor_at_edges(&self, ctx: &egui::Context) -> (bool, bool) {
        let len = self.query.chars().count();
        let range = egui::text_edit::TextEditState::load(ctx, field_id())
            .and_then(|state| state.cursor.char_range());
        match range {
            Some(range) if range.primary != range.secondary => (false, false),
            Some(range) => (range.primary.index.0 == 0, range.primary.index.0 >= len),
            None => (len == 0, true),
        }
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
    fn set_windows(&mut self, windows: Vec<Window>) {
        // Titles change all the time (a terminal's, say); the selection stays on its
        // window rather than jumping back to the top.
        let selected = self.window_at(self.selected);
        self.windows = Some(self.window_list(windows));
        if self.mode == Mode::Windows {
            self.refilter();
            if let Some(row) = selected
                .and_then(|id| (0..self.results.len()).find(|&row| self.window_at(row) == Some(id)))
            {
                self.selected = row;
            }
        }
    }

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
            && let Some(choice) = self.choice(0)
        {
            self.chosen = Some(choice);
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
        let ctx = ui.ctx().clone();
        let (at_start, at_end) = self.cursor_at_edges(&ctx);
        let in_actions = self.actions_of.is_some();
        let in_apps = self.mode == Mode::Apps;
        let query_empty = self.query.is_empty();
        let (previous_mode, next_mode, back, into) = ui.input_mut(|input| {
            // Shift+Tab first: a plain Tab pattern matches it too. Both are taken even
            // when they do nothing, so the field keeps the focus.
            let previous_mode = input.consume_key(Modifiers::SHIFT, Key::Tab);
            let next_mode = input.consume_key(Modifiers::NONE, Key::Tab);
            let back = in_actions
                && (input.consume_key(Modifiers::NONE, Key::Escape)
                    || (at_start && input.consume_key(Modifiers::NONE, Key::ArrowLeft))
                    || (query_empty && input.consume_key(Modifiers::NONE, Key::Backspace)));
            let into = in_apps
                && !in_actions
                && at_end
                && !input.modifiers.shift
                && input.consume_key(Modifiers::NONE, Key::ArrowRight);
            (previous_mode, next_mode, back, into)
        });
        if previous_mode || next_mode {
            self.switch_mode(&ctx, next_mode);
        } else if back {
            self.close_actions(&ctx);
        } else if into {
            self.open_actions(&ctx, self.selected);
        }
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
        if enter && let Some(window) = self.window_at(self.selected) {
            return Flow::Activate(window);
        } else if enter && in_apps && !self.loaded {
            self.launch_when_loaded = true;
        } else if enter && let Some(choice) = self.choice(self.selected) {
            self.chosen = Some(choice);
            return Flow::Launch;
        }
        match (up, down, page_up, page_down) {
            (true, ..) => self.move_selection(-1),
            (_, true, ..) => self.move_selection(1),
            (_, _, true, _) => self.move_selection(-page),
            (_, _, _, true) => self.move_selection(page),
            _ => {}
        }

        // Rows clicked this frame: to launch, or to list the actions of.
        let mut clicked = None;
        let mut actions_clicked = None;
        let mut back_clicked = false;
        let mut mode_clicked = None;
        egui::Frame::new()
            .fill(style.background)
            .stroke(Stroke::new(1.0, style.border))
            .corner_radius(CornerRadius::same(style.corner_radius))
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let hint = match (self.mode, self.actions_of.is_some()) {
                    (Mode::Windows, _) => "Search windows",
                    (Mode::Apps, true) => "Search actions",
                    (Mode::Apps, false) => "Search applications",
                };
                let field = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .id(field_id())
                        // Tab switches modes; it must not move the focus off the field
                        // (egui does that before the view sees the key).
                        .lock_focus(true)
                        // The hint is laid out on its own and ignores `font`, so it
                        // gets the same font explicitly.
                        .hint_text(RichText::new(hint).font(FontId::monospace(style.query_size)))
                        .font(FontId::monospace(style.query_size))
                        .desired_width(f32::INFINITY)
                        .margin(vec2(8.0, 8.0)),
                );
                // Only when lost: asking again resets the focus lock and would break
                // off an input method's composition.
                if !field.has_focus() {
                    field.request_focus();
                }
                if field.changed() {
                    self.refilter();
                }
                ui.add_space(8.0);
                if self.modes().len() > 1 {
                    ui.horizontal(|ui| {
                        for &mode in self.modes() {
                            let mut label = RichText::new(format!(" {} ", mode.label()))
                                .font(FontId::monospace(style.title_size));
                            label = if mode == self.mode {
                                label.color(style.text).background_color(style.selected)
                            } else {
                                label.color(style.dim_text)
                            };
                            let tab = ui.add(egui::Label::new(label).sense(CLICK_ONLY));
                            if tab.clicked() {
                                mode_clicked = Some(mode);
                            }
                        }
                    });
                    ui.add_space(8.0);
                }
                if let Some(list) = &self.actions_of {
                    let back = ui.add(
                        egui::Label::new(
                            RichText::new(format!("‹ {}", self.items[list.item].title))
                                .font(FontId::monospace(style.title_size))
                                .color(style.dim_text),
                        )
                        .sense(CLICK_ONLY),
                    );
                    back_clicked = back.clicked();
                    ui.add_space(4.0);
                }
                if self.results.is_empty() {
                    let no_windows = self.windows.as_ref().is_none_or(|list| list.rows.is_empty());
                    let message = match (self.mode, self.loaded, self.actions_of.is_some()) {
                        (Mode::Windows, ..) if no_windows => "No open windows",
                        (Mode::Windows, ..) => "No matching windows",
                        (Mode::Apps, false, _) => "Loading applications…",
                        (Mode::Apps, true, false) => "No matching applications",
                        (Mode::Apps, true, true) => "No matching actions",
                    };
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(message)
                                .font(FontId::monospace(style.title_size))
                                .color(style.dim_text),
                        )
                    });
                    return;
                }
                // Each list keeps its own scroll position, so the apps are where they
                // were when the actions are left, not scrolled down to again.
                let list = (self.mode, self.actions_of.as_ref().map(|list| list.item));
                let scrolled =
                    egui::ScrollArea::vertical().id_salt(list).auto_shrink(false).show(ui, |ui| {
                        for (row, &index) in self.results.iter().enumerate() {
                            let (title, detail, icon): (&str, Option<&str>, _) =
                                match (&self.windows, &self.actions_of) {
                                    (Some(windows), _) if self.mode == Mode::Windows => {
                                        let row = &windows.rows[index];
                                        let app = row.item.map(|item| &self.items[item]);
                                        let app_name = app.map(|app| app.title.as_str());
                                        let app_name =
                                            app_name.unwrap_or(row.window.app_id.as_str());
                                        let icon =
                                            row.item.and_then(|item| self.icons[item].as_ref());
                                        // The app's name under the title, unless the
                                        // title says no more than that.
                                        match row.window.title.as_str() {
                                            "" => (app_name, None, icon),
                                            title if title == app_name => (title, None, icon),
                                            title => (title, Some(app_name), icon),
                                        }
                                    }
                                    (_, Some(list)) => (
                                        &self.items[list.item].actions[index],
                                        None,
                                        self.icons[list.item].as_ref(),
                                    ),
                                    _ => {
                                        let item = &self.items[index];
                                        (
                                            &item.title,
                                            item.detail.as_deref(),
                                            self.icons[index].as_ref(),
                                        )
                                    }
                                };
                            let (rect, response) = ui.allocate_exact_size(
                                vec2(ui.available_width(), style.row_height),
                                CLICK_ONLY,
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
                            if let Some(icon) = icon {
                                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                                ui.painter().image(icon.id(), icon_rect, uv, Color32::WHITE);
                            }
                            let left = icon_rect.right() + ROW_PADDING;
                            let title_font = FontId::monospace(style.title_size);
                            match detail {
                                Some(detail) => {
                                    // Both lines together are centred in the row.
                                    let top = rect.center().y
                                        - (style.title_size + LINE_GAP + style.detail_size) / 2.0;
                                    ui.painter().text(
                                        pos2(left, top + style.title_size / 2.0),
                                        Align2::LEFT_CENTER,
                                        title,
                                        title_font,
                                        style.text,
                                    );
                                    ui.painter().text(
                                        pos2(
                                            left,
                                            top + style.title_size
                                                + LINE_GAP
                                                + style.detail_size / 2.0,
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
                                        title,
                                        title_font,
                                        style.text,
                                    );
                                }
                            }
                            // A chevron marks apps with actions; clicking it lists them.
                            let chevron = self.has_actions(row).then(|| {
                                let area = Rect::from_min_max(
                                    pos2(rect.right() - style.row_height, rect.top()),
                                    rect.max,
                                );
                                draw_chevron(ui.painter(), area.center(), style.dim_text);
                                area
                            });
                            if row == self.selected && self.scroll_to_selected {
                                response.scroll_to_me(None);
                            }
                            let on_chevron = |pos: Option<egui::Pos2>| {
                                chevron.zip(pos).is_some_and(|(area, pos)| area.contains(pos))
                            };
                            if response.secondary_clicked()
                                || (response.clicked()
                                    && on_chevron(response.interact_pointer_pos()))
                            {
                                actions_clicked = Some(row);
                            } else if response.clicked() {
                                clicked = Some(row);
                            }
                        }
                    });
                self.scroll_offset = scrolled.state.clamped_offset().y;
                self.scroll_to_selected = false;
            });
        if let Some(mode) = mode_clicked {
            self.set_mode(&ctx, mode);
        } else if back_clicked {
            self.close_actions(&ctx);
        } else if let Some(window) = clicked.and_then(|row| self.window_at(row)) {
            return Flow::Activate(window);
        } else if let Some(row) = actions_clicked {
            self.selected = row;
            self.open_actions(&ctx, row);
        } else if let Some(choice) = clicked.and_then(|row| self.choice(row)) {
            self.chosen = Some(choice);
            return Flow::Launch;
        }
        Flow::Continue
    }
}

/// A small "›" centred on `center`.
fn draw_chevron(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    let stroke = Stroke::new(1.5, color);
    let (half_w, half_h) = (3.0, 6.0);
    let tip = pos2(center.x + half_w, center.y);
    painter.line_segment([pos2(center.x - half_w, center.y - half_h), tip], stroke);
    painter.line_segment([pos2(center.x - half_w, center.y + half_h), tip], stroke);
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
        Item {
            title: title.into(),
            detail: None,
            haystack: Haystack::new(title, []),
            weight: 0.0,
            actions: Vec::new(),
            app_ids: Vec::new(),
        }
    }

    fn with_actions(title: &str, actions: &[&str]) -> Item {
        Item { actions: actions.iter().map(|action| action.to_string()).collect(), ..app(title) }
    }

    fn text(text: &str) -> egui::Event {
        egui::Event::Text(text.into())
    }

    /// Runs one frame per event, after a first one that focuses the field.
    fn press(launcher: &mut Launcher, events: Vec<egui::Event>) -> (egui::Context, Flow) {
        let ctx = egui::Context::default();
        launcher.setup(&ctx);
        let mut flow = run_frame(&ctx, launcher, 0.0, Vec::new());
        for (frame, event) in events.into_iter().enumerate() {
            flow = run_frame(&ctx, launcher, 0.1 * (frame + 1) as f64, vec![event]);
            if flow != Flow::Continue {
                break;
            }
        }
        (ctx, flow)
    }

    fn browser() -> Launcher {
        Launcher::new(vec![
            app("Files"),
            with_actions("Firefox", &["New Window", "New Private Window"]),
        ])
    }

    #[test]
    fn right_lists_the_actions_of_the_selected_app_and_the_query_filters_them() {
        let mut launcher = browser();
        let (_, flow) = press(
            &mut launcher,
            vec![text("fire"), key(Key::ArrowRight), text("priv"), key(Key::Enter)],
        );
        assert_eq!(flow, Flow::Launch);
        assert_eq!(launcher.chosen(), Some(Choice { item: 1, action: Some(1) }));
    }

    #[test]
    fn right_arrow_at_the_end_of_the_query_lists_the_actions() {
        let mut launcher = browser();
        let (_, flow) =
            press(&mut launcher, vec![text("fire"), key(Key::ArrowRight), key(Key::Enter)]);
        assert_eq!(flow, Flow::Launch);
        assert_eq!(launcher.chosen(), Some(Choice { item: 1, action: Some(0) }));
    }

    #[test]
    fn right_arrow_inside_the_query_moves_the_cursor() {
        let mut launcher = browser();
        let (_, flow) = press(
            &mut launcher,
            vec![text("fire"), key(Key::ArrowLeft), key(Key::ArrowRight), text("x")],
        );
        assert_eq!(flow, Flow::Continue);
        assert!(launcher.actions_of.is_none());
        assert_eq!(launcher.query, "firex");
    }

    #[test]
    fn escape_goes_back_from_the_actions_to_the_apps_and_their_query() {
        let mut launcher = browser();
        let (_, flow) = press(
            &mut launcher,
            vec![
                text("fire"),
                key(Key::ArrowRight),
                text("new"),
                key(Key::Escape),
                key(Key::Enter),
            ],
        );
        assert_eq!(flow, Flow::Launch);
        assert_eq!(launcher.chosen(), Some(Choice { item: 1, action: None }));
    }

    #[test]
    fn backspace_in_an_empty_query_goes_back_from_the_actions() {
        let mut launcher = browser();
        let (_, flow) = press(
            &mut launcher,
            vec![text("fire"), key(Key::ArrowRight), key(Key::Backspace), text("x")],
        );
        assert_eq!(flow, Flow::Continue);
        assert!(launcher.actions_of.is_none());
        assert_eq!(launcher.query, "firex", "back with the cursor at the end of the query");
    }

    #[test]
    fn right_on_an_app_without_actions_does_nothing() {
        let mut launcher = browser();
        let (_, flow) =
            press(&mut launcher, vec![text("files"), key(Key::ArrowRight), key(Key::Enter)]);
        assert_eq!(flow, Flow::Launch);
        assert_eq!(launcher.chosen(), Some(Choice { item: 0, action: None }));
    }

    fn key(key: Key) -> egui::Event {
        key_with(key, Modifiers::NONE)
    }

    fn key_with(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    fn window(id: u32, title: &str, app_id: &str) -> Window {
        Window { id: WindowId(id), title: title.into(), app_id: app_id.into() }
    }

    /// Files (Nautilus) with a window open, and a terminal window of no known app.
    fn desktop() -> Launcher {
        let files = Item { app_ids: vec!["org.gnome.Nautilus".into()], ..app("Files") };
        let mut launcher = Launcher::new(vec![files, app("Firefox")]);
        launcher.set_windows(vec![
            window(7, "~/src", "foot"),
            window(9, "Downloads", "org.gnome.nautilus"),
        ]);
        launcher
    }

    #[test]
    fn tab_lists_the_open_windows_and_enter_brings_one_up() {
        let mut launcher = desktop();
        let (_, flow) = press(&mut launcher, vec![key(Key::Tab), text("src"), key(Key::Enter)]);
        assert_eq!(flow, Flow::Activate(WindowId(7)));
        assert_eq!(launcher.chosen(), None, "nothing to launch");
    }

    #[test]
    fn the_query_is_kept_across_modes() {
        let mut launcher = desktop();
        let (_, flow) = press(&mut launcher, vec![text("down"), key(Key::Tab), key(Key::Enter)]);
        assert_eq!(flow, Flow::Activate(WindowId(9)));
    }

    #[test]
    fn a_window_is_found_by_its_apps_name() {
        let mut launcher = desktop();
        let (_, flow) = press(&mut launcher, vec![key(Key::Tab), text("files"), key(Key::Enter)]);
        assert_eq!(flow, Flow::Activate(WindowId(9)));
    }

    #[test]
    fn shift_tab_and_tab_again_go_back_to_the_apps() {
        for back in [key_with(Key::Tab, Modifiers::SHIFT), key(Key::Tab)] {
            let mut launcher = desktop();
            let (_, flow) =
                press(&mut launcher, vec![text("fire"), key(Key::Tab), back, key(Key::Enter)]);
            assert_eq!(flow, Flow::Launch);
            assert_eq!(launcher.chosen(), Some(Choice { item: 1, action: None }));
        }
    }

    #[test]
    fn tab_from_the_actions_lists_the_windows_with_the_apps_query() {
        let mut launcher = browser();
        launcher.set_windows(vec![window(3, "Mozilla Firefox", "firefox")]);
        let (_, flow) = press(
            &mut launcher,
            vec![text("fire"), key(Key::ArrowRight), text("x"), key(Key::Tab), key(Key::Enter)],
        );
        assert_eq!(launcher.query, "fire");
        assert_eq!(flow, Flow::Activate(WindowId(3)));
    }

    #[test]
    fn without_a_window_list_tab_stays_with_the_apps() {
        let mut launcher = browser();
        let (_, flow) = press(&mut launcher, vec![text("fire"), key(Key::Tab), key(Key::Enter)]);
        assert_eq!(flow, Flow::Launch);
        assert_eq!(launcher.chosen(), Some(Choice { item: 1, action: None }));
    }

    /// Tab or an arrow as the very first key came before the field had its focus lock,
    /// so egui moved the focus to a clickable row and what was typed next was lost.
    #[test]
    fn typing_after_tab_or_an_arrow_as_the_first_key_reaches_the_field() {
        for first in [Key::Tab, Key::ArrowDown, Key::ArrowUp] {
            let mut launcher = browser();
            let (_, flow) = press(&mut launcher, vec![key(first), text("fire"), key(Key::Enter)]);
            assert_eq!(launcher.query, "fire", "after {first:?}");
            assert_eq!(flow, Flow::Launch);
            assert_eq!(launcher.chosen(), Some(Choice { item: 1, action: None }));
        }
    }

    #[test]
    fn the_selected_window_stays_selected_when_titles_change() {
        let mut launcher = desktop();
        let (ctx, _) = press(&mut launcher, vec![key(Key::Tab), key(Key::ArrowDown)]);
        assert_eq!(launcher.window_at(launcher.selected), Some(WindowId(9)));
        launcher.set_windows(vec![
            window(7, "~/src/cherrypicker", "foot"),
            window(9, "Downloads", "org.gnome.nautilus"),
        ]);
        assert_eq!(launcher.window_at(launcher.selected), Some(WindowId(9)));
        assert_eq!(
            run_frame(&ctx, &mut launcher, 9.0, vec![key(Key::Enter)]),
            Flow::Activate(WindowId(9))
        );
    }

    #[test]
    fn windows_listed_before_the_apps_are_read_get_their_apps() {
        let (release, released) = channel::<()>();
        let mut launcher = Launcher::loading(move || {
            let _ = released.recv();
            vec![Item { app_ids: vec!["org.gnome.Nautilus".into()], ..app("Files") }]
        });
        launcher.set_windows(vec![window(9, "Downloads", "org.gnome.Nautilus")]);
        let ctx = egui::Context::default();
        launcher.setup(&ctx);
        release.send(()).expect("the loader waits");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut time = 0.0;
        while !launcher.loaded {
            assert!(std::time::Instant::now() < deadline, "the apps never arrived");
            run_frame(&ctx, &mut launcher, time, Vec::new());
            std::thread::yield_now();
            time += 0.01;
        }
        run_frame(&ctx, &mut launcher, time, vec![key(Key::Tab)]);
        run_frame(&ctx, &mut launcher, time + 0.1, vec![text("files")]);
        assert_eq!(launcher.window_at(0), Some(WindowId(9)));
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
        assert_eq!(launcher.chosen(), Some(Choice { item: 1, action: None }));
    }

    /// Coming back from the actions, the list was scrolled from the top down to the
    /// selected app again, in sight, instead of being where it was.
    #[test]
    fn the_app_list_is_where_it_was_after_the_actions() {
        let mut items: Vec<Item> = (0..50).map(|i| app(&format!("App {i}"))).collect();
        items[40].actions = vec!["New Window".into()];
        let mut launcher = Launcher::new(items);
        let ctx = egui::Context::default();
        launcher.setup(&ctx);
        let mut time = 0.0;
        let mut frames = |launcher: &mut Launcher, events: Vec<egui::Event>, count: usize| {
            run_frame(&ctx, launcher, time, events);
            for _ in 1..count {
                time += 0.016;
                run_frame(&ctx, launcher, time, Vec::new());
            }
            time += 0.016;
        };
        frames(&mut launcher, Vec::new(), 1);
        launcher.selected = 40;
        launcher.scroll_to_selected = true;
        frames(&mut launcher, Vec::new(), 60);
        let scrolled = launcher.scroll_offset;
        assert!(scrolled > 1000.0, "row 40 is far down: {scrolled}");

        frames(&mut launcher, vec![key(Key::ArrowRight)], 60);
        assert!(launcher.actions_of.is_some());
        frames(&mut launcher, vec![key(Key::Escape)], 1);
        assert!(launcher.actions_of.is_none());
        assert_eq!(launcher.selected, 40);
        assert!(
            (launcher.scroll_offset - scrolled).abs() < 0.5,
            "back at {} instead of {scrolled}",
            launcher.scroll_offset
        );
    }

    #[test]
    fn one_wheel_notch_scrolls_two_rows() {
        let items = (0..50)
            .map(|i| Item {
                title: format!("App {i}"),
                detail: None,
                haystack: Haystack::new("app", []),
                weight: 0.0,
                actions: Vec::new(),
                app_ids: Vec::new(),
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
