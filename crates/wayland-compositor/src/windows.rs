//! Window bookkeeping shared between the Wayland loop and IPC clients.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex};

use velink_core::{BrowserKind, BrowserLaunch, BrowserProcess, launch_local_browser_with};
use velink_ipc::{Browser, Frame, FrameHeader, PixelFormat, WindowInfo};

#[derive(Clone, Debug, PartialEq)]
pub enum CompositorCommand {
    Resize {
        window: u64,
        width: u32,
        height: u32,
    },
    Close {
        window: u64,
    },
    SetClipboard {
        text: String,
    },
    Focus {
        window: u64,
    },
    Key {
        window: u64,
        keycode: u32,
        pressed: bool,
    },
    PointerMotion {
        window: u64,
        x: f64,
        y: f64,
    },
    PointerButton {
        window: u64,
        button: u32,
        pressed: bool,
        x: f64,
        y: f64,
    },
    PointerAxis {
        window: u64,
        x: f64,
        y: f64,
        vertical: f64,
        horizontal: f64,
    },
    PointerLeave {
        window: u64,
    },
}

struct WindowEntry {
    launch: Option<u64>,
    title: String,
    width: u32,
    height: u32,
    mapped: bool,
    generation: u64,
    latest: Option<Arc<Frame>>,
    parent: Option<u64>,
    x: i32,
    y: i32,
    popup: bool,
    grabbed: bool,
}

#[derive(Default)]
pub struct WindowTable {
    next_window: u64,
    next_launch: u64,
    pending_launches: VecDeque<u64>,
    windows: BTreeMap<u64, WindowEntry>,
}

impl WindowTable {
    pub fn request_launch(&mut self) -> u64 {
        self.next_launch += 1;
        self.pending_launches.push_back(self.next_launch);
        self.next_launch
    }

    pub fn cancel_launch(&mut self, launch: u64) {
        self.pending_launches.retain(|id| *id != launch);
    }

    /// Create a window, binding it to the oldest pending launch request.
    pub fn open_window(&mut self) -> u64 {
        self.next_window += 1;
        let id = self.next_window;
        self.windows.insert(
            id,
            WindowEntry {
                launch: self.pending_launches.pop_front(),
                title: String::new(),
                width: 0,
                height: 0,
                mapped: false,
                generation: 0,
                latest: None,
                parent: None,
                x: 0,
                y: 0,
                popup: false,
                grabbed: false,
            },
        );
        id
    }

    /// Create a popup child at an offset relative to its parent window.
    pub fn open_popup(&mut self, parent: u64, x: i32, y: i32) -> Option<u64> {
        if !self.windows.contains_key(&parent) {
            return None;
        }
        self.next_window += 1;
        let id = self.next_window;
        self.windows.insert(
            id,
            WindowEntry {
                launch: None,
                title: String::new(),
                width: 0,
                height: 0,
                mapped: false,
                generation: 0,
                latest: None,
                parent: Some(parent),
                x,
                y,
                popup: true,
                grabbed: false,
            },
        );
        Some(id)
    }

    pub fn move_popup(&mut self, id: u64, x: i32, y: i32) -> bool {
        match self.windows.get_mut(&id) {
            Some(window) if window.popup => {
                window.x = x;
                window.y = y;
                true
            }
            _ => false,
        }
    }

    pub fn parent_of(&self, id: u64) -> Option<u64> {
        self.windows.get(&id)?.parent
    }

    pub fn set_grabbed(&mut self, id: u64, grabbed: bool) -> bool {
        match self.windows.get_mut(&id) {
            Some(window) if window.popup => {
                window.grabbed = grabbed;
                true
            }
            _ => false,
        }
    }

    pub fn set_title(&mut self, id: u64, title: &str) -> bool {
        match self.windows.get_mut(&id) {
            Some(window) => {
                title.clone_into(&mut window.title);
                true
            }
            None => false,
        }
    }

    pub fn set_mapped(&mut self, id: u64, mapped: bool) -> bool {
        match self.windows.get_mut(&id) {
            Some(window) => {
                window.mapped = mapped;
                true
            }
            None => false,
        }
    }

    /// Store a committed frame and return its generation.
    pub fn push_frame(
        &mut self,
        id: u64,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
        data: Vec<u8>,
    ) -> Option<u64> {
        let expected = (stride as usize).checked_mul(height as usize)?;
        if width == 0 || height == 0 || data.len() != expected {
            return None;
        }
        let window = self.windows.get_mut(&id)?;
        window.generation += 1;
        window.width = width;
        window.height = height;
        window.mapped = true;
        let header = FrameHeader {
            window: id,
            generation: window.generation,
            width,
            height,
            stride,
            format,
        };
        window.latest = Some(Arc::new(Frame { header, data }));
        Some(window.generation)
    }

    pub fn frame(&self, id: u64) -> Option<Arc<Frame>> {
        self.windows.get(&id)?.latest.clone()
    }

    pub fn generation(&self, id: u64) -> Option<u64> {
        self.windows.get(&id).map(|window| window.generation)
    }

    pub fn list(&self) -> Vec<WindowInfo> {
        self.windows
            .iter()
            .map(|(id, window)| WindowInfo {
                id: *id,
                launch: window.launch,
                title: window.title.clone(),
                width: window.width,
                height: window.height,
                generation: window.generation,
                mapped: window.mapped,
                parent: window.parent,
                x: window.x,
                y: window.y,
                popup: window.popup,
                grabbed: window.grabbed,
            })
            .collect()
    }

    pub fn remove(&mut self, id: u64) -> bool {
        self.windows.remove(&id).is_some()
    }

    /// Remove a window and every popup descendant. Returns removed window IDs.
    pub fn remove_tree(&mut self, id: u64) -> Vec<u64> {
        if !self.windows.contains_key(&id) {
            return Vec::new();
        }
        let mut pending = vec![id];
        let mut removed = Vec::new();
        while let Some(current) = pending.pop() {
            pending.extend(
                self.windows
                    .iter()
                    .filter(|(_, window)| window.parent == Some(current))
                    .map(|(id, _)| *id)
                    .collect::<Vec<_>>(),
            );
            if self.windows.remove(&current).is_some() {
                removed.push(current);
            }
        }
        removed
    }

    pub fn len(&self) -> usize {
        self.windows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }
}

/// State shared by the Wayland event loop, the IPC server and launchers.
pub struct Shared {
    table: Mutex<WindowTable>,
    commands: Mutex<VecDeque<CompositorCommand>>,
    wayland_display: Mutex<String>,
    host_clipboard: Mutex<(u64, String)>,
    cursor: Mutex<String>,
    children: Mutex<Vec<BrowserProcess>>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Self {
        Self {
            table: Mutex::new(WindowTable::default()),
            commands: Mutex::new(VecDeque::new()),
            wayland_display: Mutex::new(String::new()),
            host_clipboard: Mutex::new((0, String::new())),
            cursor: Mutex::new("default".to_owned()),
            children: Mutex::new(Vec::new()),
        }
    }

    pub fn set_wayland_display(&self, name: &str) {
        *self.wayland_display.lock().expect("display mutex") = name.to_owned();
    }

    pub fn wayland_display(&self) -> String {
        self.wayland_display.lock().expect("display mutex").clone()
    }

    /// Start a browser on the virtual display. Returns the launch request ID.
    pub fn launch(&self, browser: Browser, url: &str) -> io::Result<u64> {
        let url = url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://") || url == "about:blank") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "only http, https and about:blank can be launched",
            ));
        }
        let display = self.wayland_display();
        if display.is_empty() {
            return Err(io::Error::other("Wayland display is not ready"));
        }
        let launch = {
            let mut table = self.table.lock().expect("window table");
            table.request_launch()
        };
        let kind = match browser {
            Browser::Firefox => BrowserKind::Firefox,
            Browser::Chromium => BrowserKind::Chromium,
        };
        let request = BrowserLaunch {
            kind,
            url: url.to_owned(),
        };
        // Isolate the browser profile so an instance already running on the
        // host display cannot absorb the launch and leave us without a window.
        let profile =
            std::env::temp_dir().join(format!("velink-browser-{}-{launch}", std::process::id()));
        let profile = profile.to_string_lossy().into_owned();
        let firefox_args = ["--no-remote", "--profile", profile.as_str()];
        let chromium_profile = format!("--user-data-dir={profile}");
        let chromium_args = [
            "--ozone-platform=wayland",
            "--enable-features=UseOzonePlatform",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            chromium_profile.as_str(),
        ];
        let (args, envs): (&[&str], Vec<(&str, &str)>) = match kind {
            BrowserKind::Firefox => (
                &firefox_args,
                vec![
                    ("WAYLAND_DISPLAY", display.as_str()),
                    ("MOZ_ENABLE_WAYLAND", "1"),
                    ("GDK_BACKEND", "wayland"),
                ],
            ),
            BrowserKind::Chromium => (&chromium_args, vec![("WAYLAND_DISPLAY", display.as_str())]),
        };
        match launch_local_browser_with(&request, &envs, args) {
            Ok(process) => {
                self.reap();
                self.children.lock().expect("children").push(process);
                Ok(launch)
            }
            Err(error) => {
                self.table
                    .lock()
                    .expect("window table")
                    .cancel_launch(launch);
                Err(io::Error::other(error.to_string()))
            }
        }
    }

    fn reap(&self) {
        self.children
            .lock()
            .expect("children")
            .retain_mut(|process| !matches!(process.try_wait(), Ok(Some(_))));
    }

    pub fn list_windows(&self) -> Vec<WindowInfo> {
        self.reap();
        self.table.lock().expect("window table").list()
    }

    pub fn frame(&self, id: u64) -> Option<Arc<Frame>> {
        self.table.lock().expect("window table").frame(id)
    }

    pub fn terminate_browsers(&self) {
        let mut children = self.children.lock().expect("children");
        for process in children.iter_mut() {
            let _ = process.terminate();
        }
        children.clear();
    }

    pub fn open_window(&self) -> u64 {
        self.table.lock().expect("window table").open_window()
    }

    pub fn open_popup(&self, parent: u64, x: i32, y: i32) -> Option<u64> {
        self.table
            .lock()
            .expect("window table")
            .open_popup(parent, x, y)
    }

    pub fn move_popup(&self, id: u64, x: i32, y: i32) {
        self.table
            .lock()
            .expect("window table")
            .move_popup(id, x, y);
    }

    pub fn set_grabbed(&self, id: u64, grabbed: bool) {
        self.table
            .lock()
            .expect("window table")
            .set_grabbed(id, grabbed);
    }

    pub fn parent_of(&self, id: u64) -> Option<u64> {
        self.table.lock().expect("window table").parent_of(id)
    }

    pub fn set_title(&self, id: u64, title: &str) {
        self.table
            .lock()
            .expect("window table")
            .set_title(id, title);
    }

    pub fn set_mapped(&self, id: u64, mapped: bool) {
        self.table
            .lock()
            .expect("window table")
            .set_mapped(id, mapped);
    }

    pub fn push_frame(
        &self,
        id: u64,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
        data: Vec<u8>,
    ) {
        self.table
            .lock()
            .expect("window table")
            .push_frame(id, width, height, stride, format, data);
    }

    pub fn remove_window(&self, id: u64) -> Vec<u64> {
        self.table.lock().expect("window table").remove_tree(id)
    }

    pub fn resize(&self, window: u64, width: u32, height: u32) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::Resize {
                window,
                width,
                height,
            });
    }

    pub fn close_window(&self, window: u64) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::Close { window });
    }

    pub fn focus(&self, window: u64) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::Focus { window });
    }

    pub fn key(&self, window: u64, keycode: u32, pressed: bool) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::Key {
                window,
                keycode,
                pressed,
            });
    }

    pub fn pointer_motion(&self, window: u64, x: f64, y: f64) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::PointerMotion { window, x, y });
    }

    pub fn pointer_button(&self, window: u64, button: u32, pressed: bool, x: f64, y: f64) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::PointerButton {
                window,
                button,
                pressed,
                x,
                y,
            });
    }

    pub fn pointer_axis(&self, window: u64, x: f64, y: f64, vertical: f64, horizontal: f64) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::PointerAxis {
                window,
                x,
                y,
                vertical,
                horizontal,
            });
    }

    pub fn pointer_leave(&self, window: u64) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::PointerLeave { window });
    }

    pub fn set_clipboard(&self, text: String) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::SetClipboard { text });
    }

    /// Publish text copied by a client. The generation increases on every new
    /// selection so the shell can avoid re-copying the same text.
    pub fn set_host_clipboard(&self, text: String) {
        let mut clipboard = self.host_clipboard.lock().expect("host clipboard");
        clipboard.0 = clipboard.0.wrapping_add(1);
        clipboard.1 = text;
    }

    pub fn host_clipboard(&self) -> (u64, String) {
        self.host_clipboard.lock().expect("host clipboard").clone()
    }

    pub fn set_cursor(&self, name: &str) {
        *self.cursor.lock().expect("cursor") = name.to_owned();
    }

    pub fn cursor(&self) -> String {
        self.cursor.lock().expect("cursor").clone()
    }

    pub fn drain_commands(&self) -> Vec<CompositorCommand> {
        let mut commands = self.commands.lock().expect("commands");
        commands.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_bind_to_pending_launches_in_order() {
        let mut table = WindowTable::default();
        let first = table.request_launch();
        let second = table.request_launch();
        let window_a = table.open_window();
        let window_b = table.open_window();
        let info = table.list();
        assert_eq!(info[0].launch, Some(first));
        assert_eq!(info[1].launch, Some(second));
        assert_ne!(window_a, window_b);
    }

    #[test]
    fn cancelled_launches_are_not_bound() {
        let mut table = WindowTable::default();
        let launch = table.request_launch();
        table.cancel_launch(launch);
        table.open_window();
        assert_eq!(table.list()[0].launch, None);
    }

    #[test]
    fn frames_increment_generation_and_update_size() {
        let mut table = WindowTable::default();
        let id = table.open_window();
        table
            .push_frame(id, 2, 1, 8, PixelFormat::Xrgb8888, vec![0; 8])
            .unwrap();
        table
            .push_frame(id, 4, 2, 16, PixelFormat::Xrgb8888, vec![0; 32])
            .unwrap();
        let info = &table.list()[0];
        assert_eq!(info.generation, 2);
        assert_eq!((info.width, info.height), (4, 2));
        assert!(info.mapped);
        assert_eq!(table.frame(id).unwrap().header.generation, 2);
    }

    #[test]
    fn malformed_frames_are_ignored() {
        let mut table = WindowTable::default();
        let id = table.open_window();
        assert!(
            table
                .push_frame(id, 2, 2, 8, PixelFormat::Argb8888, vec![0; 8])
                .is_none()
        );
        assert_eq!(table.generation(id), Some(0));
    }

    #[test]
    fn removing_a_window_drops_its_frame() {
        let mut table = WindowTable::default();
        let id = table.open_window();
        table
            .push_frame(id, 1, 1, 4, PixelFormat::Argb8888, vec![0; 4])
            .unwrap();
        assert!(table.remove(id));
        assert!(table.frame(id).is_none());
    }

    #[test]
    fn popups_keep_their_parent_and_offset() {
        let mut table = WindowTable::default();
        let parent = table.open_window();
        let popup = table.open_popup(parent, 12, 34).unwrap();
        assert!(table.move_popup(popup, 20, 40));
        let info = table.list();
        let popup_info = info.iter().find(|window| window.id == popup).unwrap();
        assert_eq!(popup_info.parent, Some(parent));
        assert_eq!((popup_info.x, popup_info.y), (20, 40));
        assert!(popup_info.popup);
        assert!(!popup_info.grabbed);
        assert!(table.set_grabbed(popup, true));
        assert!(
            table
                .list()
                .iter()
                .any(|window| window.id == popup && window.grabbed)
        );
    }

    #[test]
    fn removing_a_parent_removes_its_popups() {
        let mut table = WindowTable::default();
        let parent = table.open_window();
        let popup = table.open_popup(parent, 0, 0).unwrap();
        let grandchild = table.open_popup(popup, 0, 0).unwrap();
        let removed = table.remove_tree(parent);
        assert_eq!(removed.len(), 3);
        assert!(table.list().is_empty());
        assert!(table.frame(grandchild).is_none());
    }
}
