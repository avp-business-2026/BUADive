//! Append-only human-readable command log for spoken/typed goals.
//!
//! Path: `<config root>/BUADive-Computer/logs/commands.log`
//! (on macOS: `~/Library/Application Support/BUADive-Computer/logs/commands.log`).
//! Rotates into `commands.log.1` at ~5 MB. Never writes API keys or secrets.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Soft rotate threshold (~5 MB).
pub const COMMAND_LOG_ROTATE_BYTES: u64 = 5 * 1024 * 1024;

/// Directory that holds `commands.log` (and rotated siblings).
pub fn command_log_dir() -> PathBuf {
    crate::AppConfig::config_path()
        .parent()
        .map(|p| p.join("logs"))
        .unwrap_or_else(|| std::env::temp_dir().join("buadive-logs"))
}

/// Full path to the active commands log file.
pub fn command_log_path() -> PathBuf {
    command_log_dir().join("commands.log")
}

/// Human-readable path for Settings / README.
pub fn command_log_display_path() -> String {
    #[cfg(target_os = "macos")]
    {
        return "~/Library/Application Support/BUADive-Computer/logs/commands.log".into();
    }
    #[cfg(target_os = "windows")]
    {
        return r"%APPDATA%\BUADive-Computer\logs\commands.log".into();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "~/.config/BUADive-Computer/logs/commands.log".into()
    }
}

fn local_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn redact(s: &str) -> String {
    // Scrub key-like substrings even inside JSON (no whitespace around values).
    let mut out = s.to_string();
    for pattern in ["sk-", "xai-", "Bearer ", "bearer "] {
        while let Some(idx) = out.find(pattern) {
            let rest = &out[idx..];
            let end = rest
                .find(|c: char| c == '"' || c == ',' || c == '}' || c == ' ' || c == '\n')
                .unwrap_or(rest.len());
            out.replace_range(idx..idx + end, "[redacted]");
        }
    }
    for key in ["api_key", "api-key", "apikey", "authorization", "token"] {
        // "token":"...." → "token":"[redacted]"
        let needle = format!("\"{key}\":\"");
        let mut search_from = 0;
        while let Some(rel) = out[search_from..].find(&needle) {
            let start = search_from + rel + needle.len();
            if let Some(rel_end) = out[start..].find('"') {
                let end = start + rel_end;
                out.replace_range(start..end, "[redacted]");
                search_from = start + "[redacted]".len() + 1;
            } else {
                break;
            }
        }
    }
    out
}

fn rotate_if_needed(path: &Path) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() < COMMAND_LOG_ROTATE_BYTES {
        return;
    }
    let rotated = path.with_extension("log.1");
    let _ = fs::remove_file(&rotated);
    let _ = fs::rename(path, &rotated);
}

fn append_block(body: &str) {
    let dir = command_log_dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("commands.log");
    rotate_if_needed(&path);
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let _ = file.write_all(body.as_bytes());
    let _ = file.flush();
}

/// Builder that records one spoken/typed command as a readable block.
#[derive(Debug)]
pub struct CommandLogEntry {
    started: Instant,
    lines: Vec<String>,
    closed: bool,
}

impl CommandLogEntry {
    pub fn begin(
        raw_transcript: &str,
        provider: &str,
        model: &str,
        parsed_goal: &str,
    ) -> Self {
        let mut lines = Vec::new();
        lines.push(format!("======== {}", local_timestamp()));
        lines.push(format!("transcript: {}", redact(raw_transcript.trim())));
        lines.push(format!("goal/intent: {}", redact(parsed_goal.trim())));
        lines.push(format!("provider+model: {provider} / {model}"));
        Self {
            started: Instant::now(),
            lines,
            closed: false,
        }
    }

    /// Record a partial transcript chunk that triggered (re)planning.
    pub fn partial_chunk(&mut self, chunk: &str) {
        let t = chunk.trim();
        if t.is_empty() {
            return;
        }
        self.lines
            .push(format!("  partial→plan: {}", redact(t)));
    }

    /// Update the parsed goal when the final transcript arrives or a correction replaces it.
    pub fn update_goal(&mut self, goal: &str) {
        let g = redact(goal.trim());
        if g.is_empty() {
            return;
        }
        self.lines.push(format!("goal/intent (updated): {g}"));
    }

    /// Record that pending/planned/streamed work was cancelled for a new or corrected goal.
    pub fn discarded(&mut self, reason: &str) {
        self.lines
            .push(format!("  cancelled/discarded: {}", redact(reason.trim())));
    }

    /// Latency milestone relative to speech-final / run start (ms).
    pub fn timing(&mut self, label: &str) {
        let ms = self.started.elapsed().as_millis();
        self.lines
            .push(format!("  timing: {label} +{ms} ms"));
    }

    /// Latency milestone with an absolute offset from speech-final.
    pub fn timing_at(&mut self, label: &str, since_final_ms: u64) {
        self.lines
            .push(format!("  timing: {label} +{since_final_ms} ms (from speech-final)"));
    }

    /// Record an executed action (local fast-path or streamed).
    pub fn action(&mut self, tool: &str, args: &serde_json::Value, source: ActionSource) {
        let args_s = redact(&args.to_string());
        self.lines
            .push(format!("  action [{}]: {tool} {args_s}", source.as_str()));
    }

    pub fn result_ok(&mut self, summary: &str) {
        self.lines
            .push(format!("  result: ok — {}", redact(summary.trim())));
    }

    pub fn result_err(&mut self, err: &str) {
        self.lines
            .push(format!("  result: error — {}", redact(err.trim())));
    }

    pub fn finish(mut self, success: bool, summary: &str) {
        self.write_end(if success { "success" } else { "failure" }, summary);
        self.closed = true;
        append_block(&format!("{}\n", self.lines.join("\n")));
    }

    /// Idle-gate ignore: noise / correction / non-imperative with no desktop actions.
    /// Writes `final: ignored (<kind>) (N ms) — …` so the verify harness can assert a block.
    pub fn finish_ignored(mut self, kind: &str, summary: &str) {
        let kind = kind.trim();
        self.discarded(&format!("ignored ({kind}) — no actions"));
        let ms = self.started.elapsed().as_millis();
        self.lines.push(format!(
            "final: ignored ({kind}) ({ms} ms) — {}",
            redact(summary.trim())
        ));
        self.closed = true;
        append_block(&format!("{}\n", self.lines.join("\n")));
    }

    fn write_end(&mut self, status: &str, summary: &str) {
        let ms = self.started.elapsed().as_millis();
        self.lines.push(format!(
            "final: {status} ({ms} ms) — {}",
            redact(summary.trim())
        ));
    }
}

impl Drop for CommandLogEntry {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.write_end("failure", "run ended without explicit finish");
        append_block(&format!("{}\n", self.lines.join("\n")));
    }
}

/// Write a one-shot ignored block for finals that never start a run (noise / correction /
/// non-imperative). Used by the idle event loop so `commands.log` always records a verdict.
pub fn log_ignored_utterance(transcript: &str, kind: &str, summary: &str) {
    CommandLogEntry::begin(transcript, "local", "ignored", kind).finish_ignored(kind, summary);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionSource {
    LocalFastPath,
    Streamed,
    Planned,
}

impl ActionSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::LocalFastPath => "local fast-path",
            Self::Streamed => "streamed",
            Self::Planned => "planned",
        }
    }
}

/// Test helper: write a block to an explicit path.
#[cfg(test)]
pub fn append_block_to(path: &Path, body: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(body.as_bytes())?;
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn display_path_mentions_buadive_computer_logs() {
        let p = command_log_display_path();
        assert!(p.contains("BUADive-Computer"));
        assert!(p.contains("commands.log"));
    }

    #[test]
    fn entry_records_actions_without_secrets() {
        let dir = std::env::temp_dir().join(format!(
            "buadive-cmdlog-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("commands.log");

        let mut entry = CommandLogEntry::begin(
            "open chrome",
            "xai-byok",
            "grok-test",
            "open Google Chrome",
        );
        entry.partial_chunk("open chrome");
        entry.action(
            "open_app",
            &json!({"app": "Google Chrome", "token": "sk-secret-should-not-leak-abcdef"}),
            ActionSource::LocalFastPath,
        );
        entry.result_ok("Chrome focused");
        entry.write_end("success", "Done");
        entry.closed = true;
        append_block_to(&path, &format!("{}\n", entry.lines.join("\n"))).unwrap();

        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("transcript: open chrome"));
        assert!(body.contains("local fast-path"));
        assert!(!body.contains("sk-secret-should-not-leak"));
        assert!(body.contains("final: success"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn entry_logs_goal_updates_and_discards() {
        let mut entry = CommandLogEntry::begin(
            "Uh, open another",
            "xai-byok",
            "grok-test",
            "Uh, open another",
        );
        entry.partial_chunk("Uh, open another");
        entry.discarded("new utterance — discarded stale plan/stream");
        entry.update_goal("Can you open chat?");
        entry.discarded("correction — cancelled pending actions from prior goal");
        entry.update_goal("No, can you open music?");
        assert!(entry
            .lines
            .iter()
            .any(|l| l.contains("cancelled/discarded: new utterance")));
        assert!(entry
            .lines
            .iter()
            .any(|l| l.contains("goal/intent (updated): Can you open chat?")));
        assert!(entry
            .lines
            .iter()
            .any(|l| l.contains("cancelled/discarded: correction")));
        entry.closed = true;
    }

    #[test]
    fn rotate_renames_oversized_log() {
        let dir = std::env::temp_dir().join(format!(
            "buadive-cmdlog-rotate-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("commands.log");
        {
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            // Write just over the rotate threshold.
            let chunk = vec![b'x'; 1024];
            for _ in 0..(COMMAND_LOG_ROTATE_BYTES as usize / 1024 + 1) {
                f.write_all(&chunk).unwrap();
            }
        }
        rotate_if_needed(&path);
        assert!(path.with_extension("log.1").exists());
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
