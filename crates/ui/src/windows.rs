//! The open windows, as the compositor lists them over wlr-foreign-toplevel-management
//! (niri, sway, Hyprland, labwc, Wayfire; not GNOME or KDE), for the window mode.

use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::{
    self, ZwlrForeignToplevelHandleV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::{
    self, ZwlrForeignToplevelManagerV1,
};

use crate::shell::State;

/// Names one open window while the launcher runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(pub(crate) u32);

/// An open window of some app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub id: WindowId,
    pub title: String,
    /// The app id the window reports (`firefox`, `org.gnome.Nautilus`); often the
    /// desktop file ID of its app without `.desktop`.
    pub app_id: String,
}

struct Toplevel {
    handle: ZwlrForeignToplevelHandleV1,
    title: String,
    app_id: String,
    /// The compositor has sent the window's first `done`: its title and app id are in.
    listed: bool,
}

/// The windows the compositor has told about so far.
#[derive(Default)]
pub(crate) struct Toplevels {
    list: Vec<Toplevel>,
    /// The list changed since the view last got it.
    pub(crate) changed: bool,
}

impl Toplevels {
    pub(crate) fn windows(&self) -> Vec<Window> {
        self.list
            .iter()
            .filter(|toplevel| toplevel.listed)
            .map(|toplevel| Window {
                id: WindowId(toplevel.handle.id().protocol_id()),
                title: toplevel.title.clone(),
                app_id: toplevel.app_id.clone(),
            })
            .collect()
    }

    pub(crate) fn handle(&self, id: WindowId) -> Option<&ZwlrForeignToplevelHandleV1> {
        self.list
            .iter()
            .map(|toplevel| &toplevel.handle)
            .find(|handle| handle.id().protocol_id() == id.0)
    }

    fn get(&mut self, handle: &ZwlrForeignToplevelHandleV1) -> Option<&mut Toplevel> {
        self.list.iter_mut().find(|toplevel| toplevel.handle == *handle)
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            state.toplevels.list.push(Toplevel {
                handle: toplevel,
                title: String::new(),
                app_id: String::new(),
                listed: false,
            });
        }
    }

    event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let toplevels = &mut state.toplevels;
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => {
                if let Some(toplevel) = toplevels.get(handle) {
                    toplevel.title = title;
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                if let Some(toplevel) = toplevels.get(handle) {
                    toplevel.app_id = app_id;
                }
            }
            // Changes come in batches that end with `done`.
            zwlr_foreign_toplevel_handle_v1::Event::Done => {
                if let Some(toplevel) = toplevels.get(handle) {
                    toplevel.listed = true;
                    toplevels.changed = true;
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                toplevels.list.retain(|toplevel| toplevel.handle != *handle);
                handle.destroy();
                toplevels.changed = true;
            }
            _ => {}
        }
    }
}
