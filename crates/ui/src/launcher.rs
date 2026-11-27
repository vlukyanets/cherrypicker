//! The launcher view: a search field over a list of results, in tabs that Tab switches
//! between: lists the caller gives (the apps, commands, a dmenu's lines), and the open
//! windows when the compositor lists them.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use cherrypicker_match::{Haystack, rank};
use egui::{
    Align2, Color32, CornerRadius, FontId, Key, Modifiers, Rect, RichText, Sense, Stroke, TextEdit,
    TextureHandle, TextureOptions, pos2, vec2,
};

use crate::fonts::{self, FallbackFonts, FontFace};
use crate::icons;
use crate::shell::{Flow, View};
use crate::windows::{Window, WindowId};

/// Finds the icon file of every item, in item order, for an icon of `size` logical pixels
/// at an integer `scale`. Runs on a background thread: theme lookup takes a while.
/// Called again when the scale changes.
pub type IconSource = Arc<dyn Fn(u32, u32) -> Vec<Option<PathBuf>> + Send + Sync>;

/// Reads the items; runs on a background thread while the window is already shown.
type Loader = Box<dyn FnOnce() -> Vec<Item> + Send>;

/// How long a list's first showing waits for its items. When they come this soon (from a
/// warm disk cache they usually do), they are in that frame instead of a "loading" frame
/// followed by the list one refresh later.
const FIRST_FRAME_WAIT: std::time::Duration = std::time::Duration::from_millis(30);

/// One item as the view shows it.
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
    /// Asks for a second Enter, showing this instead of the detail ("Press Enter again
    /// to restart"): for what is hard to undo.
    pub confirm: Option<String>,
}

impl Item {
    /// An item found by its title only.
    pub fn new(title: &str) -> Item {
        Item {
            title: title.to_string(),
            detail: None,
            haystack: Haystack::new(title, []),
            weight: 0.0,
            actions: Vec::new(),
            app_ids: Vec::new(),
            confirm: None,
        }
    }
}

/// One tab of items: the apps, the commands on `PATH`, a dmenu's lines.
pub struct List {
    label: String,
    hint: String,
    loading_text: String,
    no_match_text: String,
    icon_source: Option<IconSource>,
    match_first_word: bool,
    /// What the list says when nothing matches and Enter takes the query itself.
    takes_query: Option<String>,
    /// Started the first time the list is shown.
    loader: Option<Loader>,
    receiver: Option<Receiver<Vec<Item>>>,
    /// The items are there (perhaps none); until then the list says it is loading.
    loaded: bool,
    items: Vec<Item>,
    /// The items' haystacks and weights, kept apart so ranking needs no copies.
    haystacks: Vec<Haystack>,
    weights: Vec<f64>,
    icons: Vec<Option<TextureHandle>>,
    /// The pixels per point the icons were (or are being) drawn for.
    icon_scale: Option<f32>,
    /// Decoded icons arriving from the loading thread.
    icon_receiver: Option<Receiver<(usize, egui::ColorImage)>>,
}

impl List {
    /// A list labelled `label` in the tab bar, of `items`.
    pub fn new(label: &str, items: Vec<Item>) -> List {
        let mut list = List::empty(label);
        list.set_items(items);
        list
    }

    /// A list whose items `load` reads on a background thread, the first time the list
    /// is shown. What is typed meanwhile filters the items when they arrive, and Enter
    /// pressed meanwhile picks the best match then.
    pub fn loading(label: &str, load: impl FnOnce() -> Vec<Item> + Send + 'static) -> List {
        List { loader: Some(Box::new(load)), ..List::empty(label) }
    }

    fn empty(label: &str) -> List {
        List {
            label: label.to_string(),
            hint: "Search".into(),
            loading_text: "Loading…".into(),
            no_match_text: "No matches".into(),
            icon_source: None,
            match_first_word: false,
            takes_query: None,
            loader: None,
            receiver: None,
            loaded: false,
            items: Vec::new(),
            haystacks: Vec::new(),
            weights: Vec::new(),
            icons: Vec::new(),
            icon_scale: None,
            icon_receiver: None,
        }
    }

    /// The search field's text while it is empty.
    pub fn with_hint(mut self, hint: &str) -> List {
        self.hint = hint.to_string();
        self
    }

    /// What the list says while its items are read, and when nothing matches.
    pub fn with_messages(mut self, loading: &str, no_match: &str) -> List {
        self.loading_text = loading.to_string();
        self.no_match_text = no_match.to_string();
        self
    }

    /// Shows icons, found by `source` once the window knows its scale.
    pub fn with_icons(
        mut self,
        source: impl Fn(u32, u32) -> Vec<Option<PathBuf>> + Send + Sync + 'static,
    ) -> List {
        self.icon_source = Some(Arc::new(source));
        self
    }

    /// Matches the items against the query's first word only; the rest are arguments
    /// (`ping 1.1.1.1` finds `ping`).
    pub fn matching_first_word(mut self) -> List {
        self.match_first_word = true;
        self
    }

    /// Enter with nothing matching picks the query itself ([`Choice::item`] is `None`):
    /// a command that is not listed, a dmenu answer of one's own. The list then says
    /// `message` instead of that nothing matches.
    pub fn taking_query(mut self, message: &str) -> List {
        self.takes_query = Some(message.to_string());
        self
    }

    fn set_items(&mut self, items: Vec<Item>) {
        self.icons = vec![None; items.len()];
        self.haystacks = items.iter().map(|item| item.haystack.clone()).collect();
        self.weights = items.iter().map(|item| item.weight).collect();
        self.items = items;
        self.loaded = true;
    }

    /// Starts reading the items if that has not started yet, and waits up to `wait` for
    /// them. True when they arrived in that time.
    fn start_loading(&mut self, ctx: &egui::Context, wait: std::time::Duration) -> bool {
        let Some(load) = self.loader.take() else { return false };
        let (sender, receiver) = channel();
        // The loader is handed over only once the thread runs, so it is still here to
        // be run in place if there is no thread.
        let (job_sender, job) = channel::<Loader>();
        let wake = ctx.clone();
        let spawned = std::thread::Builder::new().name("items".into()).spawn(move || {
            if let Ok(load) = job.recv() {
                let _ = sender.send(load());
                wake.request_repaint();
            }
        });
        if spawned.is_err() {
            self.set_items(load());
            return true;
        }
        let _ = job_sender.send(load);
        match receiver.recv_timeout(wait) {
            Ok(items) => {
                self.set_items(items);
                true
            }
            Err(_) => {
                self.receiver = Some(receiver);
                false
            }
        }
    }

    /// True when the items arrived.
    fn receive(&mut self) -> bool {
        let Some(receiver) = &self.receiver else { return false };
        let Ok(items) = receiver.try_recv() else { return false };
        self.receiver = None;
        self.set_items(items);
        true
    }

    /// Finds and decodes the icons on a background thread, so the window shows at once
    /// and icons appear as they are ready. Again when the scale changes: icons already
    /// shown stay until their replacements arrive, and a previous loading thread stops
    /// at its next icon, as nobody receives them any more.
    fn load_icons(&mut self, ctx: &egui::Context, icon_size: f32) {
        let Some(source) = self.icon_source.clone() else { return };
        let pixels_per_point = ctx.pixels_per_point();
        if !self.loaded || self.icon_scale == Some(pixels_per_point) {
            return;
        }
        self.icon_scale = Some(pixels_per_point);
        // Drawn at exactly the size shown (40 px for 32 at 1.25), from the theme's
        // icon for the next integer scale, so it is scaled down, never up.
        let theme_scale = pixels_per_point.ceil().max(1.0) as u32;
        let size = icon_size.round().max(1.0) as u32;
        let pixels = ((size as f32 * pixels_per_point).round() as u32).max(1);
        let (sender, receiver) = channel();
        let wake = ctx.clone();
        let spawned = std::thread::Builder::new().name("icons".into()).spawn(move || {
            let paths = source(size, theme_scale);
            for (index, path) in paths.into_iter().enumerate() {
                let Some(image) = path.and_then(|path| icons::render(&path, pixels)) else {
                    continue;
                };
                if sender.send((index, image)).is_err() {
                    return;
                }
                wake.request_repaint();
            }
        });
        // Without the thread there are simply no icons.
        if spawned.is_ok() {
            self.icon_receiver = Some(receiver);
        }
    }

    fn receive_icons(&mut self, ctx: &egui::Context, list: usize) {
        let Some(receiver) = &self.icon_receiver else { return };
        while let Ok((index, image)) = receiver.try_recv() {
            if let Some(slot) = self.icons.get_mut(index) {
                let name = format!("icon-{list}-{index}");
                *slot = Some(ctx.load_texture(name, image, TextureOptions::LINEAR));
            }
        }
    }
}

/// What a tab shows; Tab and Shift+Tab go through them in the order they were added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Tab {
    /// Index into the lists.
    List(usize),
    Windows,
}

/// An open window and the app it belongs to.
struct WindowRow {
    window: Window,
    /// The app's list and item.
    app: Option<(usize, usize)>,
}

/// The open windows, ready to rank.
#[derive(Default)]
struct WindowList {
    rows: Vec<WindowRow>,
    haystacks: Vec<Haystack>,
    weights: Vec<f64>,
}

/// What the user picked from a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// Index of the list, in the order the lists were added.
    pub list: usize,
    /// Index into the list's items; `None` for the query itself (see
    /// [`List::taking_query`]).
    pub item: Option<usize>,
    /// Index into the item's actions.
    pub action: Option<usize>,
    /// The text in the search field.
    pub query: String,
    /// Picked with Shift+Enter: in a terminal, say, or the query as typed.
    pub alternate: bool,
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
    lists: Vec<List>,
    /// The tabs in the order they were added; the window tab shows only once the
    /// compositor lists windows.
    tabs: Vec<Tab>,
    tab: Tab,
    /// Enter (with Shift: true) was pressed before the list's items were read: pick the
    /// best match once they are.
    pick_when_loaded: Option<bool>,
    query: String,
    /// Set while the actions of an item are listed.
    actions_of: Option<ActionList>,
    /// The open windows; `None` when the compositor does not list them.
    windows: Option<WindowList>,
    /// Lowercase app id → list and item, for the windows' names and icons.
    apps_by_id: HashMap<String, (usize, usize)>,
    /// Indexes into the items (or the listed actions, or the windows), best first.
    results: Vec<usize>,
    /// Row in `results`.
    selected: usize,
    /// The item (an index into the list) a first Enter was pressed on, when it asks for
    /// a second one.
    armed: Option<usize>,
    scroll_to_selected: bool,
    /// How far the list is scrolled, for tests.
    scroll_offset: f32,
    chosen: Option<Choice>,
    style: Style,
    fallback_font: Option<FontFace>,
    /// Finds the font to draw the text with, on the first frame; usually done by then.
    font: Option<Box<dyn FnOnce() -> Option<FontFace>>>,
    /// The field shows dots for what is typed.
    hide_query: bool,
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
    /// Sets egui's own colours: the search field, its cursor and selection.
    pub theme: egui::Theme,
    pub background: Color32,
    pub border: Color32,
    pub selected: Color32,
    pub hovered: Color32,
    pub text: Color32,
    pub dim_text: Color32,
}

impl Style {
    /// The default sizes with the colours of `theme`.
    pub fn themed(theme: egui::Theme) -> Style {
        let dark = Style {
            row_height: 48.0,
            icon_size: 32.0,
            query_size: 20.0,
            title_size: 16.0,
            detail_size: 13.0,
            rows_per_notch: 2.0,
            corner_radius: 14,
            theme,
            background: Color32::from_rgb(0x1e, 0x1f, 0x24),
            border: Color32::from_rgb(0x3a, 0x3c, 0x45),
            selected: Color32::from_rgb(0x34, 0x4a, 0x7a),
            hovered: Color32::from_rgb(0x2a, 0x2c, 0x34),
            text: Color32::from_rgb(0xec, 0xee, 0xf2),
            dim_text: Color32::from_rgb(0x9a, 0x9e, 0xaa),
        };
        match theme {
            egui::Theme::Dark => dark,
            egui::Theme::Light => Style {
                background: Color32::from_rgb(0xf4, 0xf5, 0xf7),
                border: Color32::from_rgb(0xc4, 0xc8, 0xd0),
                selected: Color32::from_rgb(0xc9, 0xd7, 0xf3),
                hovered: Color32::from_rgb(0xe4, 0xe7, 0xec),
                text: Color32::from_rgb(0x1c, 0x1e, 0x24),
                dim_text: Color32::from_rgb(0x5d, 0x62, 0x70),
                ..dark
            },
        }
    }
}

impl Default for Style {
    fn default() -> Style {
        Style::themed(egui::Theme::Dark)
    }
}

impl Default for Launcher {
    fn default() -> Launcher {
        Launcher::new()
    }
}

impl Launcher {
    /// A launcher with no tabs yet: add them with [`Launcher::list`] and
    /// [`Launcher::windows`]. The first one shows first.
    pub fn new() -> Launcher {
        Launcher {
            lists: Vec::new(),
            tabs: Vec::new(),
            tab: Tab::List(0),
            pick_when_loaded: None,
            query: String::new(),
            actions_of: None,
            windows: None,
            apps_by_id: HashMap::new(),
            results: Vec::new(),
            selected: 0,
            armed: None,
            scroll_to_selected: false,
            scroll_offset: 0.0,
            chosen: None,
            style: Style::default(),
            fallback_font: None,
            font: None,
            hide_query: false,
        }
    }

    /// Adds a tab with `list`.
    pub fn list(mut self, list: List) -> Launcher {
        self.tabs.push(Tab::List(self.lists.len()));
        self.lists.push(list);
        self.tab = self.tabs[0];
        self.items_changed();
        self
    }

    /// Adds the tab of open windows, shown when the compositor lists them.
    pub fn windows(mut self) -> Launcher {
        self.tabs.push(Tab::Windows);
        self.tab = self.tabs[0];
        self
    }

    /// Opens on the tab of list `index` (in the order the lists were added) instead of
    /// the first tab. Called after the tabs are added.
    pub fn starting_on_list(mut self, index: usize) -> Launcher {
        if index < self.lists.len() {
            self.tab = Tab::List(index);
        }
        self
    }

    /// Opens on the open windows, or on the first tab when the compositor does not list
    /// them. Called after the tabs are added.
    pub fn starting_on_windows(mut self) -> Launcher {
        if self.tabs.contains(&Tab::Windows) {
            self.tab = Tab::Windows;
        }
        self
    }

    /// The font for characters the built-in fonts lack; `fc-match` finds one when
    /// this is not set.
    pub fn with_fallback_font(mut self, face: Option<FontFace>) -> Launcher {
        self.fallback_font = face;
        self
    }

    /// The font to draw the text with instead of the built-in one, which still draws
    /// what it lacks. `find` is called before the first frame and waited for: start the
    /// search early, on another thread (see [`crate::find_font`]).
    pub fn with_font(mut self, find: impl FnOnce() -> Option<FontFace> + 'static) -> Launcher {
        self.font = Some(Box::new(find));
        self
    }

    /// Shows dots in the search field for what is typed, as for a password.
    pub fn hiding_the_query(mut self) -> Launcher {
        self.hide_query = true;
        self
    }

    pub fn with_style(mut self, style: Style) -> Launcher {
        self.style = style;
        self
    }

    /// What the user picked, once the view has exited.
    pub fn chosen(&self) -> Option<&Choice> {
        self.chosen.as_ref()
    }

    /// The item `choice` picked, if it picked one rather than the query.
    pub fn item(&self, choice: &Choice) -> Option<&Item> {
        self.lists.get(choice.list)?.items.get(choice.item?)
    }

    /// The list the current tab shows, if it shows one.
    fn current(&self) -> Option<(usize, &List)> {
        match self.tab {
            Tab::List(index) => self.lists.get(index).map(|list| (index, list)),
            Tab::Windows => None,
        }
    }

    /// After a list got its items: the windows find their apps, the results are redone.
    fn items_changed(&mut self) {
        self.apps_by_id.clear();
        for (list_index, list) in self.lists.iter().enumerate() {
            for (index, item) in list.items.iter().enumerate() {
                for app_id in &item.app_ids {
                    self.apps_by_id.entry(app_id.to_lowercase()).or_insert((list_index, index));
                }
            }
        }
        if let Some(windows) = self.windows.take() {
            self.windows = Some(self.window_list(windows.rows.into_iter().map(|row| row.window)));
        }
        self.refilter();
    }

    fn window_list(&self, windows: impl IntoIterator<Item = Window>) -> WindowList {
        let mut list = WindowList::default();
        for window in windows {
            let app = self.apps_by_id.get(&window.app_id.to_lowercase()).copied();
            // The app's name finds its windows too: "files" finds a Nautilus window.
            let app_name = app.map(|(list, item)| self.lists[list].items[item].title.as_str());
            let others = app_name.into_iter().chain([window.app_id.as_str()]);
            list.haystacks.push(Haystack::new(&window.title, others));
            list.weights.push(0.0);
            list.rows.push(WindowRow { window, app });
        }
        list
    }

    /// The query the current list is matched against.
    fn match_query(&self) -> &str {
        match self.current() {
            Some((_, list)) if list.match_first_word && self.actions_of.is_none() => {
                self.query.split_whitespace().next().unwrap_or("")
            }
            _ => &self.query,
        }
    }

    fn refilter(&mut self) {
        let query = self.match_query();
        self.results = match (self.tab, &self.actions_of) {
            (Tab::Windows, _) => match &self.windows {
                Some(list) => rank(query, &list.haystacks, &list.weights),
                None => Vec::new(),
            },
            (Tab::List(_), Some(actions)) => rank(query, &actions.haystacks, &actions.weights),
            (Tab::List(index), None) => match self.lists.get(index) {
                Some(list) => rank(query, &list.haystacks, &list.weights),
                None => Vec::new(),
            },
        };
        self.selected = 0;
        self.armed = None;
        self.scroll_to_selected = true;
    }

    /// The tabs there is something to show in.
    fn visible_tabs(&self) -> Vec<Tab> {
        let windows = self.windows.is_some();
        self.tabs.iter().copied().filter(|&tab| tab != Tab::Windows || windows).collect()
    }

    fn label(&self, tab: Tab) -> &str {
        match tab {
            Tab::List(index) => &self.lists[index].label,
            Tab::Windows => "Windows",
        }
    }

    /// The next tab (or the previous one), keeping the query.
    fn switch_tab(&mut self, ctx: &egui::Context, forward: bool) {
        let tabs = self.visible_tabs();
        if tabs.is_empty() {
            return;
        }
        let at = tabs.iter().position(|&tab| tab == self.tab).unwrap_or(0);
        let next = if forward { at + 1 } else { at + tabs.len() - 1 };
        self.set_tab(ctx, tabs[next % tabs.len()]);
    }

    fn set_tab(&mut self, ctx: &egui::Context, tab: Tab) {
        // The actions belong to their list; their query is not the one to search with.
        self.close_actions(ctx);
        if tab != self.tab {
            self.tab = tab;
            self.pick_when_loaded = None;
            if let Tab::List(index) = tab {
                self.lists[index].start_loading(ctx, FIRST_FRAME_WAIT);
            }
            self.refilter();
            self.cursor_to_end(ctx);
        }
    }

    /// The window in `row`, in the window tab.
    fn window_at(&self, row: usize) -> Option<WindowId> {
        let list = self.windows.as_ref().filter(|_| self.tab == Tab::Windows)?;
        Some(list.rows[*self.results.get(row)?].window.id)
    }

    /// What picking `row` (or the query, when the list takes it and nothing matches)
    /// stands for, in a list tab.
    fn choice(&self, row: usize, alternate: bool) -> Option<Choice> {
        let (list, items) = self.current()?;
        let (item, action) = match (self.results.get(row), &self.actions_of) {
            (Some(&index), Some(actions)) => (Some(actions.item), Some(index)),
            (Some(&index), None) => (Some(index), None),
            (None, _) if items.takes_query.is_some() && !self.query.trim().is_empty() => {
                (None, None)
            }
            (None, _) => return None,
        };
        Some(Choice { list, item, action, query: self.query.clone(), alternate })
    }

    /// Picks `row`, or arms it when it asks for a second Enter first.
    fn pick(&mut self, row: usize, alternate: bool) -> Flow {
        if let Some(window) = self.window_at(row) {
            return Flow::Activate(window);
        }
        let Some(choice) = self.choice(row, alternate) else { return Flow::Continue };
        let asks = choice.action.is_none()
            && choice
                .item
                .and_then(|item| self.current()?.1.items[item].confirm.as_ref())
                .is_some();
        if asks && self.armed != choice.item {
            self.selected = row;
            self.armed = choice.item;
            return Flow::Continue;
        }
        self.chosen = Some(choice);
        Flow::Launch
    }

    fn has_actions(&self, row: usize) -> bool {
        let Some((_, list)) = self.current() else { return false };
        self.actions_of.is_none()
            && self.results.get(row).is_some_and(|&index| !list.items[index].actions.is_empty())
    }

    /// Lists the actions of the item in `row`, with a new query.
    fn open_actions(&mut self, ctx: &egui::Context, row: usize) {
        if !self.has_actions(row) {
            return;
        }
        let Some((_, list)) = self.current() else { return };
        let item = self.results[row];
        let haystacks: Vec<Haystack> =
            list.items[item].actions.iter().map(|action| Haystack::new(action, [])).collect();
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
        self.armed = None;
        self.scroll_to_selected = true;
    }

    /// The title, detail and icon of the row showing `index` of the current tab.
    fn row_content(&self, index: usize) -> (&str, Option<&str>, Option<&TextureHandle>) {
        match (self.tab, &self.actions_of) {
            (Tab::Windows, _) => {
                let Some(windows) = &self.windows else { return ("", None, None) };
                let row = &windows.rows[index];
                let app = row.app.map(|(list, item)| (&self.lists[list], item));
                let app_name = app.map(|(list, item)| list.items[item].title.as_str());
                let app_name = app_name.unwrap_or(row.window.app_id.as_str());
                let icon = app.and_then(|(list, item)| list.icons[item].as_ref());
                // The app's name under the title, unless the title says no more than that.
                match row.window.title.as_str() {
                    "" => (app_name, None, icon),
                    title if title == app_name => (title, None, icon),
                    title => (title, Some(app_name), icon),
                }
            }
            (Tab::List(list), Some(actions)) => {
                let list = &self.lists[list];
                (&list.items[actions.item].actions[index], None, list.icons[actions.item].as_ref())
            }
            (Tab::List(list), None) => {
                let list = &self.lists[list];
                let item = &list.items[index];
                let detail = match &item.confirm {
                    Some(confirm) if self.armed == Some(index) => Some(confirm.as_str()),
                    _ => item.detail.as_deref(),
                };
                (&item.title, detail, list.icons[index].as_ref())
            }
        }
    }

    /// What the list says when it shows no rows.
    fn empty_message(&self) -> &str {
        match (self.tab, &self.actions_of) {
            (Tab::Windows, _) if self.windows.as_ref().is_none_or(|w| w.rows.is_empty()) => {
                "No open windows"
            }
            (Tab::Windows, _) => "No matching windows",
            (Tab::List(_), Some(_)) => "No matching actions",
            (Tab::List(index), None) => match self.lists.get(index) {
                Some(list) if !list.loaded => &list.loading_text,
                Some(List { takes_query: Some(message), .. }) if !self.query.trim().is_empty() => {
                    message
                }
                Some(list) => &list.no_match_text,
                None => "",
            },
        }
    }

    fn hint(&self) -> &str {
        match (self.tab, &self.actions_of) {
            (Tab::Windows, _) => "Search windows",
            (Tab::List(_), Some(_)) => "Search actions",
            (Tab::List(index), None) => self.lists.get(index).map_or("", |list| &list.hint),
        }
    }
}

impl View for Launcher {
    fn set_windows(&mut self, windows: Vec<Window>) {
        if !self.tabs.contains(&Tab::Windows) {
            return;
        }
        // Titles change all the time (a terminal's, say); the selection stays on its
        // window rather than jumping back to the top.
        let selected = self.window_at(self.selected);
        self.windows = Some(self.window_list(windows));
        if self.tab == Tab::Windows {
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
        ctx.set_visuals(style.theme.default_visuals());
        ctx.options_mut(|options| {
            options.input_options.line_scroll_speed = style.row_height * style.rows_per_notch;
        });
        ctx.add_font_provider(Arc::new(FallbackFonts::new(self.fallback_font.clone())));
        if let Some(face) = self.font.take().and_then(|find| find()) {
            fonts::install(ctx, &face);
        }
        // The first tab's list is read too when the launcher opens on another: the
        // windows take their apps' names and icons from it, and Tab gets back to it.
        // Not shown, it is not waited for; it reads while the shown one is waited for.
        let first = self.tabs.first().copied().filter(|&first| first != self.tab);
        let background = first.map(|first| (first, std::time::Duration::ZERO));
        let mut arrived = false;
        for (tab, wait) in background.into_iter().chain([(self.tab, FIRST_FRAME_WAIT)]) {
            if let Tab::List(index) = tab
                && let Some(list) = self.lists.get_mut(index)
            {
                arrived |= list.start_loading(ctx, wait);
            }
        }
        if arrived {
            self.items_changed();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) -> Flow {
        let style = self.style;
        let ctx = ui.ctx().clone();
        // The windows are told before the first frame when the compositor lists them.
        if self.tab == Tab::Windows
            && self.windows.is_none()
            && let Some(&first) = self.tabs.first()
        {
            self.set_tab(&ctx, first);
        }
        let mut arrived = false;
        for (index, list) in self.lists.iter_mut().enumerate() {
            arrived |= list.receive();
            list.load_icons(&ctx, style.icon_size);
            list.receive_icons(&ctx, index);
        }
        if arrived {
            self.items_changed();
        }
        if self.current().is_some_and(|(_, list)| list.loaded)
            && let Some(alternate) = self.pick_when_loaded.take()
        {
            let flow = self.pick(0, alternate);
            if flow != Flow::Continue {
                return flow;
            }
        }
        let page = ((ui.available_height() / style.row_height) as isize - 2).max(1);
        let (at_start, at_end) = self.cursor_at_edges(&ctx);
        let in_actions = self.actions_of.is_some();
        let query_empty = self.query.is_empty();
        let (previous_tab, next_tab, back, into) = ui.input_mut(|input| {
            // Shift+Tab first: a plain Tab pattern matches it too. Both are taken even
            // when they do nothing, so the field keeps the focus.
            let previous_tab = input.consume_key(Modifiers::SHIFT, Key::Tab);
            let next_tab = input.consume_key(Modifiers::NONE, Key::Tab);
            let back = in_actions
                && (input.consume_key(Modifiers::NONE, Key::Escape)
                    || (at_start && input.consume_key(Modifiers::NONE, Key::ArrowLeft))
                    || (query_empty && input.consume_key(Modifiers::NONE, Key::Backspace)));
            let into = !in_actions
                && at_end
                && !input.modifiers.shift
                && input.consume_key(Modifiers::NONE, Key::ArrowRight);
            (previous_tab, next_tab, back, into)
        });
        if previous_tab || next_tab {
            self.switch_tab(&ctx, next_tab);
        } else if back {
            self.close_actions(&ctx);
        } else if into {
            self.open_actions(&ctx, self.selected);
        }
        let (escape, shift_enter, enter, up, down, page_up, page_down) = ui.input_mut(|input| {
            (
                input.consume_key(Modifiers::NONE, Key::Escape),
                // Before Enter: a plain Enter pattern matches Shift+Enter too.
                input.consume_key(Modifiers::SHIFT, Key::Enter),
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
        if enter || shift_enter {
            if self.current().is_some_and(|(_, list)| !list.loaded) {
                self.pick_when_loaded = Some(shift_enter);
            } else {
                let flow = self.pick(self.selected, shift_enter);
                if flow != Flow::Continue {
                    return flow;
                }
            }
        }
        match (up, down, page_up, page_down) {
            (true, ..) => self.move_selection(-1),
            (_, true, ..) => self.move_selection(1),
            (_, _, true, _) => self.move_selection(-page),
            (_, _, _, true) => self.move_selection(page),
            _ => {}
        }

        // Rows clicked this frame: to pick, or to list the actions of.
        let mut clicked = None;
        let mut actions_clicked = None;
        let mut back_clicked = false;
        let mut tab_clicked = None;
        egui::Frame::new()
            .fill(style.background)
            .stroke(Stroke::new(1.0, style.border))
            .corner_radius(CornerRadius::same(style.corner_radius))
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let hint = self.hint().to_string();
                let field = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .id(field_id())
                        // Tab switches tabs; it must not move the focus off the field
                        // (egui does that before the view sees the key).
                        .lock_focus(true)
                        .password(self.hide_query)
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
                let tabs = self.visible_tabs();
                if tabs.len() > 1 {
                    ui.horizontal(|ui| {
                        for tab in tabs {
                            let mut label = RichText::new(format!(" {} ", self.label(tab)))
                                .font(FontId::monospace(style.title_size));
                            label = if tab == self.tab {
                                label.color(style.text).background_color(style.selected)
                            } else {
                                label.color(style.dim_text)
                            };
                            if ui.add(egui::Label::new(label).sense(CLICK_ONLY)).clicked() {
                                tab_clicked = Some(tab);
                            }
                        }
                    });
                    ui.add_space(8.0);
                }
                if let (Some(actions), Some((_, list))) = (&self.actions_of, self.current()) {
                    let back = ui.add(
                        egui::Label::new(
                            RichText::new(format!("‹ {}", list.items[actions.item].title))
                                .font(FontId::monospace(style.title_size))
                                .color(style.dim_text),
                        )
                        .sense(CLICK_ONLY),
                    );
                    back_clicked = back.clicked();
                    ui.add_space(4.0);
                }
                if self.results.is_empty() {
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(self.empty_message())
                                .font(FontId::monospace(style.title_size))
                                .color(style.dim_text),
                        )
                    });
                    return;
                }
                // Each list keeps its own scroll position, so the apps are where they
                // were when the actions are left, not scrolled down to again.
                let list = (self.tab, self.actions_of.as_ref().map(|list| list.item));
                let scrolled =
                    egui::ScrollArea::vertical().id_salt(list).auto_shrink(false).show(ui, |ui| {
                        for (row, &index) in self.results.iter().enumerate() {
                            let (title, detail, icon) = self.row_content(index);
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
        if let Some(tab) = tab_clicked {
            self.set_tab(&ctx, tab);
        } else if back_clicked {
            self.close_actions(&ctx);
        } else if let Some(row) = actions_clicked {
            self.selected = row;
            self.open_actions(&ctx, row);
        } else if let Some(row) = clicked {
            return self.pick(row, false);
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
            confirm: None,
        }
    }

    fn apps(items: Vec<Item>) -> Launcher {
        Launcher::new().list(List::new("Apps", items)).windows()
    }

    fn loading_apps(load: impl FnOnce() -> Vec<Item> + Send + 'static) -> Launcher {
        Launcher::new().list(List::loading("Apps", load)).windows()
    }

    /// The item and action picked from the first list.
    fn picked(launcher: &Launcher) -> Option<(usize, Option<usize>)> {
        let choice = launcher.chosen()?;
        assert_eq!(choice.list, 0);
        Some((choice.item?, choice.action))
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
        apps(vec![app("Files"), with_actions("Firefox", &["New Window", "New Private Window"])])
    }

    #[test]
    fn right_lists_the_actions_of_the_selected_app_and_the_query_filters_them() {
        let mut launcher = browser();
        let (_, flow) = press(
            &mut launcher,
            vec![text("fire"), key(Key::ArrowRight), text("priv"), key(Key::Enter)],
        );
        assert_eq!(flow, Flow::Launch);
        assert_eq!(picked(&launcher), Some((1, Some(1))));
    }

    #[test]
    fn right_arrow_at_the_end_of_the_query_lists_the_actions() {
        let mut launcher = browser();
        let (_, flow) =
            press(&mut launcher, vec![text("fire"), key(Key::ArrowRight), key(Key::Enter)]);
        assert_eq!(flow, Flow::Launch);
        assert_eq!(picked(&launcher), Some((1, Some(0))));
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
        assert_eq!(picked(&launcher), Some((1, None)));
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
        assert_eq!(picked(&launcher), Some((0, None)));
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
        let mut launcher = apps(vec![files, app("Firefox")]);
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
            assert_eq!(picked(&launcher), Some((1, None)));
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
        assert_eq!(picked(&launcher), Some((1, None)));
    }

    /// Tab or an arrow as the very first key came before the field had its focus lock,
    /// so egui moved the focus to a clickable row and what was typed next was lost.
    /// Every text drawn in a frame after typing `typed`.
    fn drawn_text(launcher: &mut Launcher, typed: &str) -> String {
        let (ctx, _) = press(launcher, vec![text(typed)]);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            launcher.ui(ui);
        });
        output.textures_delta.clear();
        fn collect(shape: &egui::Shape, into: &mut String) {
            match shape {
                egui::Shape::Text(text) => into.push_str(text.galley.text()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, into)),
                _ => {}
            }
        }
        let mut drawn = String::new();
        output.shapes.iter().for_each(|clipped| collect(&clipped.shape, &mut drawn));
        drawn
    }

    #[test]
    fn a_hidden_query_is_not_drawn() {
        assert!(drawn_text(&mut apps(vec![app("Files")]), "hunter2").contains("hunter2"));
        let mut hidden = apps(vec![app("Files")]).hiding_the_query();
        assert!(!drawn_text(&mut hidden, "hunter2").contains("hunter2"));
        assert_eq!(hidden.query, "hunter2");
    }

    /// A file that turns out not to be a font is left out: egui would panic on it.
    #[test]
    fn draws_with_the_configured_font_before_the_built_in_ones() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first_font = |font: Vec<u8>| {
            let path = dir.path().join("font.ttf");
            std::fs::write(&path, font).expect("write file");
            let mut launcher = apps(vec![app("Files")]).with_font(move || Some((path, 0)));
            let (ctx, flow) = press(&mut launcher, vec![text("fi")]);
            assert_eq!((flow, launcher.query.as_str()), (Flow::Continue, "fi"));
            ctx.fonts(|fonts| {
                fonts.definitions().families[&egui::FontFamily::Monospace].first().cloned()
            })
        };
        assert_eq!(first_font(fonts::tests::hack()).as_deref(), Some(fonts::OWN_FONT));
        assert_eq!(first_font(b"not really a font".to_vec()).as_deref(), Some("Hack"));
    }

    #[test]
    fn typing_after_tab_or_an_arrow_as_the_first_key_reaches_the_field() {
        for first in [Key::Tab, Key::ArrowDown, Key::ArrowUp] {
            let mut launcher = browser();
            let (_, flow) = press(&mut launcher, vec![key(first), text("fire"), key(Key::Enter)]);
            assert_eq!(launcher.query, "fire", "after {first:?}");
            assert_eq!(flow, Flow::Launch);
            assert_eq!(picked(&launcher), Some((1, None)));
        }
    }

    fn commands(names: &[&str]) -> List {
        List::new("Commands", names.iter().map(|name| Item::new(name)).collect())
            .matching_first_word()
            .taking_query("Enter runs it as typed")
    }

    #[test]
    fn tab_goes_through_the_tabs_in_the_order_they_were_added() {
        let mut launcher = Launcher::new()
            .list(List::new("Apps", vec![app("Files")]))
            .windows()
            .list(commands(&["ls"]));
        launcher.set_windows(vec![window(7, "~/src", "foot")]);
        let ctx = egui::Context::default();
        launcher.setup(&ctx);
        let mut seen = Vec::new();
        for frame in 0..4 {
            seen.push(launcher.tab);
            run_frame(&ctx, &mut launcher, frame as f64 * 0.1, vec![key(Key::Tab)]);
        }
        assert_eq!(seen, [Tab::List(0), Tab::Windows, Tab::List(1), Tab::List(0)]);
    }

    #[test]
    fn opens_on_the_tab_asked_for_and_still_reads_the_first_list() {
        let (read, was_read) = channel::<()>();
        let mut launcher = Launcher::new()
            .list(List::loading("Apps", move || {
                let _ = read.send(());
                vec![app("Files")]
            }))
            .list(commands(&["ls", "ping"]))
            .starting_on_list(1);
        let (_, flow) = press(&mut launcher, vec![text("pi"), key(Key::Enter)]);
        assert_eq!(flow, Flow::Launch);
        let choice = launcher.chosen().expect("picked");
        assert_eq!((choice.list, choice.item), (1, Some(1)));
        // The windows take their apps' names and icons from the first list.
        was_read.recv_timeout(std::time::Duration::from_secs(5)).expect("the apps are read");
    }

    #[test]
    fn opens_on_the_windows_only_when_the_compositor_lists_them() {
        let mut launcher = desktop().starting_on_windows();
        let (_, flow) = press(&mut launcher, vec![text("src"), key(Key::Enter)]);
        assert_eq!(flow, Flow::Activate(WindowId(7)));

        let mut launcher = browser().starting_on_windows();
        let (_, flow) = press(&mut launcher, vec![text("fire"), key(Key::Enter)]);
        assert_eq!(flow, Flow::Launch, "no window list: the apps instead");
        assert_eq!(picked(&launcher), Some((1, None)));
    }

    #[test]
    fn a_list_is_read_only_when_it_is_first_shown() {
        let (read, was_read) = channel::<()>();
        let mut launcher = Launcher::new().list(List::new("Apps", vec![app("Files")])).list(
            List::loading("Commands", move || {
                let _ = read.send(());
                vec![Item::new("ls")]
            }),
        );
        let (ctx, _) = press(&mut launcher, vec![text("x")]);
        assert!(was_read.try_recv().is_err(), "read before it was shown");
        run_frame(&ctx, &mut launcher, 1.0, vec![key(Key::Tab)]);
        was_read.recv_timeout(std::time::Duration::from_secs(5)).expect("read once shown");
    }

    #[test]
    fn the_first_word_finds_the_command_and_the_query_keeps_the_arguments() {
        let mut launcher = Launcher::new().list(commands(&["ls", "ping", "pinky"]));
        let (_, flow) = press(&mut launcher, vec![text("ping 1.1.1.1"), key(Key::Enter)]);
        assert_eq!(flow, Flow::Launch);
        let choice = launcher.chosen().expect("picked");
        assert_eq!((choice.item, choice.query.as_str()), (Some(1), "ping 1.1.1.1"));
    }

    #[test]
    fn enter_with_nothing_matching_takes_the_query_where_the_list_allows() {
        let mut launcher = Launcher::new().list(commands(&["ls"]));
        let (_, flow) = press(&mut launcher, vec![text("/opt/tool --x"), key(Key::Enter)]);
        assert_eq!(flow, Flow::Launch);
        let choice = launcher.chosen().expect("picked");
        assert_eq!((choice.item, choice.query.as_str()), (None, "/opt/tool --x"));

        let mut launcher = browser();
        let (_, flow) = press(&mut launcher, vec![text("zzz"), key(Key::Enter)]);
        assert_eq!(flow, Flow::Continue, "the apps take only what they list");
    }

    #[test]
    fn shift_enter_picks_the_other_way() {
        let mut launcher = Launcher::new().list(commands(&["htop"]));
        let (_, flow) =
            press(&mut launcher, vec![text("htop"), key_with(Key::Enter, Modifiers::SHIFT)]);
        assert_eq!(flow, Flow::Launch);
        assert!(launcher.chosen().expect("picked").alternate);
    }

    fn power() -> Launcher {
        let restart = Item { confirm: Some("Press Enter again".into()), ..Item::new("Restart") };
        Launcher::new().list(List::new("Power", vec![Item::new("Lock"), restart]))
    }

    #[test]
    fn what_asks_for_it_needs_a_second_enter() {
        let mut launcher = power();
        let (ctx, flow) = press(&mut launcher, vec![text("restart"), key(Key::Enter)]);
        assert_eq!(flow, Flow::Continue);
        assert_eq!(launcher.row_content(1).1, Some("Press Enter again"));
        assert_eq!(run_frame(&ctx, &mut launcher, 5.0, vec![key(Key::Enter)]), Flow::Launch);
        assert_eq!(launcher.chosen().and_then(|choice| choice.item), Some(1));

        let mut launcher = power();
        let (_, flow) = press(&mut launcher, vec![key(Key::Enter)]);
        assert_eq!(flow, Flow::Launch, "the rest needs one Enter");
    }

    #[test]
    fn moving_away_takes_the_first_enter_back() {
        let mut launcher = power();
        let (_, flow) = press(
            &mut launcher,
            vec![
                key(Key::ArrowDown),
                key(Key::Enter),
                key(Key::ArrowUp),
                key(Key::ArrowDown),
                key(Key::Enter),
            ],
        );
        assert_eq!(flow, Flow::Continue);
        assert_eq!(launcher.chosen(), None);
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
        let mut launcher = loading_apps(move || {
            let _ = released.recv();
            vec![Item { app_ids: vec!["org.gnome.Nautilus".into()], ..app("Files") }]
        });
        launcher.set_windows(vec![window(9, "Downloads", "org.gnome.Nautilus")]);
        let ctx = egui::Context::default();
        launcher.setup(&ctx);
        release.send(()).expect("the loader waits");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut time = 0.0;
        while !launcher.lists[0].loaded {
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
        let mut launcher = loading_apps(move || {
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
        assert_eq!(picked(&launcher), Some((1, None)));
    }

    /// Coming back from the actions, the list was scrolled from the top down to the
    /// selected app again, in sight, instead of being where it was.
    #[test]
    fn the_app_list_is_where_it_was_after_the_actions() {
        let mut items: Vec<Item> = (0..50).map(|i| app(&format!("App {i}"))).collect();
        items[40].actions = vec!["New Window".into()];
        let mut launcher = apps(items);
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
                confirm: None,
            })
            .collect();
        let mut launcher = apps(items);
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
