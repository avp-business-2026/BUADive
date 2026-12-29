//! Verification-mode personal-data denylist and incomplete-utterance helpers.
//!
//! When the Mac verify harness is active (`BUADIVE_CONFIRM_POLICY=auto-allow-safe-apps`
//! or the `verify-confirm-policy` marker file), the companion must never open or control
//! personal-data apps (Notes, Mail, …). The harness also fail-fasts on the same list.

use std::sync::atomic::{AtomicBool, Ordering};

/// Personal-data apps the verify harness must never drive.
pub const PERSONAL_DATA_APPS: &[&str] = &[
    "notes",
    "mail",
    "messages",
    "photos",
    "reminders",
    "contacts",
    "calendar",
    "facetime",
    "wallet",
    "passwords",
    "keychain",
];

/// Display names / aliases that map onto [`PERSONAL_DATA_APPS`].
const PERSONAL_ALIASES: &[&str] = &[
    "apple notes",
    "apple mail",
    "apple messages",
    "imessage",
    "apple photos",
    "photo booth",
    "apple reminders",
    "apple contacts",
    "address book",
    "apple calendar",
    "apple facetime",
    "apple wallet",
    "passwords",
    "keychain access",
    "com.apple.notes",
    "com.apple.mail",
    "com.apple.mobilemail",
    "com.apple.iphonesms",
    "com.apple.photos",
    "com.apple.reminders",
    "com.apple.addressbook",
    "com.apple.ical",
    "com.apple.facetime",
];

static NEW_SESSION_REQUESTED: AtomicBool = AtomicBool::new(false);

/// True when the Mac verify harness (or an equivalent env) is active.
pub fn is_verify_mode() -> bool {
    let policy = std::env::var("BUADIVE_CONFIRM_POLICY")
        .ok()
        .or_else(|| {
            let path = crate::config::AppConfig::config_path()
                .parent()
                .map(|p| p.join("verify-confirm-policy"));
            path.and_then(|p| std::fs::read_to_string(p).ok())
        })
        .unwrap_or_default();
    policy.trim().eq_ignore_ascii_case("auto-allow-safe-apps")
}

/// Return the denied token if `name` (app, title, URL blob) matches the personal-data list.
pub fn personal_data_app_hit(name: &str) -> Option<&'static str> {
    let low = name.to_ascii_lowercase();
    // Prefer longer aliases first so "keychain access" wins over bare "keychain".
    for alias in PERSONAL_ALIASES {
        if word_contains(&low, alias) {
            // Map alias back to a canonical denied token when possible.
            for d in PERSONAL_DATA_APPS {
                if alias.contains(d) {
                    return Some(*d);
                }
            }
            return Some(alias);
        }
    }
    for d in PERSONAL_DATA_APPS {
        if word_contains(&low, d) {
            return Some(*d);
        }
    }
    None
}

fn word_contains(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    // Word-boundary-ish: avoid matching "calendar" inside unrelated tokens when glued,
    // but allow "Apple Notes", "notes.app", URLs with /notes, etc.
    let bytes = hay.as_bytes();
    let n = needle.as_bytes();
    let mut start = 0;
    while start + n.len() <= bytes.len() {
        if hay[start..].starts_with(needle) {
            let before_ok = start == 0
                || !bytes[start - 1].is_ascii_alphanumeric();
            let after = start + n.len();
            let after_ok = after >= bytes.len() || !bytes[after].is_ascii_alphanumeric();
            if before_ok && after_ok {
                return true;
            }
        }
        start += 1;
    }
    false
}

/// When verify mode is on, refuse launching/controlling a personal-data app.
pub fn block_personal_in_verify(app_or_target: &str) -> Option<&'static str> {
    if !is_verify_mode() {
        return None;
    }
    personal_data_app_hit(app_or_target)
}

/// Harness asks the companion to drop prior conversation context before the next item.
pub fn request_new_session() {
    NEW_SESSION_REQUESTED.store(true, Ordering::SeqCst);
}

/// Companion event loop: take a pending new-session request (clears the flag).
pub fn take_new_session_request() -> bool {
    NEW_SESSION_REQUESTED.swap(false, Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_hits_notes_and_keychain() {
        assert_eq!(personal_data_app_hit("Notes"), Some("notes"));
        assert_eq!(personal_data_app_hit("Apple Notes"), Some("notes"));
        assert_eq!(personal_data_app_hit("Keychain Access"), Some("keychain"));
        assert_eq!(personal_data_app_hit("com.apple.mail"), Some("mail"));
        assert_eq!(personal_data_app_hit("Calculator"), None);
        assert_eq!(personal_data_app_hit("TextEdit"), None);
        // "Open" alone must not match anything.
        assert_eq!(personal_data_app_hit("Open"), None);
    }

    #[test]
    fn new_session_flag_roundtrips() {
        let _ = take_new_session_request();
        request_new_session();
        assert!(take_new_session_request());
        assert!(!take_new_session_request());
    }
}
