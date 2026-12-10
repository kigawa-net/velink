//! Velink virtual Wayland compositor daemon.
//!
//! Starts a Smithay display, launches browsers into it, and serves window
//! frames and control requests to the shell over a Unix socket.

use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use velink_ipc::{Request, Response, read_message, write_message};
use wayland_compositor::windows::Shared;

fn main() -> io::Result<()> {
    let (socket_path, display_name) = match parse_args() {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("velink-compositor: {message}");
            eprintln!("usage: velink-compositor [--socket PATH] [--wayland-display NAME]");
            std::process::exit(2);
        }
    };

    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let shared = Arc::new(Shared::new());
    // A previous compositor may have died without running cleanup (crash or
    // SIGKILL), leaving its throwaway browser profiles behind.
    wayland_compositor::windows::sweep_stale_profiles();
    let wayland = wayland_compositor::server::spawn(Arc::clone(&shared), display_name.as_deref())?;

    // Bind the IPC socket only after the display is ready, so a successful
    // connect also means `Launch` can use the display name.
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
    }
    eprintln!(
        "velink-compositor: WAYLAND_DISPLAY={wayland} socket={}",
        socket_path.display()
    );

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let shared = Arc::clone(&shared);
                thread::spawn(move || {
                    if let Err(error) = handle_client(stream, shared) {
                        eprintln!("velink-compositor: client disconnected: {error}");
                    }
                });
            }
            Err(error) => eprintln!("velink-compositor: accept failed: {error}"),
        }
    }
    Ok(())
}

fn parse_args() -> Result<(PathBuf, Option<String>), String> {
    let mut socket = default_socket_path();
    let mut display = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => socket = PathBuf::from(args.next().ok_or("--socket needs a path")?),
            "--wayland-display" => {
                display = Some(args.next().ok_or("--wayland-display needs a name")?)
            }
            "--help" | "-h" => {
                return Err("help requested".to_owned());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok((socket, display))
}

fn default_socket_path() -> PathBuf {
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime).join("velink-compositor.sock");
    }
    std::env::temp_dir().join("velink-compositor.sock")
}

fn handle_client(mut stream: UnixStream, shared: Arc<Shared>) -> io::Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    loop {
        let (request, payload) = match read_message::<_, Request>(&mut stream) {
            Ok(message) => message,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error),
        };
        if matches!(&request, Request::GetClipboard) {
            let (generation, text) = shared.host_clipboard();
            write_message(
                &mut stream,
                &Response::Clipboard { generation },
                text.as_bytes(),
            )?;
            continue;
        }
        if matches!(&request, Request::SetClipboard) {
            let response = match String::from_utf8(payload) {
                Ok(text) => {
                    shared.set_clipboard(text);
                    Response::Ok
                }
                Err(_) => Response::Error {
                    message: "clipboard is not valid UTF-8".to_owned(),
                },
            };
            write_message(&mut stream, &response, &[])?;
            continue;
        }
        if matches!(&request, Request::GetPendingExport) {
            match shared.pending_export_info() {
                Some((app, bytes, age_secs)) => write_message(
                    &mut stream,
                    &Response::PendingExport {
                        app,
                        bytes,
                        age_secs,
                    },
                    &[],
                )?,
                None => write_message(&mut stream, &Response::NoPendingExport, &[])?,
            };
            continue;
        }
        if let Request::ResolvePendingExport { approve } = &request {
            let had_pending = shared.resolve_export(*approve);
            write_message(&mut stream, &Response::ResolvedExport { had_pending }, &[])?;
            continue;
        }
        if !payload.is_empty() {
            write_message(
                &mut stream,
                &Response::Error {
                    message: "requests must not carry a payload".to_owned(),
                },
                &[],
            )?;
            continue;
        }

        let response = match request {
            Request::GetFrame { window, full } => {
                match shared.frame(window, full) {
                    Some(frame) => write_message(
                        &mut stream,
                        &Response::Frame {
                            frame: frame.header.clone(),
                        },
                        &frame.data,
                    )?,
                    None => write_message(
                        &mut stream,
                        &Response::Error {
                            message: "unknown window".to_owned(),
                        },
                        &[],
                    )?,
                }
                continue;
            }
            Request::SetVisible { windows } => {
                shared.set_visible(windows);
                Response::Ok
            }
            Request::ListWindows => Response::Windows {
                windows: shared.list_windows(),
            },
            Request::Launch {
                browser,
                url,
                private,
                kiosk,
            } => match shared.launch(browser, &url, private, kiosk) {
                Ok(launch) => Response::Launched { launch },
                Err(error) => Response::Error {
                    message: error.to_string(),
                },
            },
            Request::LaunchContainer {
                application,
                image,
                command,
            } => match shared.launch_container(&application, &image, &command) {
                Ok(launch) => Response::Launched { launch },
                Err(error) => Response::Error {
                    message: error.to_string(),
                },
            },
            Request::LaunchHost {
                application,
                program,
                args,
                env,
            } => match shared.launch_host(&application, &program, &args, &env) {
                Ok(launch) => Response::Launched { launch },
                Err(error) => Response::Error {
                    message: error.to_string(),
                },
            },
            Request::LaunchEnvironment {
                environment,
                application,
            } => match shared.launch_environment(&environment, &application) {
                Ok(launch) => Response::Launched { launch },
                Err(error) => Response::Error {
                    message: error.to_string(),
                },
            },
            Request::Resize {
                window,
                width,
                height,
            } => {
                shared.resize(window, width, height);
                Response::Ok
            }
            Request::CloseWindow { window } => {
                shared.close_window(window);
                Response::Ok
            }
            Request::Suspend { window } => match shared.suspend_window(window) {
                Ok(()) => Response::Ok,
                Err(error) => Response::Error {
                    message: error.to_string(),
                },
            },
            Request::Resume { window } => match shared.resume_window(window) {
                Ok(()) => Response::Ok,
                Err(error) => Response::Error {
                    message: error.to_string(),
                },
            },
            Request::Focus { window } => {
                shared.focus(window);
                Response::Ok
            }
            Request::Key {
                window,
                keycode,
                pressed,
            } => {
                shared.key(window, keycode, pressed);
                Response::Ok
            }
            Request::PointerMotion { window, x, y } => {
                shared.pointer_motion(window, x, y);
                Response::Ok
            }
            Request::PointerButton {
                window,
                button,
                pressed,
                x,
                y,
            } => {
                shared.pointer_button(window, button, pressed, x, y);
                Response::Ok
            }
            Request::PointerAxis {
                window,
                x,
                y,
                vertical,
                horizontal,
            } => {
                shared.pointer_axis(window, x, y, vertical, horizontal);
                Response::Ok
            }
            Request::Touch {
                window,
                slot,
                phase,
                x,
                y,
            } => {
                shared.touch(window, slot, phase, x, y);
                Response::Ok
            }
            Request::PointerLeave { window } => {
                shared.pointer_leave(window);
                Response::Ok
            }
            Request::Text { window, text } => {
                shared.text(window, text);
                Response::Ok
            }
            Request::Preedit {
                window,
                text,
                cursor,
            } => {
                shared.preedit(window, text, cursor);
                Response::Ok
            }
            Request::SetClipboard => Response::Ok,
            Request::GetClipboard => Response::Ok,
            Request::GetPendingExport => Response::Ok,
            Request::ResolvePendingExport { .. } => Response::Ok,
            Request::GetCursor => Response::Cursor {
                name: shared.cursor(),
            },
            Request::Shutdown => {
                // Answer first while the client may still listen, then stop
                // every owned application and exit. Fire-and-forget senders
                // get connection closure instead of `Ok`; both mean done.
                let _ = write_message(&mut stream, &Response::Ok, &[]);
                shared.shutdown();
                std::process::exit(0)
            }
        };
        write_message(&mut stream, &response, &[])?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End-to-end approval flow through the real IPC dispatch: staged
    /// export is visible as metadata only, approval publishes it to the
    /// host clipboard, and the slot reads empty afterwards.
    #[test]
    fn pending_export_approval_round_trips_over_ipc() {
        let shared = Arc::new(Shared::new());
        shared.stage_export("editor", "hello".to_owned(), "wayland");
        let (mut client, server) = UnixStream::pair().unwrap();
        let worker = {
            let shared = Arc::clone(&shared);
            thread::spawn(move || handle_client(server, shared))
        };
        let mut round_trip = |request: &Request| -> (Response, Vec<u8>) {
            write_message(&mut client, request, &[]).unwrap();
            read_message::<_, Response>(&mut client).unwrap()
        };
        match round_trip(&Request::GetPendingExport) {
            (Response::PendingExport { app, bytes, .. }, payload) => {
                assert_eq!(app, "editor");
                assert_eq!(bytes, 5);
                assert!(payload.is_empty());
            }
            other => panic!("unexpected reply: {other:?}"),
        }
        match round_trip(&Request::ResolvePendingExport { approve: true }) {
            (Response::ResolvedExport { had_pending }, _) => assert!(had_pending),
            other => panic!("unexpected reply: {other:?}"),
        }
        assert_eq!(shared.host_clipboard().1, "hello");
        match round_trip(&Request::GetPendingExport) {
            (Response::NoPendingExport, _) => {}
            other => panic!("unexpected reply: {other:?}"),
        }
        drop(client);
        worker.join().unwrap().unwrap();
    }

    /// Denial drops the text: nothing reaches the host clipboard.
    #[test]
    fn pending_export_denial_drops_over_ipc() {
        let shared = Arc::new(Shared::new());
        shared.stage_export("editor", "secret".to_owned(), "x11");
        let (mut client, server) = UnixStream::pair().unwrap();
        let worker = {
            let shared = Arc::clone(&shared);
            thread::spawn(move || handle_client(server, shared))
        };
        let mut round_trip = |request: &Request| -> (Response, Vec<u8>) {
            write_message(&mut client, request, &[]).unwrap();
            read_message::<_, Response>(&mut client).unwrap()
        };
        match round_trip(&Request::ResolvePendingExport { approve: false }) {
            (Response::ResolvedExport { had_pending }, _) => assert!(had_pending),
            other => panic!("unexpected reply: {other:?}"),
        }
        assert_eq!(shared.host_clipboard(), (0, String::new()));
        drop(client);
        worker.join().unwrap().unwrap();
    }
}
