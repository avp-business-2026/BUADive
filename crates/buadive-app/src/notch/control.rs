//! Allow desktop shortcuts and wake-word scripts to control the running companion.
use super::{Input, send};
use anyhow::{Context, Result};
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
            let mut buf = [0; 32];
            while let Ok(n) = socket.recv(&mut buf) {
                match &buf[..n] {
                    b"toggle-mic" => send(Input::Toggle),
                    b"listen" => send(Input::Listen),
                    b"lens" => send(Input::Lens),
                    b"stop" => send(Input::Stop),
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
