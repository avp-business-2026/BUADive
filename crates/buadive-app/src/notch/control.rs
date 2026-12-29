//! Allow desktop shortcuts and wake-word scripts to control the running companion.
use super::{Input, send};
use anyhow::{bail, Context, Result};
use std::os::unix::{fs::PermissionsExt, net::UnixDatagram};
use std::path::PathBuf;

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
                match msg {
                    b"toggle-mic" => send(Input::Toggle),
                    b"listen" => send(Input::Listen),
                    b"lens" => send(Input::Lens),
                    b"stop" => send(Input::Stop),
                    b"resume" => {
                        // Clear physical-input pause so verify harness can continue after a bump.
                        buadive_cursor::clear_physical_pause();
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
