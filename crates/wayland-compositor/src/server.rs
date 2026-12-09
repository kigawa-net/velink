//! Minimal Smithay Wayland server with XDG toplevels and SHM frame capture.
//!
//! Each committed toplevel buffer is copied into the shared window table and
//! served to the shell over the Unix socket protocol.

use std::collections::{HashMap, HashSet};
use std::io;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState, TouchSlot};
use smithay::input::Seat;
use smithay::input::keyboard::{FilterResult, KeyboardHandle, Keycode, XkbConfig};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent, PointerHandle,
};
use smithay::input::touch::{
    DownEvent as TouchDownEvent, MotionEvent as TouchMotionEvent, TouchHandle,
    UpEvent as TouchUpEvent,
};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::{wl_output, wl_seat, wl_shm};
use smithay::utils::{Point, Rectangle, Serial, Size, Transform};
use smithay::wayland::compositor::CompositorClientState as ClientCompositorState;
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::{
    X11Surface, X11Wm, XWayland, XWaylandClientData, XWaylandEvent, XwmHandler,
    xwm::{Reorder, ResizeEdge, WmWindowProperty, XwmId},
};
use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    input::{SeatHandler, SeatState},
};
use smithay::{
    delegate_compositor, delegate_data_device, delegate_output, delegate_seat, delegate_shm,
    delegate_text_input_manager, delegate_xdg_dialog, delegate_xdg_shell, delegate_xwayland_shell,
    reexports::wayland_server::{
        Client, Display, DisplayHandle, ListeningSocket,
        backend::{ClientData, ClientId, DisconnectReason},
        protocol::{wl_buffer, wl_callback::WlCallback, wl_surface::WlSurface},
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            CompositorClientState, CompositorHandler, CompositorState, Damage, SUBSURFACE_ROLE,
            SubsurfaceCachedState, with_states,
        },
        output::{OutputHandler, OutputManagerState},
        selection::SelectionHandler,
        selection::SelectionSource,
        selection::SelectionTarget,
        selection::data_device::{
            ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            request_data_device_client_selection, set_data_device_focus, set_data_device_selection,
        },
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            XdgToplevelSurfaceData,
            dialog::{XdgDialogHandler, XdgDialogState},
        },
        shm::{BufferData, ShmHandler, ShmState, with_buffer_contents},
        text_input::{TextInputManagerState, TextInputSeat},
    },
};
use wayland_protocols::xdg::shell::server::xdg_toplevel;

use crate::windows::{CompositorCommand, Shared};
use velink_ipc::PixelFormat;

#[derive(Default)]
struct ClientState {
    compositor: ClientCompositorState,
}
impl ClientData for ClientState {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

struct State {
    compositor: CompositorState,
    xdg: XdgShellState,
    shm: ShmState,
    seat_state: SeatState<Self>,
    seat: Seat<Self>,
    display_handle: DisplayHandle,
    clipboard: Arc<Mutex<String>>,
    clipboard_dirty: bool,
    keyboard: Option<KeyboardHandle<Self>>,
    pointer: PointerHandle<Self>,
    touch: Option<TouchHandle<Self>>,
    started: Instant,
    serial: u32,
    focused_window: Option<u64>,
    output: Output,
    _output_manager: OutputManagerState,
    data_device: DataDeviceState,
    _text_input: TextInputManagerState,
    xwayland_shell: XWaylandShellState,
    loop_handle: calloop::LoopHandle<'static, Self>,
    xwm: Option<X11Wm>,
    shared: Arc<Shared>,
    /// Maps a client surface to the window table entry it belongs to.
    surfaces: HashMap<WlSurface, u64>,
    toplevels: HashMap<u64, ToplevelSurface>,
    /// Child surfaces (xdg popups and subsurfaces) by window ID.
    children: HashMap<u64, WlSurface>,
    /// X11 window id → window table entry.
    x11_windows: HashMap<u32, u64>,
    /// X11 surfaces by window table entry.
    x11_surfaces: HashMap<u64, X11Surface>,
    /// First buffers committed before the X11 association was known.
    pending_x11_buffers:
        HashMap<WlSurface, smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer>,
    /// Last host clipboard generation announced to XWayland.
    x11_clipboard_generation: u64,
    /// Frame callbacks waiting for the next display tick.
    pending_frame_callbacks: Vec<(Instant, Option<u64>, WlCallback)>,
    /// Windows the shell is not showing. They keep their last frame but do
    /// not get copied or receive frame callbacks until shown again.
    hidden: HashSet<u64>,
    /// Most recent buffer per window. Smithay takes the buffer out of the
    /// surface state on commit, so keep a handle for deferred capture when a
    /// hidden window is shown again.
    last_buffers: HashMap<u64, wl_buffer::WlBuffer>,
    /// X11 override-redirect windows. Their flag can arrive after the
    /// wl_surface association, so remember it and convert on either event.
    x11_override: HashSet<u32>,
    /// Override-redirect surfaces whose parent is not registered yet.
    pending_x11_popups: Vec<(WlSurface, X11Surface)>,
}

impl State {
    fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn next_serial(&mut self) -> Serial {
        self.serial = self.serial.wrapping_add(1);
        Serial::from(self.serial)
    }

    fn surface_for(&self, window: u64) -> Option<WlSurface> {
        self.toplevels
            .get(&window)
            .map(|toplevel| toplevel.wl_surface().clone())
            .or_else(|| self.children.get(&window).cloned())
    }

    fn focus_window(&mut self, window: u64) {
        let Some(surface) = self.surface_for(window) else {
            return;
        };
        let serial = self.next_serial();
        if let Some(keyboard) = self.keyboard.clone() {
            keyboard.set_focus(self, Some(surface.clone()), serial);
        }
        if let Some(client) = surface.client() {
            set_data_device_focus(&self.display_handle, &self.seat, Some(client));
        }
        self.focused_window = Some(window);
    }

    /// Send an IME composition result to the window's text input.
    ///
    /// Keyboard focus already tracks text-input focus inside Smithay, so this
    /// only delivers to the surface the shell addressed. Windows without a
    /// text input silently ignore the events.
    fn commit_text(&mut self, window: u64, text: &str) {
        let Some(surface) = self.surface_for(window) else {
            return;
        };
        // The shell is the input method here, so there is no active
        // input-method instance and `done()` would no-op. Send `done` on the
        // instance directly; the serial only orders our own event batches.
        let serial: u32 = self.next_serial().into();
        self.seat
            .text_input()
            .with_focused_text_input(|input, focused| {
                if *focused == surface {
                    input.commit_string(Some(text.to_owned()));
                    input.done(serial);
                }
            });
    }

    /// Send IME preedit (uncommitted composition) to the window's text input.
    /// `cursor` is a byte offset into `text`.
    fn set_preedit(&mut self, window: u64, text: &str, cursor: u32) {
        let Some(surface) = self.surface_for(window) else {
            return;
        };
        let cursor = cursor.min(text.len() as u32) as i32;
        let serial: u32 = self.next_serial().into();
        self.seat
            .text_input()
            .with_focused_text_input(|input, focused| {
                if *focused == surface {
                    input.preedit_string(Some(text.to_owned()), cursor, cursor);
                    input.done(serial);
                }
            });
    }

    fn key(&mut self, window: u64, keycode: u32, pressed: bool) {
        if self.focused_window != Some(window) {
            self.focus_window(window);
        }
        let Some(keyboard) = self.keyboard.clone() else {
            return;
        };
        let time = self.time();
        let serial = self.next_serial();
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        keyboard.input::<(), _>(
            self,
            Keycode::new(keycode.saturating_add(8)),
            state,
            serial,
            time,
            |_, _, _| FilterResult::Forward,
        );
    }

    fn pointer_motion(&mut self, window: u64, x: f64, y: f64) {
        if self.focused_window != Some(window) {
            self.focus_window(window);
        }
        let Some(surface) = self.surface_for(window) else {
            return;
        };
        let time = self.time();
        let serial = self.next_serial();
        self.pointer.clone().motion(
            self,
            Some((surface, Point::from((0.0, 0.0)))),
            &MotionEvent {
                location: Point::from((x, y)),
                serial,
                time,
            },
        );
    }

    fn pointer_button(&mut self, window: u64, button: u32, pressed: bool, x: f64, y: f64) {
        self.pointer_motion(window, x, y);
        let time = self.time();
        let serial = self.next_serial();
        let state = if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        self.pointer.clone().button(
            self,
            &ButtonEvent {
                serial,
                time,
                button,
                state,
            },
        );
    }

    fn pointer_axis(&mut self, window: u64, x: f64, y: f64, vertical: f64, horizontal: f64) {
        self.pointer_motion(window, x, y);
        let mut frame = AxisFrame::new(self.time()).source(AxisSource::Wheel);
        if vertical != 0.0 {
            frame = frame.value(Axis::Vertical, vertical);
        }
        if horizontal != 0.0 {
            frame = frame.value(Axis::Horizontal, horizontal);
        }
        self.pointer.clone().axis(self, frame);
        self.pointer.clone().frame(self);
    }

    fn pointer_leave(&mut self, _window: u64) {
        let time = self.time();
        let serial = self.next_serial();
        self.pointer.clone().motion(
            self,
            None,
            &MotionEvent {
                location: Point::from((0.0, 0.0)),
                serial,
                time,
            },
        );
    }

    fn touch(&mut self, window: u64, slot: u32, phase: velink_ipc::TouchPhase, x: f64, y: f64) {
        use velink_ipc::TouchPhase;

        let Some(touch) = self.touch.clone() else {
            return;
        };
        let time = self.time();
        let serial = self.next_serial();
        let slot = TouchSlot::from(Some(slot));
        match phase {
            TouchPhase::Down | TouchPhase::Motion => {
                if phase == TouchPhase::Down && self.focused_window != Some(window) {
                    self.focus_window(window);
                }
                let Some(surface) = self.surface_for(window) else {
                    return;
                };
                let focus = Some((surface, Point::from((0.0, 0.0))));
                let location = Point::from((x, y));
                if phase == TouchPhase::Down {
                    touch.down(
                        self,
                        focus,
                        &TouchDownEvent {
                            slot,
                            location,
                            serial,
                            time,
                        },
                    );
                } else {
                    touch.motion(
                        self,
                        focus,
                        &TouchMotionEvent {
                            slot,
                            location,
                            time,
                        },
                    );
                }
                touch.frame(self);
            }
            TouchPhase::Up => {
                touch.up(self, &TouchUpEvent { slot, serial, time });
                touch.frame(self);
            }
            TouchPhase::Cancel => touch.cancel(self),
        }
    }

    /// Bind an XWayland surface to a window table entry. Called once the
    /// xwayland-shell serial associates the X11 window with its wl_surface.
    fn register_x11_surface(&mut self, wl_surface: WlSurface, surface: X11Surface) {
        let x11 = surface.window_id();
        if self.x11_windows.contains_key(&x11) {
            return;
        }
        // Override-redirect windows are menus, tooltips and dropdowns. They
        // are not toplevels: attach them to their transient parent as an
        // overlay instead of giving them a tab. XWayland may associate the
        // child before the parent, so keep it pending until the parent has a
        // window entry.
        if self.is_x11_override(&surface) {
            match self.x11_popup_parent(&surface) {
                Some(parent) => self.register_x11_popup(wl_surface, surface, parent),
                None => self.pending_x11_popups.push((wl_surface, surface)),
            }
            return;
        }
        let id = self.shared.open_window();
        self.bind_x11_surface(wl_surface, surface, id);
        self.flush_pending_x11_popups();
    }

    fn is_x11_override(&self, surface: &X11Surface) -> bool {
        surface.is_override_redirect() || self.x11_override.contains(&surface.window_id())
    }

    /// Parent window for an X11 override-redirect window. Most menus set a
    /// transient hint; tooltips often do not, so fall back to the focused
    /// X11 toplevel.
    fn x11_popup_parent(&self, surface: &X11Surface) -> Option<u64> {
        surface
            .is_transient_for()
            .and_then(|parent| self.x11_windows.get(&parent).copied())
            .or_else(|| {
                self.focused_window
                    .filter(|id| self.x11_surfaces.contains_key(id))
            })
    }

    fn register_x11_popup(&mut self, wl_surface: WlSurface, surface: X11Surface, parent: u64) {
        let (x, y) = self.x11_popup_offset(&surface, parent);
        let Some(id) = self.shared.open_popup(parent, x, y) else {
            return;
        };
        self.bind_x11_surface(wl_surface, surface, id);
    }

    fn bind_x11_surface(&mut self, wl_surface: WlSurface, surface: X11Surface, id: u64) {
        let x11 = surface.window_id();
        self.shared.set_title(id, &surface.title());
        self.surfaces.insert(wl_surface.clone(), id);
        self.x11_windows.insert(x11, id);
        self.output.enter(&wl_surface);
        self.x11_surfaces.insert(id, surface);
        // XWayland may have committed its first buffer before the serial
        // association reached us; take the buffer captured at commit time.
        if let Some(buffer) = self.pending_x11_buffers.remove(&wl_surface) {
            if let Ok(Some(captured)) = with_buffer_contents(&buffer, copy_shm) {
                self.shared.push_frame(
                    id,
                    captured.width,
                    captured.height,
                    captured.stride,
                    captured.format,
                    captured.pixels,
                );
                return;
            }
        }
        self.capture_current(&wl_surface, id);
    }

    /// Try to attach override-redirect windows that arrived before their
    /// parent. Repeats so nested submenus resolve in one pass.
    fn flush_pending_x11_popups(&mut self) {
        loop {
            let mut progress = false;
            let pending = std::mem::take(&mut self.pending_x11_popups);
            for (wl_surface, surface) in pending {
                if self.x11_windows.contains_key(&surface.window_id()) {
                    progress = true;
                    continue;
                }
                match self.x11_popup_parent(&surface) {
                    Some(parent) => {
                        self.register_x11_popup(wl_surface, surface, parent);
                        progress = true;
                    }
                    None => self.pending_x11_popups.push((wl_surface, surface)),
                }
            }
            if !progress {
                break;
            }
        }
    }

    /// Position of an X11 override-redirect window relative to its parent.
    fn x11_popup_offset(&self, surface: &X11Surface, parent: u64) -> (i32, i32) {
        let geometry = surface.geometry();
        match self.x11_surfaces.get(&parent) {
            Some(parent) => {
                let base = parent.geometry();
                (geometry.loc.x - base.loc.x, geometry.loc.y - base.loc.y)
            }
            None => (geometry.loc.x, geometry.loc.y),
        }
    }

    /// Copy a whole buffer into the window table.
    fn capture_buffer(&mut self, window_id: u64, buffer: &wl_buffer::WlBuffer) {
        if let Ok(Some(captured)) = with_buffer_contents(buffer, copy_shm) {
            self.shared.push_frame(
                window_id,
                captured.width,
                captured.height,
                captured.stride,
                captured.format,
                captured.pixels,
            );
        }
    }

    fn capture_current(&mut self, surface: &WlSurface, window_id: u64) {
        let buffer = with_states(surface, |states| {
            match states
                .cached_state
                .get::<smithay::wayland::compositor::SurfaceAttributes>()
                .current()
                .buffer
                .as_ref()
            {
                Some(smithay::wayland::compositor::BufferAssignment::NewBuffer(buffer)) => {
                    Some(buffer.clone())
                }
                _ => None,
            }
        });
        if let Some(buffer) = buffer {
            if let Ok(Some(captured)) = with_buffer_contents(&buffer, copy_shm) {
                self.shared.push_frame(
                    window_id,
                    captured.width,
                    captured.height,
                    captured.stride,
                    captured.format,
                    captured.pixels,
                );
            }
        }
    }

    fn fire_frame_callbacks(&mut self) {
        let now = Instant::now();
        let time = self.time();
        let mut index = 0;
        while index < self.pending_frame_callbacks.len() {
            let (due, window, _) = self.pending_frame_callbacks[index];
            if due > now {
                index += 1;
                continue;
            }
            if window.is_some_and(|id| self.hidden.contains(&id))
                && now.duration_since(due) < HIDDEN_FRAME_INTERVAL
            {
                // Throttle hidden clients to ~1 Hz instead of 60 Hz. Clients
                // that wait for the callback stay idle; ones that ignore it
                // cannot pile up an unbounded queue. Showing the window
                // releases everything at once.
                index += 1;
                continue;
            }
            let (_, _, callback) = self.pending_frame_callbacks.swap_remove(index);
            if callback.is_alive() {
                callback.done(time);
            }
        }
    }

    /// Replace the visible set. Newly shown windows get their latest buffer
    /// captured at once so the shell does not wait for the next client commit.
    fn show_windows(&mut self, windows: &[u64]) {
        let visible: HashSet<u64> = windows.iter().copied().collect();
        let mut shown = Vec::new();
        for id in &visible {
            if self.hidden.remove(id) {
                shown.push(*id);
            }
        }
        self.hidden = self
            .surfaces
            .values()
            .copied()
            .filter(|id| !visible.contains(id))
            .collect();
        for id in shown {
            let buffer = self.last_buffers.get(&id).cloned();
            if let Some(buffer) = buffer {
                self.capture_buffer(id, &buffer);
            }
        }
    }

    fn drop_windows(&mut self, removed: &[u64]) {
        self.surfaces.retain(|_, window| !removed.contains(window));
        self.hidden.retain(|id| !removed.contains(id));
        for id in removed {
            self.toplevels.remove(id);
            self.children.remove(id);
            self.x11_surfaces.remove(id);
        }
        self.x11_windows
            .retain(|_, window| !removed.contains(window));
        self.last_buffers.retain(|id, _| !removed.contains(id));
        self.x11_override
            .retain(|x11| self.x11_windows.contains_key(x11));
    }

    fn read_client_clipboard(&mut self) {
        // NA-16 audit: attribute the completed export to the focused
        // window's application when its policy is `ask`.
        let audit = self
            .focused_window
            .and_then(|window| self.shared.clipboard_rule_for_window(window))
            .filter(|(_, policy)| policy == "ask")
            .map(|(app, _)| app);
        for mime_type in [
            "text/plain;charset=utf-8",
            "text/plain",
            "UTF8_STRING",
            "STRING",
        ] {
            let Ok((reader, writer)) = UnixStream::pair() else {
                return;
            };
            if request_data_device_client_selection(
                &self.seat,
                mime_type.to_owned(),
                OwnedFd::from(writer),
            )
            .is_err()
            {
                continue;
            }
            let shared = Arc::clone(&self.shared);
            std::thread::spawn(move || {
                let mut reader = reader;
                let _ = reader.set_read_timeout(Some(Duration::from_secs(2)));
                let mut text = String::new();
                if reader.read_to_string(&mut text).is_ok() && !text.is_empty() {
                    if let Some(app) = &audit {
                        eprintln!(
                            "velink-compositor: clipboard ask export app={app} bytes={} via=wayland",
                            text.len()
                        );
                    }
                    shared.set_host_clipboard(text);
                }
            });
            return;
        }
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _: &wl_buffer::WlBuffer) {}
}
impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}
impl OutputHandler for State {}
impl ClientDndGrabHandler for State {}
impl ServerDndGrabHandler for State {}
impl SelectionHandler for State {
    type SelectionUserData = Arc<Mutex<String>>;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        if ty == SelectionTarget::Clipboard && source.is_some() {
            // NA-16: a `deny` app must not push clipboard text to the host.
            // Attribution is the focused window (the usual copy source).
            let allowed = self
                .focused_window
                .map(|window| self.shared.clipboard_allowed(window))
                .unwrap_or(true);
            if !allowed {
                return;
            }
            // The seat data is updated after this callback; read it from the
            // compositor loop instead of blocking here.
            self.clipboard_dirty = true;
        }
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        if !matches!(
            mime_type.as_str(),
            "text/plain" | "text/plain;charset=utf-8" | "UTF8_STRING" | "STRING"
        ) {
            return;
        }
        // NA-16: a `deny` paste target receives empty text, never the host
        // clipboard. `ask` targets bridge, with an audit line.
        let rule = self
            .focused_window
            .and_then(|window| self.shared.clipboard_rule_for_window(window));
        let allowed = rule
            .as_ref()
            .map(|(_, policy)| policy != "deny")
            .unwrap_or(true);
        let text = if allowed {
            user_data.lock().expect("clipboard mutex").clone()
        } else {
            String::new()
        };
        if allowed {
            if let Some((app, policy)) = &rule {
                if policy == "ask" {
                    eprintln!(
                        "velink-compositor: clipboard ask import app={app} bytes={} via=wayland",
                        text.len()
                    );
                }
            }
        }
        let mut file = std::fs::File::from(fd);
        let _ = file.write_all(text.as_bytes());
    }
}
impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}
impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let id = self.shared.open_window();
        self.surfaces.insert(surface.wl_surface().clone(), id);
        self.toplevels.insert(id, surface.clone());
        self.output.enter(surface.wl_surface());
        let title = toplevel_title(&surface);
        self.shared.set_title(id, &title);
        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Activated);
            state.size = Some(Size::new(1280, 800));
        });
        surface.send_configure();
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let parent = surface
            .get_parent_surface()
            .and_then(|surface| self.surfaces.get(&surface).copied());
        let Some(parent) = parent else {
            surface.send_popup_done();
            return;
        };
        let geometry = positioner.get_geometry();
        let Some(id) = self
            .shared
            .open_popup(parent, geometry.loc.x, geometry.loc.y)
        else {
            surface.send_popup_done();
            return;
        };
        self.surfaces.insert(surface.wl_surface().clone(), id);
        self.children.insert(id, surface.wl_surface().clone());
        self.output.enter(surface.wl_surface());
        surface.with_pending_state(|state| {
            state.geometry = geometry;
            state.positioner = positioner;
        });
        if surface.send_configure().is_err() {
            let removed = self.shared.remove_window(id);
            self.drop_windows(&removed);
        }
    }

    fn grab(&mut self, popup: PopupSurface, _seat: wl_seat::WlSeat, serial: Serial) {
        let Some(id) = self.surfaces.get(popup.wl_surface()).copied() else {
            return;
        };
        self.shared.set_grabbed(id, true);
        if let Some(keyboard) = self.keyboard.clone() {
            keyboard.set_focus(self, Some(popup.wl_surface().clone()), serial);
        }
        self.focused_window = Some(id);
    }

    fn reposition_request(&mut self, popup: PopupSurface, positioner: PositionerState, token: u32) {
        let geometry = positioner.get_geometry();
        if let Some(id) = self.surfaces.get(popup.wl_surface()).copied() {
            self.shared.move_popup(id, geometry.loc.x, geometry.loc.y);
        }
        popup.with_pending_state(|state| {
            state.geometry = geometry;
            state.positioner = positioner;
        });
        popup.send_repositioned(token);
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        let Some(id) = self.surfaces.get(surface.wl_surface()).copied() else {
            return;
        };
        let parent = self.shared.parent_of(id);
        let removed = self.shared.remove_window(id);
        self.drop_windows(&removed);
        if self.focused_window == Some(id) {
            self.focused_window = None;
            if let Some(parent) = parent {
                self.focus_window(parent);
            }
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.surfaces.get(surface.wl_surface()).copied() {
            self.shared.set_title(id, &toplevel_title(&surface));
        }
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        let Some(id) = self.surfaces.get(surface.wl_surface()).copied() else {
            return;
        };
        let parent = surface
            .parent()
            .and_then(|parent| self.surfaces.get(&parent).copied());
        self.shared.set_dialog_parent(id, parent);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.surfaces.get(surface.wl_surface()).copied() {
            let removed = self.shared.remove_window(id);
            self.drop_windows(&removed);
        }
    }
}
impl XdgDialogHandler for State {
    fn modal_changed(&mut self, toplevel: ToplevelSurface, is_modal: bool) {
        if let Some(id) = self.surfaces.get(toplevel.wl_surface()).copied() {
            self.shared.set_modal(id, is_modal);
        }
    }
}
impl XWaylandShellHandler for State {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell
    }

    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        self.register_x11_surface(wl_surface, surface);
    }
}
impl XwmHandler for State {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("X11 window manager is running")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_override.insert(window.window_id());
    }

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let id = self.x11_windows.get(&window.window_id()).copied();
        if let (Some(id), Some(parent)) = (id, window.is_transient_for()) {
            if let Some(parent) = self.x11_windows.get(&parent).copied() {
                // X11 transients (file pickers, alerts) belong to their parent.
                self.shared.set_dialog_parent(id, Some(parent));
            }
        }
        if let Err(error) = window.set_mapped(true) {
            eprintln!("velink-compositor: could not map X11 window: {error}");
        }
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_override.insert(window.window_id());
        // The association may have happened before the override flag was
        // known. Convert the existing tab entry into a popup overlay.
        let Some(id) = self.x11_windows.get(&window.window_id()).copied() else {
            return;
        };
        if self.shared.is_popup(id) {
            return;
        }
        let parent = window
            .is_transient_for()
            .and_then(|parent| self.x11_windows.get(&parent).copied())
            .or_else(|| {
                self.focused_window
                    .filter(|id| self.x11_surfaces.contains_key(id))
            });
        if let Some(parent) = parent {
            let (x, y) = self.x11_popup_offset(&window, parent);
            self.shared.make_popup(id, parent, x, y);
        }
        self.flush_pending_x11_popups();
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = self.x11_windows.get(&window.window_id()).copied() {
            self.shared.set_mapped(id, false);
        }
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = self.x11_windows.get(&window.window_id()).copied() {
            let removed = self.shared.remove_window(id);
            self.drop_windows(&removed);
        }
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _x: Option<i32>,
        _y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        if let (Some(width), Some(height)) = (w, h) {
            let width = width.clamp(64, 8192) as i32;
            let height = height.clamp(64, 8192) as i32;
            let _ = window.configure(Some(Rectangle::from_size(Size::new(width, height))));
        }
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _geometry: Rectangle<i32, smithay::utils::Logical>,
        _above: Option<u32>,
    ) {
        if !window.is_override_redirect() {
            return;
        }
        // Menus move themselves when the selection changes; keep the overlay
        // offset in sync without giving them a toplevel.
        let Some(id) = self.x11_windows.get(&window.window_id()).copied() else {
            return;
        };
        let Some(parent) = self.shared.parent_of(id) else {
            return;
        };
        let (x, y) = self.x11_popup_offset(&window, parent);
        self.shared.move_popup(id, x, y);
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if property != WmWindowProperty::Title {
            return;
        }
        if let Some(id) = self.x11_windows.get(&window.window_id()).copied() {
            self.shared.set_title(id, &window.title());
        }
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, selection: SelectionTarget) -> bool {
        selection == SelectionTarget::Clipboard
    }

    /// An X11 client asks for the clipboard: write what the compositor holds.
    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        if selection != SelectionTarget::Clipboard {
            return;
        }
        if !matches!(
            mime_type.as_str(),
            "text/plain" | "text/plain;charset=utf-8" | "UTF8_STRING" | "STRING"
        ) {
            return;
        }
        // NA-16: same deny rule as Wayland paste targets; `ask` logs.
        let rule = self
            .focused_window
            .and_then(|window| self.shared.clipboard_rule_for_window(window));
        let allowed = rule
            .as_ref()
            .map(|(_, policy)| policy != "deny")
            .unwrap_or(true);
        let text = if allowed {
            self.clipboard.lock().expect("clipboard mutex").clone()
        } else {
            String::new()
        };
        if allowed {
            if let Some((app, policy)) = &rule {
                if policy == "ask" {
                    eprintln!(
                        "velink-compositor: clipboard ask import app={app} bytes={} via=x11",
                        text.len()
                    );
                }
            }
        }
        let mut file = std::fs::File::from(fd);
        let _ = file.write_all(text.as_bytes());
    }

    /// An X11 client owns the clipboard now: read it and hand it to the host.
    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if selection != SelectionTarget::Clipboard {
            return;
        }
        // NA-16: a `deny` app must not push clipboard text to the host.
        // `ask` apps bridge with an audit line (app captured now, bytes
        // after the read completes).
        let rule = self
            .focused_window
            .and_then(|window| self.shared.clipboard_rule_for_window(window));
        let allowed = rule
            .as_ref()
            .map(|(_, policy)| policy != "deny")
            .unwrap_or(true);
        if !allowed {
            return;
        }
        let audit = rule
            .filter(|(_, policy)| policy == "ask")
            .map(|(app, _)| app);
        let mime = mime_types
            .iter()
            .find(|mime| mime.as_str() == "text/plain;charset=utf-8")
            .or_else(|| mime_types.iter().find(|mime| mime.as_str() == "text/plain"))
            .or_else(|| mime_types.first())
            .cloned();
        let Some(mime) = mime else {
            return;
        };
        let Ok((reader, writer)) = UnixStream::pair() else {
            return;
        };
        let handle = self.loop_handle.clone();
        let Some(xwm) = self.xwm.as_mut() else {
            return;
        };
        if xwm
            .send_selection(selection, mime, OwnedFd::from(writer), handle)
            .is_err()
        {
            return;
        }
        let shared = Arc::clone(&self.shared);
        thread::spawn(move || {
            let mut reader = reader;
            let _ = reader.set_read_timeout(Some(Duration::from_secs(2)));
            let mut data = Vec::new();
            let _ = reader.read_to_end(&mut data);
            if !data.is_empty() {
                if let Some(app) = &audit {
                    eprintln!(
                        "velink-compositor: clipboard ask export app={app} bytes={} via=x11",
                        data.len()
                    );
                }
                shared.set_host_clipboard(String::from_utf8_lossy(&data).into_owned());
            }
        });
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        _button: u32,
        _resize_edge: ResizeEdge,
    ) {
    }

    fn move_request(&mut self, _xwm: XwmId, _window: X11Surface, _button: u32) {}
}
impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(state) = client.get_data::<ClientState>() {
            &state.compositor
        } else if let Some(state) = client.get_data::<XWaylandClientData>() {
            &state.compositor_state
        } else {
            panic!("unknown client state")
        }
    }

    fn new_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
        let Some(parent_id) = self.surfaces.get(parent).copied() else {
            return;
        };
        let Some(id) = self.shared.open_popup(parent_id, 0, 0) else {
            return;
        };
        self.surfaces.insert(surface.clone(), id);
        self.children.insert(id, surface.clone());
        self.output.enter(surface);
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.pending_x11_buffers.remove(surface);
        self.pending_x11_popups
            .retain(|(pending, _)| pending != surface);
        if let Some(id) = self.surfaces.remove(surface) {
            let removed = self.shared.remove_window(id);
            self.drop_windows(&removed);
        }
    }

    fn commit(&mut self, surface: &WlSurface) {
        let window_id = self.surfaces.get(surface).copied();
        let (assignment, damage, scale, transform) = with_states(surface, |states| {
            let mut cache = states
                .cached_state
                .get::<smithay::wayland::compositor::SurfaceAttributes>();
            let attributes = cache.current();
            // Damage accumulates across commits; consume it so the next
            // commit only reports fresh rectangles.
            let damage = std::mem::take(&mut attributes.damage);
            let assignment = match attributes.buffer.as_ref() {
                Some(smithay::wayland::compositor::BufferAssignment::NewBuffer(buffer)) => {
                    BufferState::New(buffer.clone())
                }
                Some(smithay::wayland::compositor::BufferAssignment::Removed) => {
                    BufferState::Removed
                }
                None => BufferState::Unchanged,
            };
            (
                assignment,
                damage,
                attributes.buffer_scale,
                attributes.buffer_transform,
            )
        });

        if window_id.is_none() {
            if let BufferState::New(buffer) = &assignment {
                let is_x11 = with_states(surface, |states| {
                    states.role == Some(smithay::wayland::xwayland_shell::XWAYLAND_SHELL_ROLE)
                });
                if is_x11 {
                    // The X11 window is associated a moment after its first
                    // commit. Keep that buffer so the window is not blank
                    // until the next frame.
                    self.pending_x11_buffers
                        .insert(surface.clone(), buffer.clone());
                }
            }
        }
        if let Some(window_id) = window_id {
            if let BufferState::New(buffer) = &assignment {
                self.last_buffers.insert(window_id, buffer.clone());
            }
            // A hidden window keeps its last frame; skip the copy until the
            // shell shows it again (`show_windows` captures then).
            let hidden = self.hidden.contains(&window_id) && self.shared.has_frame(window_id);
            match assignment {
                BufferState::New(_) if hidden => {}
                BufferState::New(buffer) => {
                    let size = buffer_size(&buffer);
                    let needs_full = size.is_none_or(|(width, height)| {
                        transform != wl_output::Transform::Normal
                            || scale <= 0
                            || self.shared.needs_full_frame(window_id, width, height)
                    });
                    let region = if needs_full {
                        None
                    } else {
                        size.and_then(|(width, height)| {
                            damage_to_region(&damage, scale, width, height)
                        })
                    };
                    if let Ok(Some(captured)) = with_buffer_contents(&buffer, |ptr, len, data| {
                        copy_shm_region(ptr, len, data, region)
                    }) {
                        self.shared.push_frame_region(
                            window_id,
                            captured.width,
                            captured.height,
                            captured.stride,
                            captured.format,
                            captured.region_x,
                            captured.region_y,
                            captured.region_width,
                            captured.region_height,
                            captured.pixels,
                        );
                        let location = with_states(surface, |states| {
                            (states.role == Some(SUBSURFACE_ROLE)).then(|| {
                                states
                                    .cached_state
                                    .get::<SubsurfaceCachedState>()
                                    .current()
                                    .location
                            })
                        });
                        if let Some(location) = location {
                            self.shared.move_popup(window_id, location.x, location.y);
                        }
                    }
                }
                BufferState::Removed => self.shared.set_mapped(window_id, false),
                BufferState::Unchanged => {}
            }
        }

        // Do not let clients spin: deliver frame callbacks on the next
        // display tick instead of immediately after every commit.
        let due = Instant::now() + FRAME_INTERVAL;
        with_states(surface, |states| {
            for callback in states
                .cached_state
                .get::<smithay::wayland::compositor::SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                self.pending_frame_callbacks
                    .push((due, window_id, callback));
            }
        });

        // Takes the buffer into renderer state and releases the previous one.
        on_commit_buffer_handler::<Self>(surface);
    }
}
impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;
    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }
    fn focus_changed(&mut self, _: &smithay::input::Seat<Self>, _: Option<&WlSurface>) {}
    fn cursor_image(&mut self, _: &smithay::input::Seat<Self>, image: CursorImageStatus) {
        let name = match image {
            CursorImageStatus::Hidden => "none",
            CursorImageStatus::Named(icon) => icon.name(),
            _ => "default",
        };
        self.shared.set_cursor(name);
    }
}

enum BufferState {
    New(wl_buffer::WlBuffer),
    Removed,
    Unchanged,
}

/// Display tick used to pace client frame callbacks (~60 Hz).
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// Hidden windows still get frame callbacks, but only this often.
const HIDDEN_FRAME_INTERVAL: Duration = Duration::from_millis(1000);

struct CapturedFrame {
    /// Full surface size in pixels.
    width: u32,
    height: u32,
    /// Row stride of the client buffer, not of the captured payload.
    stride: u32,
    format: PixelFormat,
    region_x: u32,
    region_y: u32,
    region_width: u32,
    region_height: u32,
    /// Tightly packed pixels of the region (`region_width * 4` per row).
    pixels: Vec<u8>,
}

/// Damaged rectangle in buffer pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DamageRegion {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// Buffer size without copying pixels. `None` for non-SHM buffers.
fn buffer_size(buffer: &wl_buffer::WlBuffer) -> Option<(u32, u32)> {
    with_buffer_contents(buffer, |_, _, data| {
        (data.width > 0 && data.height > 0).then_some((data.width as u32, data.height as u32))
    })
    .ok()
    .flatten()
}

/// Union of the client damage rectangles, clamped to the buffer.
///
/// `Damage::Surface` is in surface coordinates, so it is scaled into buffer
/// pixels. `None` means "no usable damage": the caller must send a full frame.
fn damage_to_region(
    damage: &[Damage],
    scale: i32,
    width: u32,
    height: u32,
) -> Option<DamageRegion> {
    let scale = i64::from(scale.max(1));
    let mut min_x = i64::MAX;
    let mut min_y = i64::MAX;
    let mut max_x = i64::MIN;
    let mut max_y = i64::MIN;
    for rect in damage {
        let (x, y, w, h) = match rect {
            Damage::Buffer(rect) => (
                i64::from(rect.loc.x),
                i64::from(rect.loc.y),
                i64::from(rect.size.w),
                i64::from(rect.size.h),
            ),
            Damage::Surface(rect) => (
                i64::from(rect.loc.x) * scale,
                i64::from(rect.loc.y) * scale,
                i64::from(rect.size.w) * scale,
                i64::from(rect.size.h) * scale,
            ),
        };
        if w <= 0 || h <= 0 {
            continue;
        }
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x.saturating_add(w));
        max_y = max_y.max(y.saturating_add(h));
    }
    if min_x == i64::MAX {
        return None;
    }
    let x = min_x.max(0);
    let y = min_y.max(0);
    let max_x = max_x.min(i64::from(width));
    let max_y = max_y.min(i64::from(height));
    if max_x <= x || max_y <= y {
        return None;
    }
    Some(DamageRegion {
        x: x as u32,
        y: y as u32,
        width: (max_x - x) as u32,
        height: (max_y - y) as u32,
    })
}

fn copy_shm(ptr: *const u8, len: usize, data: BufferData) -> Option<CapturedFrame> {
    copy_shm_region(ptr, len, data, None)
}

/// Copy one region of a client buffer, tightly packed.
///
/// `region` is in buffer pixels; `None` copies the whole surface. Only the
/// damaged rows are read, so an idle window does not memcpy its full frame.
fn copy_shm_region(
    ptr: *const u8,
    len: usize,
    data: BufferData,
    region: Option<DamageRegion>,
) -> Option<CapturedFrame> {
    if data.width <= 0 || data.height <= 0 || data.stride <= 0 {
        return None;
    }
    let format = match data.format {
        wl_shm::Format::Argb8888 => PixelFormat::Argb8888,
        wl_shm::Format::Xrgb8888 => PixelFormat::Xrgb8888,
        _ => return None,
    };
    let width = data.width as u32;
    let height = data.height as u32;
    let stride = data.stride as usize;
    if stride < width as usize * 4 {
        return None;
    }
    let offset = usize::try_from(data.offset).ok()?;
    let size = stride.checked_mul(data.height as usize)?;
    // The callback hands out the whole pool, not this buffer's slice. A
    // client with several buffers in one pool (foot does this) stores pixels
    // after this offset; ignoring it captures the unused prefix.
    if offset.checked_add(size)? > len || size > 256 * 1024 * 1024 {
        return None;
    }
    let region = match region {
        Some(region)
            if region.width > 0
                && region.height > 0
                && region.x.checked_add(region.width)? <= width
                && region.y.checked_add(region.height)? <= height =>
        {
            region
        }
        Some(_) => return None,
        None => DamageRegion {
            x: 0,
            y: 0,
            width,
            height,
        },
    };
    let row_bytes = (region.width as usize).checked_mul(4)?;
    let mut pixels = Vec::with_capacity(row_bytes.checked_mul(region.height as usize)?);
    // Smithay exposes the mapped SHM pointer only for the duration of this
    // callback. Copy immediately; never retain or dereference it afterwards.
    for row in 0..region.height as usize {
        let start = offset
            .checked_add((region.y as usize + row).checked_mul(stride)?)?
            .checked_add((region.x as usize).checked_mul(4)?)?;
        let end = start.checked_add(row_bytes)?;
        if end > len {
            return None;
        }
        // SAFETY: `start..end` was checked against the pool length above.
        let row = unsafe { std::slice::from_raw_parts(ptr.add(start), row_bytes) };
        pixels.extend_from_slice(row);
    }
    Some(CapturedFrame {
        width,
        height,
        stride: data.stride as u32,
        format,
        region_x: region.x,
        region_y: region.y,
        region_width: region.width,
        region_height: region.height,
        pixels,
    })
}

fn toplevel_title(surface: &ToplevelSurface) -> String {
    with_states(surface.wl_surface(), |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|data| data.lock().ok()?.title.clone())
            .unwrap_or_default()
    })
}

delegate_compositor!(State);
delegate_seat!(State);
delegate_text_input_manager!(State);
delegate_xdg_shell!(State);
delegate_xdg_dialog!(State);
delegate_xwayland_shell!(State);
delegate_shm!(State);
delegate_output!(State);
delegate_data_device!(State);

/// Start the Wayland server on a background thread and return its display name.
///
/// The display is bound before this function returns, so callers can launch
/// clients with `WAYLAND_DISPLAY` pointing at the returned name.
pub fn spawn(shared: Arc<Shared>, socket_name: Option<&str>) -> io::Result<String> {
    let (ready_tx, ready_rx) = mpsc::channel();
    let name = socket_name.map(str::to_owned);
    let thread_shared = Arc::clone(&shared);
    thread::Builder::new()
        .name("velink-wayland".to_owned())
        .spawn(move || {
            if let Err(error) = run(name, thread_shared, ready_tx) {
                eprintln!("velink-compositor: Wayland loop stopped: {error}");
            }
        })
        .map_err(io::Error::other)?;

    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(name)) => {
            shared.set_wayland_display(&name);
            Ok(name)
        }
        Ok(Err(error)) => Err(error),
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Wayland display did not start",
        )),
    }
}

fn run(
    socket_name: Option<String>,
    shared: Arc<Shared>,
    ready: Sender<io::Result<String>>,
) -> io::Result<()> {
    let mut display: Display<State> = Display::new().map_err(io::Error::other)?;
    let handle = display.handle();
    let mut seat_state = SeatState::new();
    let mut seat = seat_state.new_wl_seat(&handle, "velink");
    let keyboard = match seat.add_keyboard(XkbConfig::default(), 200, 25) {
        Ok(keyboard) => Some(keyboard),
        Err(error) => {
            eprintln!("velink-compositor: keyboard unavailable: {error}");
            None
        }
    };
    let pointer = seat.add_pointer();
    let touch = Some(seat.add_touch());
    let output = Output::new(
        "velink-0".to_owned(),
        PhysicalProperties {
            size: (300, 200).into(),
            subpixel: Subpixel::Unknown,
            make: "Velink".to_owned(),
            model: "Virtual Display".to_owned(),
        },
    );
    output.create_global::<State>(&handle);
    let mode = Mode {
        size: (1280, 800).into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        Some(Scale::Integer(1)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    let output_manager = OutputManagerState::new_with_xdg_output::<State>(&handle);
    let data_device = DataDeviceState::new::<State>(&handle);
    XdgDialogState::new::<State>(&handle);
    let xwayland_shell = XWaylandShellState::new::<State>(&handle);
    let mut event_loop =
        calloop::EventLoop::<'static, State>::try_new().map_err(io::Error::other)?;
    let loop_handle = event_loop.handle();
    match XWayland::spawn(
        &handle,
        None,
        std::iter::empty::<(String, String)>(),
        true,
        std::process::Stdio::null(),
        std::process::Stdio::null(),
        |_| {},
    ) {
        Ok((xwayland, xwayland_client)) => {
            let wm_handle = loop_handle.clone();
            if let Err(error) =
                loop_handle.insert_source(xwayland, move |event, _, state| match event {
                    XWaylandEvent::Ready {
                        x11_socket,
                        display_number,
                    } => {
                        state.shared.set_x11_display(display_number);
                        match X11Wm::start_wm(
                            wm_handle.clone(),
                            x11_socket,
                            xwayland_client.clone(),
                        ) {
                            Ok(wm) => state.xwm = Some(wm),
                            Err(error) => {
                                eprintln!("velink-compositor: X11 window manager failed: {error}");
                            }
                        }
                    }
                    XWaylandEvent::Error => {
                        eprintln!("velink-compositor: XWayland failed to start");
                    }
                })
            {
                eprintln!("velink-compositor: could not watch XWayland: {error}");
            }
        }
        Err(error) => {
            eprintln!("velink-compositor: XWayland unavailable: {error}");
        }
    }
    let clipboard = Arc::new(Mutex::new(String::new()));
    let mut state = State {
        compositor: CompositorState::new::<State>(&handle),
        xdg: XdgShellState::new::<State>(&handle),
        shm: ShmState::new::<State>(&handle, vec![]),
        seat_state,
        seat,
        display_handle: handle.clone(),
        clipboard,
        clipboard_dirty: false,
        keyboard,
        pointer,
        touch,
        started: Instant::now(),
        serial: 0,
        focused_window: None,
        output,
        _output_manager: output_manager,
        data_device,
        _text_input: TextInputManagerState::new::<State>(&handle),
        xwayland_shell,
        loop_handle,
        xwm: None,
        shared,
        surfaces: HashMap::new(),
        toplevels: HashMap::new(),
        children: HashMap::new(),
        x11_windows: HashMap::new(),
        x11_surfaces: HashMap::new(),
        pending_x11_buffers: HashMap::new(),
        x11_clipboard_generation: 0,
        pending_frame_callbacks: Vec::new(),
        hidden: HashSet::new(),
        last_buffers: HashMap::new(),
        x11_override: HashSet::new(),
        pending_x11_popups: Vec::new(),
    };
    let socket = match socket_name.as_deref() {
        Some(name) => ListeningSocket::bind(name),
        None => ListeningSocket::bind_auto("velink", 1..32),
    };
    let socket = match socket.map_err(io::Error::other) {
        Ok(socket) => socket,
        Err(error) => {
            let _ = ready.send(Err(io::Error::new(error.kind(), error.to_string())));
            return Err(error);
        }
    };
    let display_name = socket
        .socket_name()
        .ok_or_else(|| io::Error::other("Wayland socket has no name"))?
        .to_string_lossy()
        .into_owned();
    let _ = ready.send(Ok(display_name));

    loop {
        if let Some(stream) = socket.accept().map_err(io::Error::other)? {
            display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
                .map_err(io::Error::other)?;
        }
        display
            .dispatch_clients(&mut state)
            .map_err(io::Error::other)?;
        event_loop
            .dispatch(Duration::ZERO, &mut state)
            .map_err(io::Error::other)?;
        state.fire_frame_callbacks();
        if state.clipboard_dirty {
            state.clipboard_dirty = false;
            state.read_client_clipboard();
        }
        // A Wayland client (including the shell's host clipboard sync) owns
        // the clipboard: make it available to X11 clients too.
        let (host_generation, _) = state.shared.host_clipboard();
        if host_generation != state.x11_clipboard_generation {
            state.x11_clipboard_generation = host_generation;
            if let Some(xwm) = state.xwm.as_mut() {
                let _ = xwm.new_selection(
                    SelectionTarget::Clipboard,
                    Some(vec![
                        "text/plain;charset=utf-8".to_owned(),
                        "text/plain".to_owned(),
                        "UTF8_STRING".to_owned(),
                        "STRING".to_owned(),
                    ]),
                );
            }
        }

        for command in state.shared.drain_commands() {
            match command {
                CompositorCommand::SetClipboard { text } => {
                    *state.clipboard.lock().expect("clipboard mutex") = text;
                    set_data_device_selection::<State>(
                        &state.display_handle,
                        &state.seat,
                        vec![
                            "text/plain;charset=utf-8".to_owned(),
                            "text/plain".to_owned(),
                            "UTF8_STRING".to_owned(),
                            "STRING".to_owned(),
                        ],
                        Arc::clone(&state.clipboard),
                    );
                    // Let X11 clients paste what Wayland clients copied.
                    if let Some(xwm) = state.xwm.as_mut() {
                        let _ = xwm.new_selection(
                            SelectionTarget::Clipboard,
                            Some(vec![
                                "text/plain;charset=utf-8".to_owned(),
                                "text/plain".to_owned(),
                                "UTF8_STRING".to_owned(),
                                "STRING".to_owned(),
                            ]),
                        );
                    }
                }
                CompositorCommand::Resize {
                    window,
                    width,
                    height,
                } => {
                    let width = width.clamp(64, 8192) as i32;
                    let height = height.clamp(64, 8192) as i32;
                    if let Some(toplevel) = state.toplevels.get(&window).cloned() {
                        toplevel.with_pending_state(|pending| {
                            pending.size = Some(Size::new(width, height));
                        });
                        toplevel.send_configure();
                    } else if let Some(surface) = state.x11_surfaces.get(&window).cloned() {
                        let _ =
                            surface.configure(Some(Rectangle::from_size(Size::new(width, height))));
                    }
                }
                CompositorCommand::Close { window } => {
                    if let Some(toplevel) = state.toplevels.get(&window).cloned() {
                        toplevel.send_close();
                    } else if let Some(surface) = state.x11_surfaces.get(&window).cloned() {
                        let _ = surface.close();
                    }
                }
                CompositorCommand::Focus { window } => state.focus_window(window),
                CompositorCommand::Text { window, text } => {
                    state.commit_text(window, &text);
                }
                CompositorCommand::Preedit {
                    window,
                    text,
                    cursor,
                } => state.set_preedit(window, &text, cursor),
                CompositorCommand::Key {
                    window,
                    keycode,
                    pressed,
                } => state.key(window, keycode, pressed),
                CompositorCommand::PointerMotion { window, x, y } => {
                    state.pointer_motion(window, x, y);
                }
                CompositorCommand::PointerButton {
                    window,
                    button,
                    pressed,
                    x,
                    y,
                } => state.pointer_button(window, button, pressed, x, y),
                CompositorCommand::PointerAxis {
                    window,
                    x,
                    y,
                    vertical,
                    horizontal,
                } => state.pointer_axis(window, x, y, vertical, horizontal),
                CompositorCommand::Touch {
                    window,
                    slot,
                    phase,
                    x,
                    y,
                } => state.touch(window, slot, phase, x, y),
                CompositorCommand::PointerLeave { window } => state.pointer_leave(window),
                CompositorCommand::SetVisible { windows } => state.show_windows(&windows),
            }
        }

        display.flush_clients().map_err(io::Error::other)?;
        // Avoid spinning while still servicing socket clients promptly.
        thread::sleep(Duration::from_millis(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::Shared;

    #[test]
    fn copy_shm_reads_the_buffer_at_its_pool_offset() {
        let mut pool = [0u8; 32];
        for (index, byte) in pool[8..16].iter_mut().enumerate() {
            *byte = index as u8 + 1;
        }
        let data = BufferData {
            offset: 8,
            width: 2,
            height: 1,
            stride: 8,
            format: wl_shm::Format::Xrgb8888,
        };
        let captured = copy_shm(pool.as_ptr(), pool.len(), data).expect("captured");
        assert_eq!(captured.pixels, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(captured.width, 2);
        assert_eq!(captured.stride, 8);
    }

    #[test]
    fn copy_shm_region_packs_only_the_damaged_rows() {
        let mut pool = [0u8; 64];
        for (index, byte) in pool.iter_mut().enumerate() {
            *byte = index as u8;
        }
        let data = BufferData {
            offset: 0,
            width: 4,
            height: 2,
            stride: 16,
            format: wl_shm::Format::Xrgb8888,
        };
        let captured = copy_shm_region(
            pool.as_ptr(),
            pool.len(),
            data,
            Some(DamageRegion {
                x: 1,
                y: 1,
                width: 2,
                height: 1,
            }),
        )
        .expect("captured");
        assert_eq!(captured.pixels, vec![20, 21, 22, 23, 24, 25, 26, 27]);
        assert_eq!((captured.width, captured.height), (4, 2));
        assert_eq!(captured.region_width, 2);
        assert_eq!(captured.region_height, 1);
    }

    #[test]
    fn damage_region_unions_and_scales_surface_rectangles() {
        let damage = vec![
            Damage::Buffer(Rectangle::new(Point::from((2, 3)), Size::from((2, 2)))),
            Damage::Surface(Rectangle::new(Point::from((1, 1)), Size::from((1, 1)))),
        ];
        assert_eq!(
            damage_to_region(&damage, 2, 10, 10),
            Some(DamageRegion {
                x: 2,
                y: 2,
                width: 2,
                height: 3,
            })
        );
        assert_eq!(damage_to_region(&[], 1, 10, 10), None);
        let outside = vec![Damage::Buffer(Rectangle::new(
            Point::from((20, 20)),
            Size::from((2, 2)),
        ))];
        assert_eq!(damage_to_region(&outside, 1, 10, 10), None);
    }

    #[test]
    fn copy_shm_rejects_a_buffer_past_the_pool() {
        let pool = [0u8; 16];
        let data = BufferData {
            offset: 8,
            width: 4,
            height: 4,
            stride: 8,
            format: wl_shm::Format::Xrgb8888,
        };
        assert!(copy_shm(pool.as_ptr(), pool.len(), data).is_none());
    }

    #[test]
    fn starts_and_advertises_a_display() {
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            return;
        }
        let shared = Arc::new(Shared::new());
        let name = spawn(std::sync::Arc::clone(&shared), None).expect("display starts");
        assert!(
            name.starts_with("velink-"),
            "unexpected display name: {name}"
        );
        assert_eq!(shared.wayland_display(), name);
    }

    /// End-to-end smoke test for SHM capture, clipboard and popups. Ignored by
    /// default because it needs a real browser and takes tens of seconds.
    ///
    /// Snap-packaged browsers cannot reach a compositor socket outside their
    /// private XDG_RUNTIME_DIR, so this test uses a host Chrome build.
    #[test]
    #[ignore = "requires a non-snap browser on the host"]
    fn captures_a_browser_frame() {
        use std::process::{Command, Stdio};

        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            return;
        }
        let shared = Arc::new(Shared::new());
        let display = spawn(std::sync::Arc::clone(&shared), None).expect("display starts");
        let profile = std::env::temp_dir().join(format!("velink-test-{}", std::process::id()));
        let mut child = None;
        for candidate in [
            "google-chrome",
            "google-chrome-stable",
            "/opt/google/chrome/chrome",
        ] {
            let spawned = Command::new(candidate)
                .args([
                    "--ozone-platform=wayland",
                    "--disable-gpu",
                    "--no-first-run",
                    "--no-default-browser-check",
                ])
                .arg(format!("--user-data-dir={}", profile.display()))
                .arg("data:text/html,%3Ch1%3EHello%3C/h1%3E")
                .env("WAYLAND_DISPLAY", &display)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn();
            if let Ok(process) = spawned {
                child = Some(process);
                break;
            }
        }
        let Some(mut child) = child else {
            eprintln!("no host Chrome build found; skipping");
            return;
        };

        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let windows = shared.list_windows();
            if let Some(window) = windows.iter().find(|window| window.generation > 0) {
                let frame = shared.frame(window.id, false).expect("frame is stored");
                assert_eq!(frame.header.window, window.id);
                assert!(frame.header.width > 0 && frame.header.height > 0);
                assert_eq!(
                    frame.data.len(),
                    frame.header.stride as usize * frame.header.height as usize
                );

                // Ctrl+A then Ctrl+C should publish "Hello" through the
                // compositor's clipboard bridge.
                thread::sleep(Duration::from_millis(500));
                for (keycode, pressed) in [
                    (29, true),
                    (30, true),
                    (30, false),
                    (29, false),
                    (29, true),
                    (46, true),
                    (46, false),
                    (29, false),
                ] {
                    shared.key(window.id, keycode, pressed);
                }
                let clipboard_deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let (_, text) = shared.host_clipboard();
                    if text.contains("Hello") {
                        break;
                    }
                    assert!(
                        Instant::now() < clipboard_deadline,
                        "clipboard did not receive text: {text:?}"
                    );
                    thread::sleep(Duration::from_millis(100));
                }

                // A right click should open Chrome's context menu as an
                // xdg_popup that we can capture separately from the toplevel.
                shared.pointer_button(window.id, 0x111, true, 120.0, 120.0);
                shared.pointer_button(window.id, 0x111, false, 120.0, 120.0);
                let popup_deadline = Instant::now() + Duration::from_secs(20);
                loop {
                    let windows = shared.list_windows();
                    if let Some(popup) = windows.iter().find(|popup| {
                        popup.popup && popup.parent == Some(window.id) && popup.generation > 0
                    }) {
                        let frame = shared
                            .frame(popup.id, false)
                            .expect("popup frame is stored");
                        assert!(frame.header.width > 0 && frame.header.height > 0);
                        break;
                    }
                    assert!(
                        Instant::now() < popup_deadline,
                        "no popup arrived; windows: {windows:?}"
                    );
                    thread::sleep(Duration::from_millis(100));
                }

                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&profile);
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no frame arrived; windows: {windows:?}"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Child toplevels become parented dialogs, and xdg-dialog modal state is
    /// tracked. Ignored by default because it creates a real Wayland client.
    #[test]
    #[ignore = "requires XDG_RUNTIME_DIR"]
    fn marks_child_toplevels_as_modal_dialogs() {
        use std::os::unix::net::UnixStream;
        use wayland_client::{
            Connection, Dispatch, Proxy, QueueHandle,
            globals::{GlobalListContents, registry_queue_init},
            protocol::{wl_compositor, wl_registry, wl_surface},
        };
        use wayland_protocols::xdg::dialog::v1::client::{xdg_dialog_v1, xdg_wm_dialog_v1};
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            return;
        }

        #[derive(Default)]
        struct DialogClient {
            configure: Option<u32>,
        }

        macro_rules! impl_empty {
            ($iface:ty) => {
                impl Dispatch<$iface, ()> for DialogClient {
                    fn event(
                        _: &mut Self,
                        _: &$iface,
                        _: <$iface as Proxy>::Event,
                        _: &(),
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                    }
                }
            };
        }

        impl_empty!(wl_compositor::WlCompositor);
        impl_empty!(wl_surface::WlSurface);
        impl_empty!(xdg_toplevel::XdgToplevel);
        impl_empty!(xdg_wm_dialog_v1::XdgWmDialogV1);
        impl_empty!(xdg_dialog_v1::XdgDialogV1);

        impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for DialogClient {
            fn event(
                _: &mut Self,
                _: &wl_registry::WlRegistry,
                _: wl_registry::Event,
                _: &GlobalListContents,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for DialogClient {
            fn event(
                _: &mut Self,
                proxy: &xdg_wm_base::XdgWmBase,
                event: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    proxy.pong(serial);
                }
            }
        }

        impl Dispatch<xdg_surface::XdgSurface, ()> for DialogClient {
            fn event(
                state: &mut Self,
                _: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    state.configure = Some(serial);
                }
            }
        }

        let runtime = std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
        let shared = Arc::new(Shared::new());
        let display = spawn(std::sync::Arc::clone(&shared), None).expect("display starts");
        let stream = UnixStream::connect(std::path::Path::new(&runtime).join(&display)).unwrap();
        let connection = Connection::from_socket(stream).unwrap();
        let (globals, mut queue) = registry_queue_init::<DialogClient>(&connection).unwrap();
        let qh = queue.handle();

        let compositor = globals
            .bind::<wl_compositor::WlCompositor, _, _>(&qh, 4..=4, ())
            .unwrap();
        let xdg = globals
            .bind::<xdg_wm_base::XdgWmBase, _, _>(&qh, 1..=1, ())
            .unwrap();
        let dialogs = globals
            .bind::<xdg_wm_dialog_v1::XdgWmDialogV1, _, _>(&qh, 1..=1, ())
            .unwrap();

        let mut state = DialogClient::default();
        let parent_surface = compositor.create_surface(&qh, ());
        let parent_xdg = xdg.get_xdg_surface(&parent_surface, &qh, ());
        let parent_toplevel = parent_xdg.get_toplevel(&qh, ());
        parent_toplevel.set_title("Parent".into());
        parent_surface.commit();
        queue.roundtrip(&mut state).unwrap();
        let serial = state.configure.take().expect("parent configure");
        parent_xdg.ack_configure(serial);
        parent_surface.commit();
        queue.roundtrip(&mut state).unwrap();

        let child_surface = compositor.create_surface(&qh, ());
        let child_xdg = xdg.get_xdg_surface(&child_surface, &qh, ());
        let child_toplevel = child_xdg.get_toplevel(&qh, ());
        child_toplevel.set_title("Dialog".into());
        child_toplevel.set_parent(Some(&parent_toplevel));
        let dialog = dialogs.get_xdg_dialog(&child_toplevel, &qh, ());
        dialog.set_modal();
        child_surface.commit();
        queue.roundtrip(&mut state).unwrap();
        let serial = state.configure.take().expect("child configure");
        child_xdg.ack_configure(serial);
        child_surface.commit();
        queue.roundtrip(&mut state).unwrap();

        let windows = shared.list_windows();
        let parent = windows
            .iter()
            .find(|window| window.title == "Parent")
            .expect("parent window");
        let child = windows
            .iter()
            .find(|window| window.title == "Dialog")
            .expect("dialog window");
        assert_eq!(child.parent, Some(parent.id));
        assert!(child.dialog, "child toplevel must be a dialog");
        assert!(child.modal, "xdg-dialog modal hint must be tracked");
        assert!(!parent.dialog);

        dialog.unset_modal();
        child_surface.commit();
        queue.roundtrip(&mut state).unwrap();
        let child = shared
            .list_windows()
            .into_iter()
            .find(|window| window.id == child.id)
            .expect("dialog window");
        assert!(!child.modal, "unset_modal must clear the hint");
        assert!(child.dialog);
    }

    /// Frame callbacks are paced to roughly the display refresh rate instead
    /// of firing immediately after every commit.
    #[test]
    fn frame_callbacks_are_paced_to_the_display() {
        use std::os::unix::net::UnixStream;
        use wayland_client::{
            Connection, Dispatch, Proxy, QueueHandle,
            globals::{GlobalListContents, registry_queue_init},
            protocol::{wl_callback, wl_compositor, wl_registry, wl_surface},
        };

        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            return;
        }

        #[derive(Default)]
        struct FrameClient {
            done: usize,
        }

        macro_rules! impl_empty {
            ($iface:ty) => {
                impl Dispatch<$iface, ()> for FrameClient {
                    fn event(
                        _: &mut Self,
                        _: &$iface,
                        _: <$iface as Proxy>::Event,
                        _: &(),
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                    }
                }
            };
        }

        impl_empty!(wl_compositor::WlCompositor);
        impl_empty!(wl_surface::WlSurface);

        impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for FrameClient {
            fn event(
                _: &mut Self,
                _: &wl_registry::WlRegistry,
                _: wl_registry::Event,
                _: &GlobalListContents,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<wl_callback::WlCallback, ()> for FrameClient {
            fn event(
                state: &mut Self,
                _: &wl_callback::WlCallback,
                event: wl_callback::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let wl_callback::Event::Done { .. } = event {
                    state.done += 1;
                }
            }
        }

        let runtime = std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
        let shared = Arc::new(Shared::new());
        let display = spawn(std::sync::Arc::clone(&shared), None).expect("display starts");
        let stream = UnixStream::connect(std::path::Path::new(&runtime).join(&display)).unwrap();
        let connection = Connection::from_socket(stream).unwrap();
        let (globals, mut queue) = registry_queue_init::<FrameClient>(&connection).unwrap();
        let qh = queue.handle();
        let compositor = globals
            .bind::<wl_compositor::WlCompositor, _, _>(&qh, 4..=4, ())
            .unwrap();
        let surface = compositor.create_surface(&qh, ());
        surface.commit();
        queue.roundtrip(&mut FrameClient::default()).unwrap();

        let mut state = FrameClient::default();
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(400) {
            let before = state.done;
            surface.frame(&qh, ());
            surface.commit();
            // Wait for this callback; a client only renders once per tick.
            while state.done == before && started.elapsed() < Duration::from_secs(2) {
                queue.blocking_dispatch(&mut state).unwrap();
            }
        }
        let elapsed = started.elapsed().as_secs_f64();
        let rate = state.done as f64 / elapsed;
        assert!(
            rate <= 90.0,
            "frame callbacks were not paced: {rate:.1}/s ({} in {elapsed:.2}s)",
            state.done
        );
        assert!(state.done >= 5, "frame callbacks stalled: {}", state.done);
    }

    /// X11 clipboard <-> host clipboard bridge. Requires Xwayland and xclip.
    #[test]
    fn xwayland_clipboard_bridges_both_ways() {
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            return;
        }
        if !test_on_path("Xwayland") || !test_on_path("xclip") {
            return;
        }
        let shared = Arc::new(Shared::new());
        spawn(std::sync::Arc::clone(&shared), None).expect("display starts");
        let deadline = Instant::now() + Duration::from_secs(20);
        let x11 = loop {
            if let Some(display) = shared.x11_display() {
                break display;
            }
            assert!(Instant::now() < deadline, "XWayland never became ready");
            thread::sleep(Duration::from_millis(20));
        };

        // Wayland/host -> X11: xclip must read what the compositor holds.
        // The selection announcement races with xclip's startup, so retry.
        shared.set_clipboard("from wayland".to_owned());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let output = std::process::Command::new("timeout")
                .args(["2", "xclip", "-selection", "clipboard", "-o"])
                .env("DISPLAY", &x11)
                .output()
                .expect("xclip runs");
            let last = format!(
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            if String::from_utf8_lossy(&output.stdout) == "from wayland" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "X11 never saw the host clipboard: {last}"
            );
            thread::sleep(Duration::from_millis(100));
        }

        // X11 -> host: an X11 client becomes the clipboard owner.
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg("printf 'from x11' | xclip -selection clipboard -i")
            .env("DISPLAY", &x11)
            .status()
            .expect("xclip runs");
        assert!(status.success());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if shared.host_clipboard().1 == "from x11" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "X11 clipboard never reached the host"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn test_on_path(name: &str) -> bool {
        std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()))
            .unwrap_or(false)
    }

    /// IME delivery through the text-input protocol. Ignored by default
    /// because it creates a real Wayland client and needs a runtime directory.
    #[test]
    #[ignore = "requires XDG_RUNTIME_DIR"]
    fn forwards_ime_text_to_the_focused_window() {
        use std::os::unix::net::UnixStream;
        use wayland_client::{
            Connection, Dispatch, Proxy, QueueHandle,
            globals::{GlobalListContents, registry_queue_init},
            protocol::{wl_compositor, wl_registry, wl_seat, wl_surface},
        };
        use wayland_protocols::wp::text_input::zv3::client::{
            zwp_text_input_manager_v3, zwp_text_input_v3,
        };
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            return;
        }

        #[derive(Default)]
        struct ImeClient {
            configure: Option<u32>,
            commits: Vec<String>,
            preedits: Vec<String>,
            done: u32,
        }

        macro_rules! impl_empty {
            ($iface:ty) => {
                impl Dispatch<$iface, ()> for ImeClient {
                    fn event(
                        _: &mut Self,
                        _: &$iface,
                        _: <$iface as Proxy>::Event,
                        _: &(),
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                    }
                }
            };
        }

        impl_empty!(wl_compositor::WlCompositor);
        impl_empty!(wl_seat::WlSeat);
        impl_empty!(wl_surface::WlSurface);
        impl_empty!(xdg_toplevel::XdgToplevel);
        impl_empty!(zwp_text_input_manager_v3::ZwpTextInputManagerV3);

        impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ImeClient {
            fn event(
                _: &mut Self,
                _: &wl_registry::WlRegistry,
                _: wl_registry::Event,
                _: &GlobalListContents,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ImeClient {
            fn event(
                _: &mut Self,
                proxy: &xdg_wm_base::XdgWmBase,
                event: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    proxy.pong(serial);
                }
            }
        }

        impl Dispatch<xdg_surface::XdgSurface, ()> for ImeClient {
            fn event(
                state: &mut Self,
                _: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    state.configure = Some(serial);
                }
            }
        }

        impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for ImeClient {
            fn event(
                state: &mut Self,
                _: &zwp_text_input_v3::ZwpTextInputV3,
                event: zwp_text_input_v3::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    zwp_text_input_v3::Event::CommitString { text } => {
                        state.commits.push(text.unwrap_or_default())
                    }
                    zwp_text_input_v3::Event::PreeditString { text, .. } => {
                        state.preedits.push(text.unwrap_or_default())
                    }
                    zwp_text_input_v3::Event::Done { serial } => {
                        state.done = state.done.max(serial)
                    }
                    _ => {}
                }
            }
        }

        let runtime = std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
        let shared = Arc::new(Shared::new());
        let display = spawn(std::sync::Arc::clone(&shared), None).expect("display starts");
        let stream = UnixStream::connect(std::path::Path::new(&runtime).join(&display)).unwrap();
        let connection = Connection::from_socket(stream).unwrap();
        let (globals, mut queue) = registry_queue_init::<ImeClient>(&connection).unwrap();
        let qh = queue.handle();

        let compositor = globals
            .bind::<wl_compositor::WlCompositor, _, _>(&qh, 4..=4, ())
            .unwrap();
        let xdg = globals
            .bind::<xdg_wm_base::XdgWmBase, _, _>(&qh, 1..=1, ())
            .unwrap();
        let seat = globals
            .bind::<wl_seat::WlSeat, _, _>(&qh, 7..=7, ())
            .unwrap();
        let manager = globals
            .bind::<zwp_text_input_manager_v3::ZwpTextInputManagerV3, _, _>(&qh, 1..=1, ())
            .unwrap();

        let mut state = ImeClient::default();
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = xdg.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        queue.roundtrip(&mut state).unwrap();
        let serial = state.configure.take().expect("xdg configure");
        xdg_surface.ack_configure(serial);
        surface.commit();
        queue.roundtrip(&mut state).unwrap();

        let window = shared.list_windows().into_iter().next().expect("window");
        let text_input = manager.get_text_input(&seat, &qh, ());
        text_input.enable();
        text_input.commit();
        queue.roundtrip(&mut state).unwrap();

        shared.focus(window.id);
        shared.text(window.id, "こんにちは".to_owned());
        shared.preedit(window.id, "こん".to_owned(), 6);

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            queue.roundtrip(&mut state).unwrap();
            if !state.commits.is_empty() && !state.preedits.is_empty() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no IME text arrived; commits={:?} preedits={:?}",
                state.commits,
                state.preedits
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(state.commits, vec!["こんにちは".to_owned()]);
        assert_eq!(state.preedits, vec!["こん".to_owned()]);
        assert!(state.done > 0, "done must follow the text events");
    }

    /// End-to-end test for subsurface capture. Ignored by default because it
    /// creates a real Wayland client and needs a runtime directory.
    #[test]
    #[ignore = "requires XDG_RUNTIME_DIR"]
    fn captures_a_subsurface() {
        use std::os::fd::AsFd;
        use std::os::unix::fs::FileExt;
        use std::os::unix::net::UnixStream;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            globals::{GlobalListContents, registry_queue_init},
            protocol::{
                wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_subcompositor,
                wl_subsurface, wl_surface,
            },
        };
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        #[derive(Default)]
        struct TestClient {
            configure: Option<u32>,
        }

        macro_rules! impl_empty {
            ($iface:ty) => {
                impl Dispatch<$iface, ()> for TestClient {
                    fn event(
                        _: &mut Self,
                        _: &$iface,
                        _: <$iface as wayland_client::Proxy>::Event,
                        _: &(),
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                    }
                }
            };
        }

        impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for TestClient {
            fn event(
                _: &mut Self,
                _: &wl_registry::WlRegistry,
                _: wl_registry::Event,
                _: &GlobalListContents,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl_empty!(wl_compositor::WlCompositor);
        impl_empty!(wl_subcompositor::WlSubcompositor);
        impl_empty!(wl_subsurface::WlSubsurface);
        impl_empty!(wl_shm::WlShm);
        impl_empty!(wl_shm_pool::WlShmPool);
        impl_empty!(wl_surface::WlSurface);
        impl_empty!(wl_buffer::WlBuffer);
        impl_empty!(xdg_toplevel::XdgToplevel);

        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for TestClient {
            fn event(
                _: &mut Self,
                proxy: &xdg_wm_base::XdgWmBase,
                event: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    proxy.pong(serial);
                }
            }
        }

        impl Dispatch<xdg_surface::XdgSurface, ()> for TestClient {
            fn event(
                state: &mut Self,
                _: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    state.configure = Some(serial);
                }
            }
        }

        fn make_buffer(
            shm: &wl_shm::WlShm,
            qh: &QueueHandle<TestClient>,
            width: u32,
            height: u32,
        ) -> (wl_buffer::WlBuffer, std::fs::File) {
            let stride = width * 4;
            let size = (stride * height) as usize;
            let file = tempfile::tempfile().unwrap();
            file.set_len(size as u64).unwrap();
            file.write_at(&vec![0x40_u8; size], 0).unwrap();
            let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
            let buffer = pool.create_buffer(
                0,
                width as i32,
                height as i32,
                stride as i32,
                wl_shm::Format::Xrgb8888,
                qh,
                (),
            );
            (buffer, file)
        }

        let runtime = std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
        let shared = Arc::new(Shared::new());
        let display = spawn(std::sync::Arc::clone(&shared), None).expect("display starts");
        let stream = UnixStream::connect(std::path::Path::new(&runtime).join(&display)).unwrap();
        let connection = Connection::from_socket(stream).unwrap();
        let (globals, mut queue) = registry_queue_init::<TestClient>(&connection).unwrap();
        let qh = queue.handle();
        let compositor = globals
            .bind::<wl_compositor::WlCompositor, _, _>(&qh, 4..=4, ())
            .unwrap();
        let shm = globals.bind::<wl_shm::WlShm, _, _>(&qh, 1..=1, ()).unwrap();
        let subcompositor = globals
            .bind::<wl_subcompositor::WlSubcompositor, _, _>(&qh, 1..=1, ())
            .unwrap();
        let xdg = globals
            .bind::<xdg_wm_base::XdgWmBase, _, _>(&qh, 1..=1, ())
            .unwrap();

        let mut state = TestClient::default();
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = xdg.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        queue.roundtrip(&mut state).unwrap();
        let serial = state.configure.take().expect("xdg configure");
        xdg_surface.ack_configure(serial);

        let (parent_buffer, _parent_file) = make_buffer(&shm, &qh, 500, 400);
        surface.attach(Some(&parent_buffer), 0, 0);
        surface.damage(0, 0, 500, 400);
        surface.commit();
        queue.roundtrip(&mut state).unwrap();

        let child = compositor.create_surface(&qh, ());
        let subsurface = subcompositor.get_subsurface(&child, &surface, &qh, ());
        subsurface.set_position(10, 20);
        let (child_buffer, _child_file) = make_buffer(&shm, &qh, 100, 50);
        child.attach(Some(&child_buffer), 0, 0);
        child.damage(0, 0, 100, 50);
        child.commit();
        surface.commit();
        queue.roundtrip(&mut state).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let windows = shared.list_windows();
            if let Some(parent) = windows.iter().find(|window| !window.popup) {
                if let Some(child) = windows.iter().find(|window| {
                    window.popup && window.parent == Some(parent.id) && window.generation > 0
                }) {
                    assert_eq!((child.x, child.y), (10, 20));
                    assert!(shared.frame(child.id, false).is_some());
                    return;
                }
            }
            assert!(
                Instant::now() < deadline,
                "no subsurface arrived; windows: {windows:?}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}
