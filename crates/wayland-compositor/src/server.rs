//! Minimal Smithay Wayland server with XDG toplevels and SHM frame capture.
//!
//! Each committed toplevel buffer is copied into the shared window table and
//! served to the shell over the Unix socket protocol.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState};
use smithay::input::Seat;
use smithay::input::keyboard::{FilterResult, KeyboardHandle, Keycode, XkbConfig};
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent, PointerHandle};
use smithay::reexports::wayland_server::protocol::{wl_seat, wl_shm};
use smithay::utils::{Point, Serial, Size};
use smithay::wayland::compositor::CompositorClientState as ClientCompositorState;
use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    input::{SeatHandler, SeatState},
};
use smithay::{
    delegate_compositor, delegate_seat, delegate_shm, delegate_xdg_shell,
    reexports::wayland_server::{
        Client, Display, ListeningSocket,
        backend::{ClientData, ClientId, DisconnectReason},
        protocol::{wl_buffer, wl_surface::WlSurface},
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState, with_states},
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            XdgToplevelSurfaceData,
        },
        shm::{BufferData, ShmHandler, ShmState, with_buffer_contents},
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
    _seat: Seat<Self>,
    keyboard: Option<KeyboardHandle<Self>>,
    pointer: PointerHandle<Self>,
    started: Instant,
    serial: u32,
    focused_window: Option<u64>,
    shared: Arc<Shared>,
    /// Maps a client surface to the window table entry it belongs to.
    surfaces: HashMap<WlSurface, u64>,
    toplevels: HashMap<u64, ToplevelSurface>,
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
    }

    fn focus_window(&mut self, window: u64) {
        let Some(surface) = self.surface_for(window) else {
            return;
        };
        let serial = self.next_serial();
        if let Some(keyboard) = self.keyboard.clone() {
            keyboard.set_focus(self, Some(surface), serial);
        }
        self.focused_window = Some(window);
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

    fn pointer_leave(&mut self, window: u64) {
        if self.focused_window != Some(window) {
            return;
        }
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
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _: &wl_buffer::WlBuffer) {}
}
impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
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
        let title = toplevel_title(&surface);
        self.shared.set_title(id, &title);
        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Activated);
            state.size = Some(Size::new(1280, 800));
        });
        surface.send_configure();
    }

    fn new_popup(&mut self, _: PopupSurface, _: PositionerState) {}
    fn grab(&mut self, _: PopupSurface, _: wl_seat::WlSeat, _: Serial) {}
    fn reposition_request(&mut self, _: PopupSurface, _: PositionerState, _: u32) {}

    fn title_changed(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.surfaces.get(surface.wl_surface()).copied() {
            self.shared.set_title(id, &toplevel_title(&surface));
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.surfaces.remove(surface.wl_surface()) {
            self.toplevels.remove(&id);
            self.shared.remove_window(id);
        }
    }
}
impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("client state")
            .compositor
    }
    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        let Some(window_id) = self.surfaces.get(surface).copied() else {
            return;
        };
        let buffer = with_states(surface, |states| {
            states
                .cached_state
                .get::<smithay::wayland::compositor::SurfaceAttributes>()
                .current()
                .buffer
                .as_ref()
                .and_then(|buffer| match buffer {
                    smithay::wayland::compositor::BufferAssignment::NewBuffer(buffer) => {
                        Some(buffer.clone())
                    }
                    smithay::wayland::compositor::BufferAssignment::Removed => None,
                })
        });
        let Some(buffer) = buffer else {
            self.shared.set_mapped(window_id, false);
            return;
        };
        let Ok(captured) = with_buffer_contents(&buffer, copy_shm) else {
            return;
        };
        let Some(captured) = captured else {
            return;
        };
        self.shared.push_frame(
            window_id,
            captured.width,
            captured.height,
            captured.stride,
            captured.format,
            captured.pixels,
        );
        // The shell consumed this commit; let the client render the next one.
        with_states(surface, |states| {
            for callback in states
                .cached_state
                .get::<smithay::wayland::compositor::SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(0);
            }
        });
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
    fn cursor_image(
        &mut self,
        _: &smithay::input::Seat<Self>,
        _: smithay::input::pointer::CursorImageStatus,
    ) {
    }
}

struct CapturedFrame {
    width: u32,
    height: u32,
    stride: u32,
    format: PixelFormat,
    pixels: Vec<u8>,
}

fn copy_shm(ptr: *const u8, len: usize, data: BufferData) -> Option<CapturedFrame> {
    if data.width <= 0 || data.height <= 0 || data.stride <= 0 {
        return None;
    }
    let format = match data.format {
        wl_shm::Format::Argb8888 => PixelFormat::Argb8888,
        wl_shm::Format::Xrgb8888 => PixelFormat::Xrgb8888,
        _ => return None,
    };
    let size = (data.stride as usize).checked_mul(data.height as usize)?;
    if size > len || size > 256 * 1024 * 1024 {
        return None;
    }
    // Smithay exposes the mapped SHM pointer only for the duration of this
    // callback. Copy immediately; never retain or dereference it afterwards.
    let pixels = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
    Some(CapturedFrame {
        width: data.width as u32,
        height: data.height as u32,
        stride: data.stride as u32,
        format,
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
delegate_xdg_shell!(State);
delegate_shm!(State);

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
    let mut state = State {
        compositor: CompositorState::new::<State>(&handle),
        xdg: XdgShellState::new::<State>(&handle),
        shm: ShmState::new::<State>(&handle, vec![]),
        seat_state,
        _seat: seat,
        keyboard,
        pointer,
        started: Instant::now(),
        serial: 0,
        focused_window: None,
        shared,
        surfaces: HashMap::new(),
        toplevels: HashMap::new(),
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

        for command in state.shared.drain_commands() {
            match command {
                CompositorCommand::Resize {
                    window,
                    width,
                    height,
                } => {
                    if let Some(toplevel) = state.toplevels.get(&window).cloned() {
                        let width = width.clamp(64, 8192) as i32;
                        let height = height.clamp(64, 8192) as i32;
                        toplevel.with_pending_state(|pending| {
                            pending.size = Some(Size::new(width, height));
                        });
                        toplevel.send_configure();
                    }
                }
                CompositorCommand::Close { window } => {
                    if let Some(toplevel) = state.toplevels.get(&window).cloned() {
                        toplevel.send_close();
                    }
                }
                CompositorCommand::Focus { window } => state.focus_window(window),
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
                CompositorCommand::PointerLeave { window } => state.pointer_leave(window),
            }
        }

        display.flush_clients().map_err(io::Error::other)?;
        // Avoid spinning while still servicing socket clients promptly.
        thread::sleep(Duration::from_millis(2));
    }
}
