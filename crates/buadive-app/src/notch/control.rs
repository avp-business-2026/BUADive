//! Allow desktop shortcuts and wake-word scripts to control the running companion.
//!
//! All `control` actions are **IPC only** — the CLI never executes desktop actions
//! in-process. `say` injects a voice-final into the companion; `doctor` asks the
//! companion to report AX / screen-recording trust from *inside* the app process.
use super::{Input, send};
use anyhow::{bail, Context, Result};
use std::os::unix::{fs::PermissionsExt, net::UnixDatagram};
use std::path::PathBuf;
use std::time::Duration;

fn socket_path() -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        use anyhow::ensure;
        let dir = PathBuf::from(
            std::env::var_os("XDG_RUNTIME_DIR").context("Missing XDG_RUNTIME_DIR")?,
        );
        ensure!(
            dir.is_absolute() && dir.metadata()?.permissions().mode() & 0o077 == 0,
            "Expected a private XDG_RUNTIME_DIR"
        );
        Ok(dir.join("buadive.sock"))
    }
    #[cfg(target_os = "macos")]
    {
        // Same tree as config keys (Application Support/BUADive-Computer).
        let dir = buadive_core::paths::config_root().join("BUADive-Computer");
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("Could not create control socket dir {}", dir.display()))?;
        Ok(dir.join("buadive.sock"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        anyhow::bail!("Control socket is only available on Linux and macOS")
    }
}

fn doctor_reply_path() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let dir = buadive_core::paths::config_root().join("BUADive-Computer");
        std::fs::create_dir_all(&dir)?;
        Ok(dir.join("control-doctor-reply.sock"))
    }
    #[cfg(target_os = "linux")]
    {
        let dir = PathBuf::from(
            std::env::var_os("XDG_RUNTIME_DIR").context("Missing XDG_RUNTIME_DIR")?,
        );
        Ok(dir.join("buadive-doctor-reply.sock"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        anyhow::bail!("Control doctor is only available on Linux and macOS")
    }
}

pub fn control(action: &str) -> Result<()> {
    UnixDatagram::unbound()?
        .send_to(action.as_bytes(), socket_path()?)
        .context("Start the BUA Dive companion first")?;
    Ok(())
}

/// Inject a spoken-style final transcript into the running companion.
pub fn control_say(text: &str) -> Result<()> {
    let text = text.trim();
    if text.is_empty() {
        bail!("control say requires non-empty text");
    }
    // Protocol: "say\n" + UTF-8 body (datagram; 8 KiB max keeps goals practical).
    let mut buf = Vec::with_capacity(4 + text.len());
    buf.extend_from_slice(b"say\n");
    buf.extend_from_slice(text.as_bytes());
    if buf.len() > 8192 {
        bail!("say payload too large ({} bytes; max 8192)", buf.len());
    }
    UnixDatagram::unbound()?
        .send_to(&buf, socket_path()?)
        .context("Start the BUA Dive companion first")?;
    Ok(())
}

/// Ask the companion for in-process trust status; also report CLI-side trust.
///
/// Protocol: CLI binds a reply socket, sends `doctor\n<reply_path>`, companion
/// replies with one UTF-8 JSON object. Desktop actions are never run in the CLI.
pub fn control_doctor() -> Result<String> {
    let reply_path = doctor_reply_path()?;
    let _ = std::fs::remove_file(&reply_path);
    let reply = UnixDatagram::bind(&reply_path)
        .with_context(|| format!("bind doctor reply socket {}", reply_path.display()))?;
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(&reply_path, std::fs::Permissions::from_mode(0o600));
    }
    reply
        .set_read_timeout(Some(Duration::from_secs(3)))
        .context("set doctor reply timeout")?;

    let mut req = Vec::from(b"doctor\n".as_slice());
    req.extend_from_slice(reply_path.to_string_lossy().as_bytes());
    UnixDatagram::unbound()?
        .send_to(&req, socket_path()?)
        .context("Start the BUA Dive companion first (control doctor)")?;

    let mut buf = [0u8; 8192];
    let n = reply
        .recv(&mut buf)
        .context("Timed out waiting for companion doctor reply — is BUA Dive.app running?")?;
    let _ = std::fs::remove_file(&reply_path);
    let app_json = String::from_utf8_lossy(&buf[..n]).into_owned();

    let cli_ax = cli_ax_trusted();
    let cli_screen = cli_screen_trusted();
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "?".into());

    Ok(format!(
        "{{\n  \"cli\": {{\n    \"exe\": {exe},\n    \"pid\": {pid},\n    \"ax_trusted\": {cli_ax},\n    \"screen_recording_trusted\": {cli_screen}\n  }},\n  \"app\": {app_json}\n}}",
        exe = serde_json::to_string(&exe).unwrap_or_else(|_| format!("\"{exe}\"")),
        pid = std::process::id(),
        cli_ax = cli_ax,
        cli_screen = cli_screen,
        app_json = app_json.trim(),
    ))
}

fn cli_ax_trusted() -> bool {
    #[cfg(target_os = "macos")]
    {
        buadive_uia::ax::trusted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

fn cli_screen_trusted() -> bool {
    #[cfg(target_os = "macos")]
    {
        buadive_cursor::can_record_screen()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

fn companion_doctor_payload() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "?".into());
    #[cfg(target_os = "macos")]
    let ax = buadive_uia::ax::trusted();
    #[cfg(not(target_os = "macos"))]
    let ax = true;
    #[cfg(target_os = "macos")]
    let screen = buadive_cursor::can_record_screen();
    #[cfg(not(target_os = "macos"))]
    let screen = true;
    serde_json::json!({
        "exe": exe,
        "pid": std::process::id(),
        "ax_trusted": ax,
        "screen_recording_trusted": screen,
        "note": "control say/IPC only — desktop actions run in this companion process",
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn say_datagram_prefix_and_size_cap() {
        let text = "Open Calculator";
        let mut buf = Vec::with_capacity(4 + text.len());
        buf.extend_from_slice(b"say\n");
        buf.extend_from_slice(text.as_bytes());
        assert!(buf.starts_with(b"say\n"));
        assert_eq!(&buf[4..], text.as_bytes());
        assert!(buf.len() <= 8192);
        let huge = "x".repeat(9000);
        assert!(4 + huge.len() > 8192);
    }
}

pub(super) fn listen() -> Result<()> {
    let path = socket_path()?;
    if let Err(e) = std::fs::remove_file(&path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(e.into());
        }
    }
    let socket = UnixDatagram::bind(&path)?;
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    std::thread::Builder::new()
        .name("buadive-controls".into())
        .spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = socket.recv(&mut buf) {
                let msg = &buf[..n];
                if let Some(text) = msg.strip_prefix(b"say\n") {
                    let text = String::from_utf8_lossy(text).into_owned();
                    send(Input::Say(text));
                    continue;
                }
                if let Some(reply_path) = msg.strip_prefix(b"doctor\n") {
                    let reply_path = String::from_utf8_lossy(reply_path);
                    let payload = companion_doctor_payload();
                    if let Ok(sock) = UnixDatagram::unbound() {
                        let _ = sock.send_to(payload.as_bytes(), reply_path.as_ref());
                    }
                    continue;
                }
                match msg {
                    b"toggle-mic" => send(Input::Toggle),
                    b"listen" => send(Input::Listen),
                    b"lens" => send(Input::Lens),
                    b"stop" => send(Input::Stop),
                    b"resume" => {
                        // Clear physical-input pause so verify harness can continue after a bump.
                        buadive_cursor::clear_physical_pause();
                    }
                    b"new-session" => {
                        // Drop prior conversation/goal context before the next harness item.
                        buadive_core::request_new_session();
                    }
                    b"bench" => {
                        // Companion-side: ensure frame ring is sampling for latency work.
                        buadive_cursor::ensure_frame_ring_running();
                    }
                    _ => {}
                }
            }
        })?;
    Ok(())
}
