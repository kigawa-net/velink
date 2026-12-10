//! Window bookkeeping shared between the Wayland loop and IPC clients.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex};

use velink_core::BrowserKind;
use velink_ipc::{Browser, Frame, FrameHeader, PixelFormat, WindowInfo};
use velink_runtime::{
    ContainerRuntime, LaunchSpec, LocalNativeRuntime, MountSpec, RuntimeProcess, RuntimeProvider,
};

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
    /// Forwarded IME composition result.
    Text {
        window: u64,
        text: String,
    },
    /// Forwarded IME preedit with a byte-offset cursor.
    Preedit {
        window: u64,
        text: String,
        cursor: u32,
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
    Touch {
        window: u64,
        slot: u32,
        phase: velink_ipc::TouchPhase,
        x: f64,
        y: f64,
    },
    PointerLeave {
        window: u64,
    },
    /// Windows currently on screen. Others stay mapped but idle.
    SetVisible {
        windows: Vec<u64>,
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
    /// Last frame that covered the whole surface. Kept so a shell that
    /// (re)starts can seed its texture from a complete image.
    full: Option<Arc<Frame>>,
    parent: Option<u64>,
    x: i32,
    y: i32,
    popup: bool,
    grabbed: bool,
    dialog: bool,
    modal: bool,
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

    /// The launch request behind a window, following popup parents so a
    /// dialog can suspend the application that owns it.
    pub fn launch_of(&self, id: u64) -> Option<u64> {
        let mut current = id;
        for _ in 0..32 {
            let window = self.windows.get(&current)?;
            if let Some(launch) = window.launch {
                return Some(launch);
            }
            current = window.parent?;
        }
        None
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
                full: None,
                parent: None,
                x: 0,
                y: 0,
                popup: false,
                grabbed: false,
                dialog: false,
                modal: false,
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
                full: None,
                parent: Some(parent),
                x,
                y,
                popup: true,
                grabbed: false,
                dialog: false,
                modal: false,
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

    pub fn is_popup(&self, id: u64) -> bool {
        self.windows.get(&id).is_some_and(|window| window.popup)
    }

    /// Re-target an already registered window as a popup child.
    pub fn make_popup(&mut self, id: u64, parent: u64, x: i32, y: i32) -> bool {
        if id == parent || !self.windows.contains_key(&parent) {
            return false;
        }
        match self.windows.get_mut(&id) {
            Some(window) if !window.popup => {
                window.parent = Some(parent);
                window.x = x;
                window.y = y;
                window.popup = true;
                window.dialog = false;
                window.modal = false;
                true
            }
            _ => false,
        }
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

    /// Record that a toplevel is a dialog transient for `parent`. `None`
    /// clears the dialog role (the toplevel became an ordinary window).
    pub fn set_dialog_parent(&mut self, id: u64, parent: Option<u64>) -> bool {
        let parent = parent.filter(|parent| {
            self.windows
                .get(parent)
                .is_some_and(|window| !window.popup && *parent != id)
        });
        match self.windows.get_mut(&id) {
            Some(window) if !window.popup => {
                window.dialog = parent.is_some();
                window.parent = parent;
                if parent.is_none() {
                    window.modal = false;
                }
                true
            }
            _ => false,
        }
    }

    pub fn set_modal(&mut self, id: u64, modal: bool) -> bool {
        match self.windows.get_mut(&id) {
            Some(window) if window.dialog => {
                window.modal = modal;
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

    /// Store a full committed frame and return its generation.
    pub fn push_frame(
        &mut self,
        id: u64,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
        data: Vec<u8>,
    ) -> Option<u64> {
        self.push_frame_region(id, width, height, stride, format, 0, 0, width, height, data)
    }

    /// Store one damaged region of a committed frame.
    ///
    /// `data` is tightly packed: `region_width * 4` bytes per row, in RGBA
    /// byte order matching the client format. `width`/`height` stay the full
    /// surface size so the shell can update a sub-rectangle of its texture.
    #[allow(clippy::too_many_arguments)]
    pub fn push_frame_region(
        &mut self,
        id: u64,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
        region_x: u32,
        region_y: u32,
        region_width: u32,
        region_height: u32,
        data: Vec<u8>,
    ) -> Option<u64> {
        if width == 0
            || height == 0
            || region_width == 0
            || region_height == 0
            || region_x.checked_add(region_width)? > width
            || region_y.checked_add(region_height)? > height
        {
            return None;
        }
        let expected = (region_width as usize)
            .checked_mul(region_height as usize)?
            .checked_mul(4)?;
        if data.len() != expected {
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
            region_x,
            region_y,
            region_width,
            region_height,
        };
        let frame = Arc::new(Frame { header, data });
        if region_x == 0 && region_y == 0 && region_width == width && region_height == height {
            window.full = Some(Arc::clone(&frame));
        }
        window.latest = Some(frame);
        Some(window.generation)
    }

    /// Whether any frame has been captured for `id`.
    pub fn has_frame(&self, id: u64) -> bool {
        self.windows
            .get(&id)
            .is_some_and(|window| window.latest.is_some())
    }

    /// Whether a frame for `id` needs to cover the whole surface: no frame
    /// yet, no full image kept, or the surface was resized.
    pub fn needs_full_frame(&self, id: u64, width: u32, height: u32) -> bool {
        self.windows.get(&id).is_none_or(|window| {
            window.full.is_none() || window.width != width || window.height != height
        })
    }

    /// Latest committed frame, or the last full one when `full` is set.
    pub fn frame(&self, id: u64, full: bool) -> Option<Arc<Frame>> {
        let window = self.windows.get(&id)?;
        if full {
            window.full.clone().or_else(|| window.latest.clone())
        } else {
            window.latest.clone()
        }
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
                dialog: window.dialog,
                modal: window.modal,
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

/// Locate the virtual display socket without exposing the host socket path
/// to the caller. Returns `None` when the socket is not (yet) visible.
fn wayland_socket(display: &str) -> Option<std::path::PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let socket = std::path::PathBuf::from(runtime_dir).join(display);
    socket.exists().then_some(socket)
}

/// Command line and environment for a browser on the virtual display.
/// Extracted so the kiosk/private flag wiring is unit-testable without
/// spawning a real browser.
fn browser_spawn_args(
    kind: BrowserKind,
    profile: &str,
    display: &str,
    private: bool,
    kiosk: bool,
) -> (Vec<String>, Vec<(String, String)>) {
    let chromium_profile = format!("--user-data-dir={profile}");
    let (mut args, envs): (Vec<String>, Vec<(String, String)>) = match kind {
        BrowserKind::Firefox => (
            vec![
                "--no-remote".to_owned(),
                "--profile".to_owned(),
                profile.to_owned(),
            ],
            vec![
                ("WAYLAND_DISPLAY".to_owned(), display.to_owned()),
                ("MOZ_ENABLE_WAYLAND".to_owned(), "1".to_owned()),
                ("GDK_BACKEND".to_owned(), "wayland".to_owned()),
            ],
        ),
        BrowserKind::Chromium => (
            vec![
                "--ozone-platform=wayland".to_owned(),
                "--enable-features=UseOzonePlatform".to_owned(),
                "--disable-gpu".to_owned(),
                "--no-first-run".to_owned(),
                "--no-default-browser-check".to_owned(),
                chromium_profile,
            ],
            vec![("WAYLAND_DISPLAY".to_owned(), display.to_owned())],
        ),
    };
    if private {
        args.push(
            match kind {
                BrowserKind::Firefox => "--private-window",
                BrowserKind::Chromium => "--incognito",
            }
            .to_owned(),
        );
    }
    if kiosk {
        // Both engines spell chromeless fullscreen `--kiosk`.
        args.push("--kiosk".to_owned());
    }
    (args, envs)
}

/// Remove throwaway browser profiles whose owner is already gone (EB-04).
/// A crashed or SIGKILLed compositor never runs cleanup, so its profiles
/// would otherwise pile up in the temp directory. Only directories whose pid
/// no longer exists under `/proc` are removed; a live pid (including pid
/// reuse) is always kept, and failures are ignored.
pub fn sweep_stale_profiles() {
    sweep_stale_profiles_in(&std::env::temp_dir());
}

fn sweep_stale_profiles_in(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(text) = name.to_str() else {
            continue;
        };
        let Some(rest) = text.strip_prefix("velink-browser-") else {
            continue;
        };
        let Some(pid) = rest
            .split('-')
            .next()
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        if std::fs::metadata(format!("/proc/{pid}")).is_ok() {
            continue;
        }
        let _ = std::fs::remove_dir_all(entry.path());
    }
}

/// State shared by the Wayland event loop, the IPC server and launchers.
pub struct Shared {
    table: Mutex<WindowTable>,
    commands: Mutex<VecDeque<CompositorCommand>>,
    wayland_display: Mutex<String>,
    x11_display: Mutex<Option<String>>,
    host_clipboard: Mutex<(u64, String)>,
    cursor: Mutex<String>,
    runtime: Mutex<Box<dyn RuntimeProvider>>,
    containers: Mutex<ContainerRuntime>,
    /// Launch request → the runtime handle behind it, so a window can be
    /// suspended and resumed (SS-04 / SS-05). Entries are dropped when the
    /// process is reaped.
    launches: Mutex<BTreeMap<u64, Started>>,
    /// Launch request → clipboard rule for NA-16 auditing and enforcement.
    /// Windows resolve their launch: `deny` blocks bridging, `ask` bridges
    /// with a stderr audit line, `allow` bridges silently. Unknown launches
    /// allow to preserve legacy browser launches.
    clipboard_rules: Mutex<BTreeMap<u64, ClipboardRule>>,
    /// Clipboard text an `ask` application copied, held back from the host
    /// until the shell approves it. At most one transfer waits: a newer
    /// copy replaces the older one. Entries expire after
    /// `PENDING_EXPORT_TIMEOUT`.
    pending_export: Mutex<Option<PendingExport>>,
}

/// Clipboard text waiting for shell approval (NA-16 `ask` on export).
#[derive(Clone)]
struct PendingExport {
    app: String,
    text: String,
    at: std::time::Instant,
    via: &'static str,
}

/// How long an `ask` export waits for shell approval before it is
/// dropped. Approval is interactive, so the window is generous; expiry
/// fails closed (the text never reaches the host).
const PENDING_EXPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Largest `ask` export the compositor will hold for approval (4 MiB).
/// Anything bigger is dropped fail-closed with an audit line instead of
/// pinning unbounded memory on one copy.
const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;

/// Clipboard rule recorded per launch: the application name for audit
/// lines plus its manifest `permissions.clipboard` policy.
#[derive(Clone)]
struct ClipboardRule {
    app: String,
    policy: String,
}

/// A launch request that produced a running application.
#[derive(Clone)]
struct Started {
    provider: Provider,
    process: RuntimeProcess,
    /// Browser profile directory created for this launch (`--profile` /
    /// `--user-data-dir`). Removed when the process exits or the compositor
    /// shuts down, so every tab does not leak a directory in `/tmp`.
    profile: Option<std::path::PathBuf>,
}

/// Which runtime owns a launched application.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Native,
    Container,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Shared {
    /// Last-resort cleanup if the compositor exits without an explicit
    /// shutdown request: do not orphan container or browser processes.
    /// Lock failures are ignored because there is nothing left to report to.
    fn drop(&mut self) {
        if let Ok(mut runtime) = self.runtime.lock() {
            runtime.stop_all();
        }
        if let Ok(mut containers) = self.containers.lock() {
            containers.stop_all();
        }
        if let Ok(launches) = self.launches.lock() {
            Self::remove_profiles(
                launches
                    .values()
                    .filter_map(|started| started.profile.clone())
                    .collect(),
            );
        }
    }
}

impl Shared {
    pub fn new() -> Self {
        Self {
            table: Mutex::new(WindowTable::default()),
            commands: Mutex::new(VecDeque::new()),
            wayland_display: Mutex::new(String::new()),
            x11_display: Mutex::new(None),
            host_clipboard: Mutex::new((0, String::new())),
            cursor: Mutex::new("default".to_owned()),
            runtime: Mutex::new(Box::new(LocalNativeRuntime::new())),
            containers: Mutex::new(ContainerRuntime::from_env()),
            launches: Mutex::new(BTreeMap::new()),
            clipboard_rules: Mutex::new(BTreeMap::new()),
            pending_export: Mutex::new(None),
        }
    }

    pub fn set_wayland_display(&self, name: &str) {
        *self.wayland_display.lock().expect("display mutex") = name.to_owned();
    }

    pub fn wayland_display(&self) -> String {
        self.wayland_display.lock().expect("display mutex").clone()
    }

    /// X11 display served by the compositor's XWayland instance, once ready.
    pub fn set_x11_display(&self, number: u32) {
        *self.x11_display.lock().expect("x11 display mutex") = Some(format!(":{number}"));
    }

    pub fn x11_display(&self) -> Option<String> {
        self.x11_display.lock().expect("x11 display mutex").clone()
    }

    /// Start a browser on the virtual display. Returns the launch request ID.
    pub fn launch(
        &self,
        browser: Browser,
        url: &str,
        private: bool,
        kiosk: bool,
    ) -> io::Result<u64> {
        let launch = {
            let mut table = self.table.lock().expect("window table");
            table.request_launch()
        };
        self.set_clipboard_policy(launch, "browser", "allow");
        if let Err(error) = self.spawn_browser(launch, browser, url, private, kiosk, &[]) {
            self.remove_clipboard_policy(launch);
            return Err(error);
        }
        Ok(launch)
    }

    /// Spawn a browser for an already reserved launch ID. Extra environment
    /// entries come from a manifest; `WAYLAND_DISPLAY` always wins so a
    /// manifest cannot redirect the browser to the host session.
    fn spawn_browser(
        &self,
        launch: u64,
        browser: Browser,
        url: &str,
        private: bool,
        kiosk: bool,
        extra_env: &[(String, String)],
    ) -> io::Result<()> {
        let url = url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://") || url == "about:blank") {
            self.table
                .lock()
                .expect("window table")
                .cancel_launch(launch);
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "only http, https and about:blank can be launched",
            ));
        }
        let display = self.wayland_display();
        if display.is_empty() {
            self.table
                .lock()
                .expect("window table")
                .cancel_launch(launch);
            return Err(io::Error::other("Wayland display is not ready"));
        }
        let kind = match browser {
            Browser::Firefox => BrowserKind::Firefox,
            Browser::Chromium => BrowserKind::Chromium,
        };
        // Isolate the browser profile so an instance already running on the
        // host display cannot absorb the launch and leave us without a window.
        let profile =
            std::env::temp_dir().join(format!("velink-browser-{}-{launch}", std::process::id()));
        let profile_arg = profile.to_string_lossy().into_owned();
        let (args, envs) = browser_spawn_args(kind, &profile_arg, &display, private, kiosk);
        let mut spec = LaunchSpec::browser(kind, url);
        for (key, value) in envs {
            spec = spec.with_env(key, value);
        }
        for (key, value) in extra_env {
            if key == "WAYLAND_DISPLAY" {
                continue;
            }
            spec = spec.with_env(key, value);
        }
        for arg in args {
            spec = spec.with_arg(arg);
        }
        let created = self.runtime.lock().expect("runtime provider").create(&spec);
        match created {
            Ok(process) => {
                self.remember(launch, Provider::Native, process, Some(profile));
                self.reap();
                Ok(())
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

    /// Remember which runtime process a launch produced, so the window it
    /// binds to can be suspended later. Browser launches also record their
    /// throwaway profile directory for cleanup on exit.
    fn remember(
        &self,
        launch: u64,
        provider: Provider,
        process: RuntimeProcess,
        profile: Option<std::path::PathBuf>,
    ) {
        self.launches.lock().expect("launches").insert(
            launch,
            Started {
                provider,
                process,
                profile,
            },
        );
    }

    /// Delete profile directories. Best effort: the browser owns its files
    /// and a leftover is just disk waste, never a correctness issue.
    fn remove_profiles(profiles: Vec<std::path::PathBuf>) {
        for profile in profiles {
            let _ = std::fs::remove_dir_all(&profile);
        }
    }

    fn reap(&self) {
        let native = self.runtime.lock().expect("runtime provider").reap();
        let containers = self.containers.lock().expect("container runtime").reap();
        if native.is_empty() && containers.is_empty() {
            return;
        }
        // Drop handles whose process exited so a stale launch can never
        // signal an unrelated pid. The pending launch goes with them: a
        // window must not bind to an application that already died. Their
        // throwaway browser profiles go too, or every tab leaks a directory.
        let mut launches = self.launches.lock().expect("launches");
        let mut dead = Vec::new();
        let mut profiles = Vec::new();
        launches.retain(|launch, started| {
            let exited = match started.provider {
                Provider::Native => native.iter().any(|exit| exit.process == started.process),
                Provider::Container => containers
                    .iter()
                    .any(|exit| exit.process == started.process),
            };
            if exited {
                dead.push(*launch);
                profiles.extend(started.profile.clone());
            }
            !exited
        });
        drop(launches);
        if !dead.is_empty() {
            let mut table = self.table.lock().expect("window table");
            let mut policies = self.clipboard_rules.lock().expect("clipboard rules");
            for launch in dead {
                table.cancel_launch(launch);
                policies.remove(&launch);
            }
        }
        Self::remove_profiles(profiles);
    }

    pub fn list_windows(&self) -> Vec<WindowInfo> {
        self.reap();
        self.table.lock().expect("window table").list()
    }

    pub fn frame(&self, id: u64, full: bool) -> Option<Arc<Frame>> {
        self.table.lock().expect("window table").frame(id, full)
    }

    pub fn needs_full_frame(&self, id: u64, width: u32, height: u32) -> bool {
        self.table
            .lock()
            .expect("window table")
            .needs_full_frame(id, width, height)
    }

    /// Stop every application owned by either runtime. Used on shutdown so
    /// no container or browser process is orphaned when the compositor exits.
    pub fn shutdown(&self) {
        if let Ok(mut runtime) = self.runtime.lock() {
            runtime.stop_all();
        }
        if let Ok(mut containers) = self.containers.lock() {
            containers.stop_all();
        }
        // Stopped browsers never start again: their throwaway profiles are
        // disk waste from here on.
        if let Ok(mut launches) = self.launches.lock() {
            Self::remove_profiles(
                launches
                    .values()
                    .filter_map(|started| started.profile.clone())
                    .collect(),
            );
            launches.clear();
        }
    }

    /// Start an OCI application from a pinned image on the virtual display.
    ///
    /// Returns the launch request ID, which the first window binds to exactly
    /// like a browser launch. The container only ever sees the virtual
    /// display: the host Wayland socket is never passed through.
    pub fn launch_container(
        &self,
        application: &str,
        image: &str,
        command: &[String],
    ) -> io::Result<u64> {
        let display = self.wayland_display();
        if display.is_empty() {
            return Err(io::Error::other("Wayland display is not ready"));
        }
        let launch = {
            let mut table = self.table.lock().expect("window table");
            table.request_launch()
        };
        self.set_clipboard_policy(launch, application, "allow");
        let mut spec = LaunchSpec::oci(application, image, command.to_vec())
            .with_env("WAYLAND_DISPLAY", display.clone())
            .with_env("XDG_RUNTIME_DIR", "/run/velink");
        if let Some(socket) = wayland_socket(&display) {
            let target = std::path::PathBuf::from(format!("/run/velink/{display}"));
            spec = spec.with_mount(MountSpec::new(socket, target));
        }
        let created = self
            .containers
            .lock()
            .expect("container runtime")
            .create(&spec);
        match created {
            Ok(process) => {
                self.remember(launch, Provider::Container, process, None);
                self.reap();
                Ok(launch)
            }
            Err(error) => {
                self.table
                    .lock()
                    .expect("window table")
                    .cancel_launch(launch);
                self.remove_clipboard_policy(launch);
                Err(io::Error::other(error.to_string()))
            }
        }
    }

    /// Start a trusted host GUI command on the virtual display.
    ///
    /// Only `WAYLAND_DISPLAY` is pointed at the compositor; the rest of the
    /// process environment (including `XDG_RUNTIME_DIR`) is inherited. The
    /// command is not sandboxed, so callers must treat it as trusted.
    /// Extra environment entries (for example resolved `spec.env`) are
    /// applied first: the virtual display wiring always wins, so an IPC
    /// request can never redirect the child to a host display.
    pub fn launch_host(
        &self,
        application: &str,
        program: &str,
        args: &[String],
        env: &[(String, String)],
    ) -> io::Result<u64> {
        let display = self.wayland_display();
        if display.is_empty() {
            return Err(io::Error::other("Wayland display is not ready"));
        }
        let launch = {
            let mut table = self.table.lock().expect("window table");
            table.request_launch()
        };
        self.set_clipboard_policy(launch, application, "allow");
        let mut spec = LaunchSpec::command(application, program, args.to_vec());
        for (key, value) in env {
            spec = spec.with_env(key, value);
        }
        spec = spec
            .with_env("WAYLAND_DISPLAY", display)
            // Keep toolkits on the virtual display instead of silently
            // connecting to a host X11/Wayland session.
            .with_env("GDK_BACKEND", "wayland")
            .with_env("QT_QPA_PLATFORM", "wayland");
        if let Some(x11_display) = self.x11_display() {
            spec = spec.with_env("DISPLAY", x11_display);
        }
        let created = self.runtime.lock().expect("runtime provider").create(&spec);
        match created {
            Ok(process) => {
                self.remember(launch, Provider::Native, process, None);
                self.reap();
                Ok(launch)
            }
            Err(error) => {
                self.table
                    .lock()
                    .expect("window table")
                    .cancel_launch(launch);
                self.remove_clipboard_policy(launch);
                Err(io::Error::other(error.to_string()))
            }
        }
    }

    /// Start an application declared by a workspace definition. The
    /// compositor resolves manifests, env references and mounts, then routes
    /// to the same runtime used by `velink run`.
    pub fn launch_environment(&self, root: &str, application: &str) -> io::Result<u64> {
        use velink_env::RuntimePlacement;

        let environment =
            velink_env::Environment::load(std::path::Path::new(root)).map_err(io::Error::other)?;
        environment.apply().map_err(io::Error::other)?;
        let resolved = environment.resolve(application).map_err(io::Error::other)?;
        let env = environment
            .resolve_env(application)
            .map_err(io::Error::other)?;
        let display = self.wayland_display();
        if display.is_empty() {
            return Err(io::Error::other("Wayland display is not ready"));
        }

        let launch = {
            let mut table = self.table.lock().expect("window table");
            table.request_launch()
        };
        self.set_clipboard_policy(launch, application, &resolved.clipboard);
        let cancel = || {
            self.table
                .lock()
                .expect("window table")
                .cancel_launch(launch);
            self.remove_clipboard_policy(launch);
        };

        match resolved.runtime {
            RuntimePlacement::LocalNative => {
                if let Some(gui) = resolved.gui {
                    let mut spec = LaunchSpec::command(application, &gui.program, gui.args);
                    for (key, value) in &env {
                        if key != "WAYLAND_DISPLAY" {
                            spec = spec.with_env(key, value);
                        }
                    }
                    spec = spec
                        .with_env("WAYLAND_DISPLAY", display)
                        .with_env("GDK_BACKEND", "wayland")
                        .with_env("QT_QPA_PLATFORM", "wayland");
                    let created = self.runtime.lock().expect("runtime provider").create(&spec);
                    match created {
                        Ok(process) => {
                            self.remember(launch, Provider::Native, process, None);
                            self.reap();
                            Ok(launch)
                        }
                        Err(error) => {
                            cancel();
                            Err(io::Error::other(error.to_string()))
                        }
                    }
                } else if let Some(browser) = resolved.browser.as_deref() {
                    let browser = match browser {
                        "firefox" => Browser::Firefox,
                        "chromium" | "chrome" => Browser::Chromium,
                        other => {
                            cancel();
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("unknown browser {other}"),
                            ));
                        }
                    };
                    self.spawn_browser(launch, browser, &resolved.url, false, false, &env)?;
                    Ok(launch)
                } else {
                    cancel();
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{application}: set spec.browser or spec.gui"),
                    ))
                }
            }
            RuntimePlacement::LocalContainer => {
                let mut spec = match LaunchSpec::from_resolved(&resolved) {
                    Ok(spec) => spec,
                    Err(error) => {
                        cancel();
                        return Err(io::Error::other(error.to_string()));
                    }
                };
                for (key, value) in &env {
                    spec = spec.with_env(key, value);
                }
                spec = spec
                    .with_env("WAYLAND_DISPLAY", display.clone())
                    .with_env("XDG_RUNTIME_DIR", "/run/velink");
                if let Some(socket) = wayland_socket(&display) {
                    let target = std::path::PathBuf::from(format!("/run/velink/{display}"));
                    spec = spec.with_mount(MountSpec::new(socket, target));
                }
                let created = self
                    .containers
                    .lock()
                    .expect("container runtime")
                    .create(&spec);
                match created {
                    Ok(process) => {
                        self.remember(launch, Provider::Container, process, None);
                        self.reap();
                        Ok(launch)
                    }
                    Err(error) => {
                        cancel();
                        Err(io::Error::other(error.to_string()))
                    }
                }
            }
            RuntimePlacement::Remote => {
                cancel();
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("{application}: remote placement requires exkes"),
                ))
            }
        }
    }

    pub fn open_window(&self) -> u64 {
        self.table.lock().expect("window table").open_window()
    }

    /// Record the clipboard rule for a launch (NA-16): the application
    /// name for audit lines plus its manifest policy.
    pub fn set_clipboard_policy(&self, launch: u64, app: &str, policy: &str) {
        self.clipboard_rules
            .lock()
            .expect("clipboard rules")
            .insert(
                launch,
                ClipboardRule {
                    app: app.to_owned(),
                    policy: policy.to_owned(),
                },
            );
    }

    fn remove_clipboard_policy(&self, launch: u64) {
        self.clipboard_rules
            .lock()
            .expect("clipboard rules")
            .remove(&launch);
    }

    /// Hold an `ask` export back from the host until the shell approves
    /// it. Replaces any earlier pending transfer. Oversized text is
    /// dropped fail-closed (with an audit line) instead of pinning
    /// unbounded memory.
    pub fn stage_export(&self, app: &str, text: String, via: &'static str) {
        if text.len() > MAX_PENDING_BYTES {
            eprintln!(
                "velink-compositor: clipboard ask export app={app} bytes={} via={via} too large, dropped",
                text.len()
            );
            return;
        }
        eprintln!(
            "velink-compositor: clipboard ask export app={app} bytes={} via={via} awaiting approval",
            text.len()
        );
        *self.pending_export.lock().expect("pending export") = Some(PendingExport {
            app: app.to_owned(),
            text,
            at: std::time::Instant::now(),
            via,
        });
    }

    /// The pending `ask` export for the shell approval dialog: application,
    /// byte count and age. Expired entries are dropped and read as absent.
    pub fn pending_export_info(&self) -> Option<(String, u64, u64)> {
        let mut pending = self.pending_export.lock().expect("pending export");
        let export = pending.take()?;
        if export.at.elapsed() >= PENDING_EXPORT_TIMEOUT {
            eprintln!(
                "velink-compositor: clipboard ask export app={} bytes={} via={} expired",
                export.app,
                export.text.len(),
                export.via
            );
            return None;
        }
        let info = (
            export.app.clone(),
            export.text.len() as u64,
            export.at.elapsed().as_secs(),
        );
        *pending = Some(export);
        Some(info)
    }

    /// Resolve the pending `ask` export. Approving publishes the text to
    /// the host clipboard; denying drops it. Returns whether anything was
    /// pending (and unexpired).
    pub fn resolve_export(&self, approve: bool) -> bool {
        let mut pending = self.pending_export.lock().expect("pending export");
        let Some(export) = pending.take() else {
            return false;
        };
        if export.at.elapsed() >= PENDING_EXPORT_TIMEOUT {
            eprintln!(
                "velink-compositor: clipboard ask export app={} bytes={} via={} expired on resolve",
                export.app,
                export.text.len(),
                export.via
            );
            return false;
        }
        if approve {
            eprintln!(
                "velink-compositor: clipboard ask export app={} bytes={} via={} approved",
                export.app,
                export.text.len(),
                export.via
            );
            self.set_host_clipboard(export.text);
        } else {
            eprintln!(
                "velink-compositor: clipboard ask export app={} bytes={} via={} denied",
                export.app,
                export.text.len(),
                export.via
            );
        }
        true
    }

    /// The clipboard rule behind a window, following popup parents.
    /// Used for `ask` audit lines; `None` means bridge silently.
    pub fn clipboard_rule_for_window(&self, window: u64) -> Option<(String, String)> {
        let launch = self.table.lock().expect("window table").launch_of(window)?;
        self.clipboard_rules
            .lock()
            .expect("clipboard rules")
            .get(&launch)
            .map(|rule| (rule.app.clone(), rule.policy.clone()))
    }

    /// Whether the window may exchange clipboard text with the host.
    /// `deny` blocks both directions; `allow` bridges silently and `ask`
    /// bridges with a stderr audit line until the prompt UI exists.
    pub fn clipboard_allowed(&self, window: u64) -> bool {
        self.clipboard_rule_for_window(window)
            .map(|(_, policy)| policy != "deny")
            .unwrap_or(true)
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

    pub fn set_dialog_parent(&self, id: u64, parent: Option<u64>) {
        self.table
            .lock()
            .expect("window table")
            .set_dialog_parent(id, parent);
    }

    pub fn set_modal(&self, id: u64, modal: bool) {
        self.table
            .lock()
            .expect("window table")
            .set_modal(id, modal);
    }

    pub fn parent_of(&self, id: u64) -> Option<u64> {
        self.table.lock().expect("window table").parent_of(id)
    }

    pub fn is_popup(&self, id: u64) -> bool {
        self.table.lock().expect("window table").is_popup(id)
    }

    pub fn make_popup(&self, id: u64, parent: u64, x: i32, y: i32) -> bool {
        self.table
            .lock()
            .expect("window table")
            .make_popup(id, parent, x, y)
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

    /// Store one damaged region of a committed frame.
    #[allow(clippy::too_many_arguments)]
    pub fn push_frame_region(
        &self,
        id: u64,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
        region_x: u32,
        region_y: u32,
        region_width: u32,
        region_height: u32,
        data: Vec<u8>,
    ) {
        self.table.lock().expect("window table").push_frame_region(
            id,
            width,
            height,
            stride,
            format,
            region_x,
            region_y,
            region_width,
            region_height,
            data,
        );
    }

    pub fn set_visible(&self, windows: Vec<u64>) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::SetVisible { windows });
    }

    pub fn has_frame(&self, id: u64) -> bool {
        self.table.lock().expect("window table").has_frame(id)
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
        // A suspended application never reads the close request, so let it
        // run again first; best effort, a stale handle simply does nothing.
        let _ = self.resume_window(window);
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::Close { window });
    }

    /// Freeze the application behind `window` (SS-04). The window keeps its
    /// last frame; only the process stops.
    pub fn suspend_window(&self, window: u64) -> io::Result<()> {
        self.set_suspended(window, true)
    }

    /// Thaw a window frozen with [`Shared::suspend_window`] (SS-05).
    pub fn resume_window(&self, window: u64) -> io::Result<()> {
        self.set_suspended(window, false)
    }

    fn set_suspended(&self, window: u64, suspend: bool) -> io::Result<()> {
        let launch = self
            .table
            .lock()
            .expect("window table")
            .launch_of(window)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("window {window} has no application process"),
                )
            })?;
        let started = self
            .launches
            .lock()
            .expect("launches")
            .get(&launch)
            .cloned()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("window {window}: the application is no longer running"),
                )
            })?;
        let operation = if suspend { "suspend" } else { "resume" };
        let result = match started.provider {
            Provider::Native => {
                let mut runtime = self.runtime.lock().expect("runtime provider");
                if suspend {
                    runtime.suspend(started.process)
                } else {
                    runtime.resume(started.process)
                }
            }
            Provider::Container => {
                let mut containers = self.containers.lock().expect("container runtime");
                if suspend {
                    containers.suspend(started.process)
                } else {
                    containers.resume(started.process)
                }
            }
        };
        result.map_err(|error| {
            io::Error::other(format!("could not {operation} window {window}: {error}"))
        })
    }

    pub fn focus(&self, window: u64) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::Focus { window });
    }

    /// Forward an IME composition result to a window's text input.
    pub fn text(&self, window: u64, text: String) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::Text { window, text });
    }

    /// Forward IME preedit (uncommitted composition) to a window.
    pub fn preedit(&self, window: u64, text: String, cursor: u32) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::Preedit {
                window,
                text,
                cursor,
            });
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

    pub fn touch(&self, window: u64, slot: u32, phase: velink_ipc::TouchPhase, x: f64, y: f64) {
        self.commands
            .lock()
            .expect("commands")
            .push_back(CompositorCommand::Touch {
                window,
                slot,
                phase,
                x,
                y,
            });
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
    use velink_runtime::ContainerConfig;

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
    fn clipboard_deny_blocks_only_the_denied_window() {
        let shared = Shared::new();
        shared.set_wayland_display("wayland-99");
        // Simulate two manifest launches without spawning processes: bind
        // each window to its launch in order.
        let denied = {
            let mut table = shared.table.lock().expect("window table");
            table.request_launch()
        };
        shared.set_clipboard_policy(denied, "quitter", "deny");
        let allowed = {
            let mut table = shared.table.lock().expect("window table");
            table.request_launch()
        };
        shared.set_clipboard_policy(allowed, "editor", "allow");
        let denied_window = shared.open_window();
        let allowed_window = shared.open_window();
        assert!(!shared.clipboard_allowed(denied_window));
        assert!(shared.clipboard_allowed(allowed_window));
        // `ask` keeps bridging until the prompt UI exists; unknown windows
        // (no launch binding) also allow so legacy tabs keep working.
        shared.set_clipboard_policy(allowed, "editor", "ask");
        assert!(shared.clipboard_allowed(allowed_window));
        assert!(shared.clipboard_allowed(u64::MAX));
        // Audit lines attribute the window to its application and policy.
        assert_eq!(
            shared.clipboard_rule_for_window(denied_window),
            Some(("quitter".to_owned(), "deny".to_owned()))
        );
        assert_eq!(
            shared.clipboard_rule_for_window(allowed_window),
            Some(("editor".to_owned(), "ask".to_owned()))
        );
        assert_eq!(shared.clipboard_rule_for_window(u64::MAX), None);
    }

    #[test]
    fn ask_exports_wait_for_approval_and_expire_closed() {
        let shared = Shared::new();
        assert_eq!(shared.pending_export_info(), None);
        assert!(!shared.resolve_export(true));
        shared.stage_export("editor", "secret".to_owned(), "wayland");
        let (app, bytes, _) = shared.pending_export_info().unwrap();
        assert_eq!(app, "editor");
        assert_eq!(bytes, 6);
        // Denying drops the text: nothing reaches the host clipboard.
        assert!(shared.resolve_export(false));
        assert_eq!(shared.pending_export_info(), None);
        assert_eq!(shared.host_clipboard(), (0, String::new()));
        // Approving publishes it.
        shared.stage_export("editor", "hello".to_owned(), "x11");
        assert!(shared.resolve_export(true));
        assert_eq!(shared.pending_export_info(), None);
        assert_eq!(shared.host_clipboard().1, "hello");
        // Expired entries read as absent and resolve as nothing pending.
        shared.stage_export("editor", "stale".to_owned(), "wayland");
        {
            let mut pending = shared.pending_export.lock().expect("pending export");
            let export = pending.as_mut().unwrap();
            export.at -= super::PENDING_EXPORT_TIMEOUT + std::time::Duration::from_secs(1);
        }
        assert_eq!(shared.pending_export_info(), None);
        assert!(!shared.resolve_export(true));
        assert_eq!(shared.host_clipboard().1, "hello");
        // Oversized exports never reach the pending slot.
        shared.stage_export(
            "editor",
            "x".repeat(super::MAX_PENDING_BYTES + 1),
            "wayland",
        );
        assert_eq!(shared.pending_export_info(), None);
        assert!(!shared.resolve_export(true));
    }
    /// container. Lets the compositor path be tested without Podman.
    fn stub_container_bin(log: &std::path::Path) -> std::path::PathBuf {
        let dir = log.parent().unwrap().join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("podman-stub");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\nprintf 'WAYLAND_DISPLAY=%s\\n' \"$WAYLAND_DISPLAY\" >> {}\n",
                log.display(),
                log.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            // Sync so the stub is never executed while still being flushed.
            std::fs::File::open(&stub).unwrap().sync_all().unwrap()
        }
        stub
    }

    #[test]
    fn environment_launches_resolve_manifest_and_env() {
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("env.txt");
        let stub = directory.path().join("app-stub");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nprintf '%s:%s' \"$WAYLAND_DISPLAY\" \"$LOG_LEVEL\" > {}\n",
                log.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::File::open(&stub).unwrap().sync_all().unwrap()
        }
        std::fs::create_dir_all(directory.path().join("applications")).unwrap();
        std::fs::write(
            directory.path().join("workspace.yaml"),
            "apiVersion: velink.io/v1alpha1\nkind: Workspace\nmetadata:\n  name: env\nspec:\n  applications:\n    - ref: applications/term.yaml\n",
        )
        .unwrap();
        std::fs::write(
            directory.path().join("applications/term.yaml"),
            format!(
                "apiVersion: velink.io/v1alpha1\nkind: Application\nmetadata:\n  name: term\nspec:\n  runtime:\n    placement: local-native\n  gui:\n    program: {}\n  env:\n    - name: LOG_LEVEL\n      value: debug\n",
                stub.display()
            ),
        )
        .unwrap();

        let shared = Shared::new();
        shared.set_wayland_display("wayland-99");
        let root = directory.path().to_string_lossy().into_owned();
        let launch = shared.launch_environment(&root, "term").unwrap();
        assert!(launch > 0);

        let mut reaped = 0;
        for _ in 0..100 {
            reaped += shared
                .runtime
                .lock()
                .expect("runtime provider")
                .reap()
                .len();
            if reaped > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(reaped, 1);
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "wayland-99:debug");
    }

    #[test]
    fn host_launches_run_with_the_virtual_display() {
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("display.txt");
        let env_log = directory.path().join("env.txt");
        let stub = directory.path().join("app-stub");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nprintf '%s' \"$WAYLAND_DISPLAY\" > {}\nprintf '%s' \"$VELINK_TEST_GUI_ENV\" > {}\n",
                log.display(),
                env_log.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::File::open(&stub).unwrap().sync_all().unwrap()
        }
        let shared = Shared::new();
        shared.set_wayland_display("wayland-99");
        let program = stub.to_string_lossy().into_owned();
        let launch = shared
            .launch_host(
                "terminal",
                &program,
                &[],
                &[
                    ("VELINK_TEST_GUI_ENV".to_owned(), "from-ipc".to_owned()),
                    // A request must never redirect the child to a host
                    // display: the virtual display wiring always wins.
                    ("WAYLAND_DISPLAY".to_owned(), "wayland-evil".to_owned()),
                ],
            )
            .unwrap();
        assert!(launch > 0);

        let mut reaped = 0;
        for _ in 0..100 {
            reaped += shared
                .runtime
                .lock()
                .expect("runtime provider")
                .reap()
                .len();
            if reaped > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(reaped, 1);
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "wayland-99");
        assert_eq!(std::fs::read_to_string(&env_log).unwrap(), "from-ipc");
    }

    /// The state column of `/proc/<pid>/stat` (`T` means stopped). `None`
    /// when the process is already gone.
    fn process_state(pid: u32) -> Option<char> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        text.rsplit_once(')')?.1.trim().chars().next()
    }

    fn wait_for_state(pid: u32, wanted: char) {
        let mut last = None;
        for _ in 0..500 {
            match process_state(pid) {
                Some(found) if found == wanted => return,
                other => last = other,
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("pid {pid} never reached {wanted}, last seen {last:?}");
    }

    #[test]
    fn suspending_a_window_freezes_its_application() {
        let shared = Shared::new();
        shared.set_wayland_display("wayland-99");
        // A plain `sleep` avoids creating an executable the test would have to
        // exec straight after writing it (ETXTBSY under parallel tests).
        let launch = shared
            .launch_host("sleeper", "sleep", &["30".to_owned()], &[])
            .unwrap();
        // The first window to appear binds to the pending launch, exactly as
        // a real client does.
        let window = shared.open_window();

        shared.suspend_window(window).unwrap();
        let started = shared.launches.lock().expect("launches")[&launch].clone();
        wait_for_state(started.process.id, 'T');

        shared.resume_window(window).unwrap();
        wait_for_state(started.process.id, 'S');

        shared.shutdown();
    }

    #[test]
    fn suspending_a_window_without_an_application_is_reported() {
        let shared = Shared::new();
        shared.set_wayland_display("wayland-99");
        let window = shared.open_window();
        let error = shared.suspend_window(window).unwrap_err();
        assert!(error.to_string().contains("no application process"));
        let error = shared.resume_window(window).unwrap_err();
        assert!(error.to_string().contains("no application process"));
    }

    #[test]
    fn reaping_an_exited_launch_removes_its_browser_profile() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("velink-browser-test");
        std::fs::create_dir_all(&profile).unwrap();

        let shared = Shared::new();
        shared.set_wayland_display("wayland-99");
        // `true` exits immediately; attach a fake profile to its entry, the
        // way `spawn_browser` attaches the real one.
        let launch = shared.launch_host("quitter", "true", &[], &[]).unwrap();
        shared
            .launches
            .lock()
            .expect("launches")
            .get_mut(&launch)
            .expect("launch entry")
            .profile = Some(profile.clone());

        for _ in 0..200 {
            shared.reap();
            if !shared
                .launches
                .lock()
                .expect("launches")
                .contains_key(&launch)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !shared
                .launches
                .lock()
                .expect("launches")
                .contains_key(&launch),
            "the exited launch should be reaped"
        );
        assert!(!profile.exists(), "the browser profile should be gone");
    }

    #[test]
    fn shutdown_removes_leftover_browser_profiles() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("velink-browser-test");
        std::fs::create_dir_all(&profile).unwrap();

        let shared = Shared::new();
        shared.set_wayland_display("wayland-99");
        let launch = shared
            .launch_host("sleeper", "sleep", &["30".to_owned()], &[])
            .unwrap();
        shared
            .launches
            .lock()
            .expect("launches")
            .get_mut(&launch)
            .expect("launch entry")
            .profile = Some(profile.clone());

        shared.shutdown();
        assert!(!profile.exists(), "the browser profile should be gone");
        assert!(
            shared.launches.lock().expect("launches").is_empty(),
            "no launch survives shutdown"
        );
    }

    #[test]
    fn startup_sweep_removes_only_dead_profiles() {
        let directory = tempfile::tempdir().unwrap();
        // A pid that cannot exist.
        let dead = directory.path().join("velink-browser-4294967295-7");
        std::fs::create_dir_all(&dead).unwrap();
        let mut sleeper = std::process::Command::new("sleep")
            .arg("30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let live = directory
            .path()
            .join(format!("velink-browser-{}-9", sleeper.id()));
        std::fs::create_dir_all(&live).unwrap();
        let other = directory.path().join("unrelated");
        std::fs::create_dir_all(&other).unwrap();

        sweep_stale_profiles_in(directory.path());

        assert!(!dead.exists(), "the dead profile should be gone");
        assert!(live.exists(), "the live profile must be kept");
        assert!(other.exists(), "unrelated directories are untouched");

        let _ = sleeper.kill();
        let _ = sleeper.wait();
        let _ = std::fs::remove_dir_all(&live);
    }

    #[test]
    fn browser_args_carry_private_and_kiosk_flags() {
        let (args, envs) =
            browser_spawn_args(BrowserKind::Firefox, "/tmp/p", "wayland-9", false, false);
        assert!(args.contains(&"--no-remote".to_owned()));
        assert!(args.contains(&"--profile".to_owned()));
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--kiosk" || arg == "--private-window")
        );
        assert!(
            envs.iter()
                .any(|(key, value)| key == "WAYLAND_DISPLAY" && value == "wayland-9")
        );

        let (args, _) = browser_spawn_args(BrowserKind::Firefox, "/tmp/p", "wayland-9", true, true);
        assert!(args.contains(&"--private-window".to_owned()));
        assert!(args.contains(&"--kiosk".to_owned()));

        let (args, envs) =
            browser_spawn_args(BrowserKind::Chromium, "/tmp/p", "wayland-9", false, true);
        assert!(!args.contains(&"--incognito".to_owned()));
        assert!(args.contains(&"--kiosk".to_owned()));
        assert!(
            args.iter()
                .any(|arg| arg.starts_with("--user-data-dir=/tmp/p"))
        );
        assert!(
            envs.iter()
                .any(|(key, value)| key == "WAYLAND_DISPLAY" && value == "wayland-9")
        );

        let (args, _) =
            browser_spawn_args(BrowserKind::Chromium, "/tmp/p", "wayland-9", true, false);
        assert!(args.contains(&"--incognito".to_owned()));
        assert!(!args.iter().any(|arg| arg == "--kiosk"));
    }

    #[test]
    fn dialogs_suspend_the_application_that_owns_them() {
        let mut table = WindowTable::default();
        let launch = table.request_launch();
        let owner = table.open_window();
        let dialog = table.open_popup(owner, 4, 4).unwrap();
        assert_eq!(table.launch_of(owner), Some(launch));
        assert_eq!(table.launch_of(dialog), Some(launch));
        // An unrelated window has nothing to suspend.
        let other = table.open_window();
        assert_eq!(table.launch_of(other), None);
    }

    #[test]
    fn container_launches_reach_the_container_cli() {
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("args.log");
        let stub = stub_container_bin(&log);
        let shared = Shared::new();
        // Point this instance at the stub without affecting other tests that
        // construct their own Shared.
        *shared.containers.lock().expect("container runtime") =
            ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        shared.set_wayland_display("wayland-99");

        let image = "example.com/editor@sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let launch = shared
            .launch_container("editor", image, &["/bin/editor".to_owned()])
            .unwrap();
        assert!(launch > 0);

        // The stub exits immediately; wait for it, then check the log.
        let mut collected = 0;
        for _ in 0..100 {
            collected += shared.containers.lock().expect("runtime").reap().len();
            if collected > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(collected, 1);
        let recorded = std::fs::read_to_string(&log).unwrap();
        assert!(recorded.contains(image), "{recorded}");
        assert!(recorded.contains("--read-only"), "{recorded}");
        assert!(recorded.contains("--network=none"), "{recorded}");
        assert!(
            recorded.contains("WAYLAND_DISPLAY=wayland-99"),
            "{recorded}"
        );
    }

    #[test]
    fn unpinned_container_images_are_rejected_before_spawning() {
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("args.log");
        let stub = stub_container_bin(&log);
        let shared = Shared::new();
        *shared.containers.lock().expect("container runtime") =
            ContainerRuntime::new(ContainerConfig::new(stub.to_string_lossy()));
        shared.set_wayland_display("wayland-99");

        let result = shared.launch_container("editor", "example.com/editor:latest", &[]);
        assert!(result.is_err());
        assert!(!log.exists(), "stub must not run for unpinned images");
    }

    #[test]
    fn container_launches_need_a_display() {
        let shared = Shared::new();
        let result = shared.launch_container(
            "editor",
            "example.com/editor@sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            &[],
        );
        assert!(result.is_err());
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
        assert_eq!(table.frame(id, false).unwrap().header.generation, 2);
    }

    #[test]
    fn partial_frames_keep_a_full_image_for_new_shells() {
        let mut table = WindowTable::default();
        let id = table.open_window();
        assert!(table.needs_full_frame(id, 4, 2));
        table
            .push_frame(id, 4, 2, 16, PixelFormat::Xrgb8888, vec![0; 32])
            .unwrap();
        assert!(!table.needs_full_frame(id, 4, 2));

        table
            .push_frame_region(id, 4, 2, 16, PixelFormat::Xrgb8888, 1, 0, 2, 2, vec![9; 16])
            .unwrap();
        assert_eq!(
            table.frame(id, false).unwrap().header.region(),
            (1, 0, 2, 2)
        );
        assert_eq!(table.frame(id, true).unwrap().header.region(), (0, 0, 4, 2));
        // A resize needs a fresh full frame before partials are meaningful.
        assert!(table.needs_full_frame(id, 8, 2));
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
        assert!(table.frame(id, false).is_none());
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
        assert!(table.frame(grandchild, false).is_none());
    }
}
