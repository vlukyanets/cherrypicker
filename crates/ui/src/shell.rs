//! The window: a layer-shell surface drawn with egui over EGL, fed with keyboard and
//! pointer input. Our own client code on the raw protocol bindings, no toolkit.

use std::ffi::c_void;
use std::fmt;
use std::os::fd::AsFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui_glow::glow;
use khronos_egl as egl;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child,
};
use wayland_egl::WlEglSurface;
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    self, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, KeyboardInteractivity, ZwlrLayerSurfaceV1,
};
use xkbcommon::xkb;

use crate::clipboard::{self, OfferTypes};
use crate::keys;

/// What the view wants after a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    /// Close the window.
    Exit,
    /// Close the window and hand focus on: an activation token is requested for the
    /// app about to start (see [`Exit::activation_token`]).
    Launch,
}

/// How the window ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exit {
    /// An xdg-activation token for the app the view launches, when the view returned
    /// [`Flow::Launch`] and the compositor gave one. Pass it to the app in
    /// `XDG_ACTIVATION_TOKEN` so the compositor focuses its window.
    pub activation_token: Option<String>,
}

/// The content of the window, drawn every frame.
pub trait View {
    /// Called once with the context before the first frame: styles, options, fonts.
    fn setup(&mut self, ctx: &egui::Context) {
        let _ = ctx;
    }

    fn ui(&mut self, ui: &mut egui::Ui) -> Flow;
}

/// Why the window could not be shown.
#[derive(Debug)]
pub struct ShellError {
    what: &'static str,
    cause: String,
}

impl ShellError {
    fn new(what: &'static str, cause: impl fmt::Display) -> ShellError {
        ShellError { what, cause: cause.to_string() }
    }
}

impl fmt::Display for ShellError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "could not {}: {}", self.what, self.cause)
    }
}

impl std::error::Error for ShellError {}

/// `EGL_PLATFORM_WAYLAND_KHR`.
const PLATFORM_WAYLAND: egl::Enum = 0x31D8;

/// Evdev codes of the paste shortcuts: Ctrl+V and Shift+Insert.
const KEY_V: u32 = 47;
const KEY_INSERT: u32 = 110;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// Shows `view` in a centred overlay of `width` × `height` logical pixels with exclusive
/// keyboard focus, until the view returns [`Flow::Exit`] or [`Flow::Launch`], or the
/// compositor closes it.
pub fn run(view: &mut dyn View, width: u32, height: u32) -> Result<Exit, ShellError> {
    let conn = Connection::connect_to_env()
        .map_err(|e| ShellError::new("connect to the Wayland compositor", e))?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)
        .map_err(|e| ShellError::new("read the Wayland globals", e))?;
    let qh = queue.handle();
    let compositor: WlCompositor =
        globals.bind(&qh, 4..=6, ()).map_err(|e| ShellError::new("bind wl_compositor", e))?;
    let layer_shell: ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ()).map_err(|e| {
        ShellError::new("bind the layer shell (the compositor must support wlr-layer-shell)", e)
    })?;
    // Without a seat there is no input, but the window can still be shown.
    // Version 8 brings axis_value120: wheel notches apart from pixel distances.
    let seat: Option<WlSeat> = globals.bind(&qh, 1..=9, ()).ok();
    let cursor_shape: Option<WpCursorShapeManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
    // Without it there is no paste, nothing else is lost.
    let data_manager: Option<WlDataDeviceManager> = globals.bind(&qh, 1..=3, ()).ok();
    let activation: Option<XdgActivationV1> = globals.bind(&qh, 1..=1, ()).ok();

    let mut state = State::new(cursor_shape, data_manager);
    state.seat = seat;
    let surface = compositor.create_surface(&qh, ());
    let layer = layer_shell.get_layer_surface(
        &surface,
        None,
        Layer::Overlay,
        "cherrypicker".into(),
        &qh,
        (),
    );
    layer.set_size(width, height);
    // On demand: the launcher has the keyboard while it is focused and gives it up when
    // another window is clicked (to copy something there, say), instead of taking every
    // key from every window. Before layer-shell version 4 only the exclusive grab exists.
    layer.set_keyboard_interactivity(if layer_shell.version() >= 4 {
        KeyboardInteractivity::OnDemand
    } else {
        KeyboardInteractivity::Exclusive
    });
    surface.commit();
    while state.size.is_none() && !state.closed {
        queue
            .blocking_dispatch(&mut state)
            .map_err(|e| ShellError::new("wait for the compositor", e))?;
    }
    let (mut logical_w, mut logical_h) = state.size.unwrap_or((width, height));
    if logical_w == 0 || logical_h == 0 {
        (logical_w, logical_h) = (width, height);
    }

    let mut gfx = Graphics::new(&conn, &surface, logical_w * state.scale, logical_h * state.scale)?;
    let ctx = egui::Context::default();
    view.setup(&ctx);
    // Work on other threads (icon loading) asks egui for a repaint; the waker gets the
    // loop out of `poll`. Delayed repaints (the cursor blink) need no waking: the loop
    // already sleeps until the delay from the frame's output.
    let waker = Arc::new(
        rustix::event::eventfd(
            0,
            rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
        )
        .map_err(|e| ShellError::new("create an eventfd", e))?,
    );
    let wake = Arc::clone(&waker);
    ctx.set_request_repaint_callback(move |info| {
        if info.delay.is_zero() {
            let _ = rustix::io::write(&*wake, &1u64.to_ne_bytes());
        }
    });
    let start = Instant::now();
    let mut applied_scale = state.scale;
    let mut repaint_at: Option<Instant> = Some(Instant::now());
    let mut exit = Exit::default();

    loop {
        queue
            .dispatch_pending(&mut state)
            .map_err(|e| ShellError::new("handle Wayland events", e))?;
        state.fire_key_repeat(Instant::now());
        if std::mem::take(&mut state.paste_requested)
            && let Some(offer) = &state.selection
            && let Some(text) = clipboard::read(&conn, offer).filter(|text| !text.is_empty())
        {
            state.events.push(egui::Event::Paste(text));
            state.dirty = true;
        }
        if state.closed {
            break;
        }
        if let Some((w, h)) = state.size.filter(|&(w, h)| w > 0 && h > 0) {
            (logical_w, logical_h) = (w, h);
        }
        if state.scale != applied_scale {
            applied_scale = state.scale;
            surface.set_buffer_scale(applied_scale as i32);
            state.dirty = true;
        }
        let due = repaint_at.is_some_and(|at| at <= Instant::now());
        // Wait for the compositor's frame callback: drawing faster than the display
        // refreshes only burns CPU (egui animations ask for a frame right away).
        if (state.dirty || due) && !state.frame_pending {
            state.dirty = false;
            let (pixel_w, pixel_h) = (logical_w * applied_scale, logical_h * applied_scale);
            gfx.resize(pixel_w, pixel_h);
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(logical_w as f32, logical_h as f32),
                )),
                time: Some(start.elapsed().as_secs_f64()),
                events: std::mem::take(&mut state.events),
                max_texture_side: Some(gfx.painter.max_texture_side()),
                ..Default::default()
            };
            input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point =
                Some(applied_scale as f32);
            let mut flow = Flow::Continue;
            let output = ctx.run_ui(input, |ui| flow = view.ui(ui));
            if flow == Flow::Exit {
                break;
            }
            if flow == Flow::Launch {
                // While the window still has focus: the token proves the user asked.
                exit.activation_token = activation.as_ref().and_then(|activation| {
                    request_token(&mut queue, &mut state, activation, &surface)
                });
                break;
            }
            // Ask for the next frame callback before the swap commits this frame.
            surface.frame(&qh, ());
            state.frame_pending = true;
            gfx.paint(
                &ctx,
                output.shapes,
                output.pixels_per_point,
                output.textures_delta,
                [pixel_w, pixel_h],
            )?;
            let delay = output
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .map(|viewport| viewport.repaint_delay);
            repaint_at = delay.and_then(|delay| Instant::now().checked_add(delay));
        }

        queue.flush().map_err(|e| ShellError::new("talk to the compositor", e))?;
        let dispatched = queue
            .dispatch_pending(&mut state)
            .map_err(|e| ShellError::new("handle Wayland events", e))?;
        if dispatched > 0 || (state.dirty && !state.frame_pending) {
            continue;
        }
        // While a frame callback is pending, the callback itself wakes the loop.
        let repaint_at = repaint_at.filter(|_| !state.frame_pending);
        let wake = [repaint_at, state.repeat_at()].into_iter().flatten().min();
        if let Some(guard) = queue.prepare_read() {
            let timeout = wake.map(|wake| wake.saturating_duration_since(Instant::now()));
            let (readable, woken) = wait(guard.connection_fd(), waker.as_fd(), timeout);
            if readable {
                // A spurious wakeup reads nothing; that is not an error.
                let _ = guard.read();
            }
            if woken {
                let mut counter = [0u8; 8];
                let _ = rustix::io::read(&*waker, &mut counter);
                state.dirty = true;
            }
        }
    }

    gfx.destroy();
    layer.destroy();
    surface.destroy();
    let _ = conn.flush();
    Ok(exit)
}

/// How long the compositor gets to answer a token request; the app starts anyway.
const TOKEN_TIMEOUT: Duration = Duration::from_millis(500);

fn request_token(
    queue: &mut wayland_client::EventQueue<State>,
    state: &mut State,
    activation: &XdgActivationV1,
    surface: &WlSurface,
) -> Option<String> {
    let token = activation.get_activation_token(&queue.handle(), ());
    if let (Some(serial), Some(seat)) = (state.input_serial, &state.seat) {
        token.set_serial(serial, seat);
    }
    token.set_surface(surface);
    token.commit();
    state.activation_token = None;
    let deadline = Instant::now() + TOKEN_TIMEOUT;
    while state.activation_token.is_none() && Instant::now() < deadline {
        if queue.flush().is_err() {
            break;
        }
        if let Some(guard) = queue.prepare_read() {
            let left = deadline.saturating_duration_since(Instant::now());
            let fd = guard.connection_fd();
            let mut fds = [rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN)];
            let timeout = rustix::event::Timespec {
                tv_sec: left.as_secs() as i64,
                tv_nsec: i64::from(left.subsec_nanos()),
            };
            let ready = rustix::event::poll(&mut fds, Some(&timeout)).is_ok_and(|ready| ready > 0);
            if ready {
                let _ = guard.read();
            }
        }
        if queue.dispatch_pending(state).is_err() {
            break;
        }
    }
    token.destroy();
    state.activation_token.take()
}

/// The scroll of one pointer frame for egui. A wheel sends both notches and a pixel
/// distance for the same motion; the notches win, and the view decides how far a notch
/// goes. Touchpads send only pixels.
fn wheel_delta(value120: i32, pixels: f64) -> Option<(egui::MouseWheelUnit, f32)> {
    if value120 != 0 {
        Some((egui::MouseWheelUnit::Line, value120 as f32 / 120.0))
    } else if pixels != 0.0 {
        Some((egui::MouseWheelUnit::Point, pixels as f32))
    } else {
        None
    }
}

/// Waits until the Wayland fd or the waker is readable, or the timeout passes (`None`
/// waits forever). Returns which of the two became readable.
fn wait(wayland: impl AsFd, waker: impl AsFd, timeout: Option<Duration>) -> (bool, bool) {
    let timeout = timeout.map(|timeout| rustix::event::Timespec {
        tv_sec: timeout.as_secs() as i64,
        tv_nsec: i64::from(timeout.subsec_nanos()),
    });
    let mut fds = [
        rustix::event::PollFd::new(&wayland, rustix::event::PollFlags::IN),
        rustix::event::PollFd::new(&waker, rustix::event::PollFlags::IN),
    ];
    if !rustix::event::poll(&mut fds, timeout.as_ref()).is_ok_and(|ready| ready > 0) {
        return (false, false);
    }
    let readable =
        |fd: &rustix::event::PollFd<'_>| fd.revents().contains(rustix::event::PollFlags::IN);
    (readable(&fds[0]), readable(&fds[1]))
}

struct Graphics {
    egl: egl::Instance<egl::Static>,
    display: egl::Display,
    context: egl::Context,
    surface: egl::Surface,
    window: WlEglSurface,
    painter: egui_glow::Painter,
    size: (u32, u32),
}

impl Graphics {
    fn new(
        conn: &Connection,
        wl_surface: &WlSurface,
        pixel_w: u32,
        pixel_h: u32,
    ) -> Result<Graphics, ShellError> {
        let egl = egl::Instance::new(egl::Static);
        // SAFETY: the display pointer comes from the live connection, which outlives
        // this EGL display (it is terminated in `destroy` before the connection drops).
        let display = unsafe {
            egl.get_platform_display(
                PLATFORM_WAYLAND,
                conn.backend().display_ptr().cast(),
                &[egl::ATTRIB_NONE],
            )
        }
        .map_err(|e| ShellError::new("open an EGL display", e))?;
        egl.initialize(display).map_err(|e| ShellError::new("initialise EGL", e))?;
        egl.bind_api(egl::OPENGL_ES_API).map_err(|e| ShellError::new("select OpenGL ES", e))?;
        let attributes = [
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::ALPHA_SIZE,
            8,
            egl::SURFACE_TYPE,
            egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_ES3_BIT,
            egl::NONE,
        ];
        let config = egl
            .choose_first_config(display, &attributes)
            .map_err(|e| ShellError::new("choose an EGL config", e))?
            .ok_or_else(|| {
                ShellError::new("choose an EGL config", "no RGBA8 OpenGL ES 3 config")
            })?;
        let context = egl
            .create_context(display, config, None, &[egl::CONTEXT_MAJOR_VERSION, 3, egl::NONE])
            .map_err(|e| ShellError::new("create an OpenGL ES 3 context", e))?;
        let window = WlEglSurface::new(wl_surface.id(), pixel_w as i32, pixel_h as i32)
            .map_err(|e| ShellError::new("create the EGL window", e))?;
        // SAFETY: `window` is a valid wl_egl_window and is kept alive in `Graphics`
        // until the EGL surface made from it is destroyed.
        let surface = unsafe {
            egl.create_window_surface(display, config, window.ptr() as egl::NativeWindowType, None)
        }
        .map_err(|e| ShellError::new("create the EGL surface", e))?;
        egl.make_current(display, Some(surface), Some(surface), Some(context))
            .map_err(|e| ShellError::new("activate the OpenGL context", e))?;
        // Never block in swap_buffers: frames are only drawn when something changed.
        let _ = egl.swap_interval(display, 0);
        // SAFETY: the context is current on this thread, as glow requires.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                egl.get_proc_address(name).map_or(std::ptr::null(), |f| f as *const c_void)
            })
        };
        let painter = egui_glow::Painter::new(Arc::new(gl), "", None, false)
            .map_err(|e| ShellError::new("set up the renderer", e))?;
        Ok(Graphics { egl, display, context, surface, window, painter, size: (pixel_w, pixel_h) })
    }

    fn resize(&mut self, pixel_w: u32, pixel_h: u32) {
        if self.size != (pixel_w, pixel_h) {
            self.window.resize(pixel_w as i32, pixel_h as i32, 0, 0);
            self.size = (pixel_w, pixel_h);
        }
    }

    fn paint(
        &mut self,
        ctx: &egui::Context,
        shapes: Vec<egui::epaint::ClippedShape>,
        pixels_per_point: f32,
        mut textures: egui::TexturesDelta,
        size: [u32; 2],
    ) -> Result<(), ShellError> {
        let primitives = ctx.tessellate(shapes, pixels_per_point);
        self.painter.clear(size, [0.0, 0.0, 0.0, 0.0]);
        self.painter.paint_and_update_textures(size, pixels_per_point, &primitives, &mut textures);
        self.egl
            .swap_buffers(self.display, self.surface)
            .map_err(|e| ShellError::new("present a frame", e))
    }

    fn destroy(mut self) {
        self.painter.destroy();
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_surface(self.display, self.surface);
        let _ = self.egl.destroy_context(self.display, self.context);
        let _ = self.egl.terminate(self.display);
    }
}

struct State {
    /// A frame was drawn and the compositor has not asked for the next one yet.
    frame_pending: bool,
    /// The size from the last configure, in logical pixels.
    size: Option<(u32, u32)>,
    scale: u32,
    closed: bool,
    dirty: bool,
    events: Vec<egui::Event>,
    modifiers: egui::Modifiers,
    pointer: egui::Pos2,
    /// Scrolling within the current `wl_pointer.frame`: wheel notches in 1/120ths
    /// and the distance in surface pixels (what touchpads send).
    scroll_value120: i32,
    scroll_pixels: f64,
    cursor_shape: Option<WpCursorShapeManagerV1>,
    seat: Option<WlSeat>,
    /// The serial of the last key or button press, for activation tokens.
    input_serial: Option<u32>,
    activation_token: Option<String>,
    data_manager: Option<WlDataDeviceManager>,
    data_device: Option<WlDataDevice>,
    /// What the clipboard holds now, as offered while we have keyboard focus.
    selection: Option<WlDataOffer>,
    paste_requested: bool,
    cursor_device: Option<WpCursorShapeDeviceV1>,
    xkb_context: xkb::Context,
    xkb_state: Option<xkb::State>,
    /// Repeats per second and the delay before the first repeat; 0 disables repeat.
    repeat_rate: u32,
    repeat_delay: Duration,
    /// The evdev code of the held key and when it repeats next.
    held: Option<(u32, Instant)>,
}

impl State {
    fn new(
        cursor_shape: Option<WpCursorShapeManagerV1>,
        data_manager: Option<WlDataDeviceManager>,
    ) -> State {
        State {
            frame_pending: false,
            size: None,
            scale: 1,
            closed: false,
            dirty: true,
            events: Vec::new(),
            modifiers: egui::Modifiers::NONE,
            pointer: egui::Pos2::ZERO,
            scroll_value120: 0,
            scroll_pixels: 0.0,
            cursor_shape,
            seat: None,
            input_serial: None,
            activation_token: None,
            data_manager,
            data_device: None,
            selection: None,
            paste_requested: false,
            cursor_device: None,
            xkb_context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            xkb_state: None,
            repeat_rate: 25,
            repeat_delay: Duration::from_millis(600),
            held: None,
        }
    }

    fn key(&mut self, code: u32, pressed: bool, repeat: bool) {
        let Some(xkb_state) = &self.xkb_state else { return };
        if let Some(key) = keys::physical(code) {
            self.events.push(egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat,
                modifiers: self.modifiers,
            });
        }
        let paste = (self.modifiers.ctrl && !self.modifiers.shift && code == KEY_V)
            || (self.modifiers.shift && !self.modifiers.ctrl && code == KEY_INSERT);
        if pressed && paste {
            self.paste_requested = true;
        }
        if pressed && !self.modifiers.ctrl && !self.modifiers.alt {
            let text = xkb_state.key_get_utf8(xkb::Keycode::new(code + 8));
            if !text.is_empty() && !text.chars().any(char::is_control) {
                self.events.push(egui::Event::Text(text));
            }
        }
        self.dirty = true;
    }

    fn repeat_at(&self) -> Option<Instant> {
        self.held.map(|(_, at)| at)
    }

    fn fire_key_repeat(&mut self, now: Instant) {
        let Some((code, at)) = self.held else { return };
        if at > now || self.repeat_rate == 0 {
            return;
        }
        self.key(code, true, true);
        let interval = Duration::from_secs(1) / self.repeat_rate;
        self.held = Some((code, (at + interval).max(now)));
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WlCompositor);

impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.frame_pending = false;
        }
    }
}
delegate_noop!(State: ignore ZwlrLayerShellV1);
delegate_noop!(State: ignore WpCursorShapeManagerV1);
delegate_noop!(State: ignore WpCursorShapeDeviceV1);
delegate_noop!(State: ignore WlDataDeviceManager);
delegate_noop!(State: ignore XdgActivationV1);

impl Dispatch<XdgActivationTokenV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            state.activation_token = Some(token);
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Selection { id } => {
                if let Some(old) = state.selection.take() {
                    old.destroy();
                }
                state.selection = id;
            }
            // Drag and drop is not supported; its offers are released at once.
            wl_data_device::Event::Enter { id: Some(offer), .. } => offer.destroy(),
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, OfferTypes::default()),
    ]);
}

impl Dispatch<WlDataOffer, OfferTypes> for State {
    fn event(
        _: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        types: &OfferTypes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && let Ok(mut types) = types.0.lock()
        {
            types.push(mime_type);
        }
    }
}

impl Dispatch<WlSurface, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_surface::Event::PreferredBufferScale { factor } = event {
            state.scale = factor.max(1) as u32;
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, width, height } => {
                layer.ack_configure(serial);
                state.size = Some((width, height));
                state.dirty = true;
            }
            zwlr_layer_surface_v1::Event::Closed => state.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(capabilities) } = event {
            if capabilities.contains(wl_seat::Capability::Keyboard) {
                seat.get_keyboard(qh, ());
                if state.data_device.is_none() {
                    state.data_device = state
                        .data_manager
                        .as_ref()
                        .map(|manager| manager.get_data_device(seat, qh, ()));
                }
            }
            if capabilities.contains(wl_seat::Capability::Pointer) {
                let pointer = seat.get_pointer(qh, ());
                state.cursor_device = state
                    .cursor_shape
                    .as_ref()
                    .map(|manager| manager.get_pointer(&pointer, qh, ()));
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                // SAFETY: the compositor hands over a keymap fd of `size` bytes, which is
                // exactly what xkbcommon maps here.
                let keymap = unsafe {
                    xkb::Keymap::new_from_fd(
                        &state.xkb_context,
                        fd,
                        size as usize,
                        xkb::KEYMAP_FORMAT_TEXT_V1,
                        xkb::KEYMAP_COMPILE_NO_FLAGS,
                    )
                };
                if let Ok(Some(keymap)) = keymap {
                    state.xkb_state = Some(xkb::State::new(&keymap));
                }
            }
            wl_keyboard::Event::Key { serial, key, state: WEnum::Value(key_state), .. } => {
                let pressed = key_state == wl_keyboard::KeyState::Pressed;
                if pressed {
                    state.input_serial = Some(serial);
                }
                state.key(key, pressed, false);
                if pressed {
                    let repeats = state.xkb_state.as_ref().is_some_and(|xkb_state| {
                        xkb_state.get_keymap().key_repeats(xkb::Keycode::new(key + 8))
                    });
                    if repeats && state.repeat_rate > 0 {
                        state.held = Some((key, Instant::now() + state.repeat_delay));
                    }
                } else if state.held.is_some_and(|(held, _)| held == key) {
                    state.held = None;
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                let Some(xkb_state) = &mut state.xkb_state else { return };
                xkb_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                let active =
                    |name: &str| xkb_state.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
                let ctrl = active(xkb::MOD_NAME_CTRL);
                state.modifiers = egui::Modifiers {
                    alt: active(xkb::MOD_NAME_ALT),
                    ctrl,
                    shift: active(xkb::MOD_NAME_SHIFT),
                    mac_cmd: false,
                    command: ctrl,
                };
                state.events.push(egui::Event::ModifiersChanged(state.modifiers));
                state.dirty = true;
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.repeat_rate = rate.max(0) as u32;
                state.repeat_delay = Duration::from_millis(delay.max(0) as u64);
            }
            wl_keyboard::Event::Leave { .. } => state.held = None,
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { serial, surface_x, surface_y, .. } => {
                if let Some(device) = &state.cursor_device {
                    device.set_shape(serial, wp_cursor_shape_device_v1::Shape::Default);
                }
                state.pointer = egui::pos2(surface_x as f32, surface_y as f32);
                state.events.push(egui::Event::PointerMoved(state.pointer));
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                state.pointer = egui::pos2(surface_x as f32, surface_y as f32);
                state.events.push(egui::Event::PointerMoved(state.pointer));
            }
            wl_pointer::Event::Leave { .. } => state.events.push(egui::Event::PointerGone),
            wl_pointer::Event::Button {
                serial, button, state: WEnum::Value(button_state), ..
            } => {
                if button_state == wl_pointer::ButtonState::Pressed {
                    state.input_serial = Some(serial);
                }
                let button = match button {
                    BTN_LEFT => egui::PointerButton::Primary,
                    BTN_RIGHT => egui::PointerButton::Secondary,
                    BTN_MIDDLE => egui::PointerButton::Middle,
                    _ => return,
                };
                state.events.push(egui::Event::PointerButton {
                    pos: state.pointer,
                    button,
                    pressed: button_state == wl_pointer::ButtonState::Pressed,
                    modifiers: state.modifiers,
                });
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                value,
                ..
            } => {
                state.scroll_pixels += value;
                return;
            }
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                value120,
            } => {
                state.scroll_value120 += value120;
                return;
            }
            // Before wl_pointer version 8, wheels report whole notches here.
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                discrete,
            } => {
                state.scroll_value120 += discrete * 120;
                return;
            }
            wl_pointer::Event::Frame => {
                let (value120, pixels) = (state.scroll_value120, state.scroll_pixels);
                (state.scroll_value120, state.scroll_pixels) = (0, 0.0);
                let Some((unit, delta)) = wheel_delta(value120, pixels) else { return };
                state.events.push(egui::Event::MouseWheel {
                    unit,
                    delta: egui::vec2(0.0, -delta),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: state.modifiers,
                });
            }
            _ => return,
        }
        state.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_notches_win_over_pixels() {
        assert_eq!(wheel_delta(120, 15.0), Some((egui::MouseWheelUnit::Line, 1.0)));
        assert_eq!(wheel_delta(-60, -7.5), Some((egui::MouseWheelUnit::Line, -0.5)));
        assert_eq!(wheel_delta(0, 3.25), Some((egui::MouseWheelUnit::Point, 3.25)));
        assert_eq!(wheel_delta(0, 0.0), None);
    }
}
