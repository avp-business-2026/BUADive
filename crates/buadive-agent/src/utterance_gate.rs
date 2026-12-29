//! Turn-taking and goal safety: when partial speech may act, when noise is ignored,
//! when corrections cancel, and when destructive actions may run once per goal.

use buadive_core::SteerEvent;
use serde_json::Value;

/// Shown once when Accessibility (or equivalent) is missing — do not loop into System Settings.
pub const ACCESSIBILITY_HELP: &str = "Accessibility permission is off. Open System Settings > Privacy & Security > Accessibility, enable the app running BUA Dive, then restart it.";

/// True when the transcript is too short / filler / wrong-language noise to execute
/// while the configured speech stack is English-first (Moonshine default / non-Vietnamese Cohere).
pub fn is_noise_utterance(text: &str) -> bool {
    let raw = text.trim();
    if raw.is_empty() {
        return true;
    }
    // Collapse punctuation so "Saying that, uh," matches filler phrases.
    let low: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_punctuation() || matches!(c, '。' | '、' | '！' | '？') {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let compact: String = low.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.chars().count() <= 1 {
        return true;
    }
    // Common fillers and acknowledgements that are not actionable goals.
    if matches!(
        low.as_str(),
        "uh"
            | "um"
            | "erm"
            | "ah"
            | "oh"
            | "mm"
            | "hmm"
            | "huh"
            | "yeah"
            | "yep"
            | "yup"
            | "ok"
            | "okay"
            | "alright"
            | "right"
            | "sure"
            | "thanks"
            | "thank you"
            | "hai"
            | "はい"
            | "ええ"
            | "うん"
            | "okay uh"
            | "uh huh"
            | "mm hmm"
            | "saying that"
            | "saying that uh"
    ) {
        return true;
    }
    // Predominantly non-Latin script (e.g. Japanese はい) while English is expected.
    let letters: Vec<char> = raw.chars().filter(|c| c.is_alphabetic()).collect();
    if !letters.is_empty() {
        let non_latin = letters
            .iter()
            .filter(|c| !c.is_ascii_alphabetic())
            .count();
        if non_latin * 2 >= letters.len() {
            return true;
        }
    }
    false
}

/// True when a correction also names a replacement goal ("no, open Music").
pub fn correction_has_replacement_goal(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    [
        "open ", "launch ", "go to ", "go back to ", "switch ", "click ", "type ", "search ",
        "show ", "list ", "play ", "scroll ", "draw ", "close tab", "close the tab", "new tab",
    ]
    .iter()
    .any(|p| low.contains(p))
}

/// Correction / cancel prefixes that must not keep executing the previous plan.
pub fn is_correction_prefix(text: &str) -> bool {
    let mut low = text
        .trim()
        .trim_end_matches(['.', '!', '?', ','])
        .to_ascii_lowercase()
        .replace('’', "'");
    for lead in ["uh ", "um ", "oh ", "ah ", "okay ", "ok ", "alright "] {
        if let Some(rest) = low.strip_prefix(lead) {
            low = rest.trim_start_matches([' ', ',']).to_string();
        }
    }
    let low = low.as_str();
    matches!(
        low,
        "no"
            | "nope"
            | "nah"
            | "stop"
            | "wait"
            | "don't"
            | "dont"
            | "do not"
            | "never mind"
            | "nevermind"
            | "scratch that"
            | "go back"
            | "cancel"
            | "abort"
    ) || [
        "no ",
        "no,",
        "not ",
        "stop ",
        "don't ",
        "dont ",
        "do not ",
        "wait ",
        "wait,",
        "go back ",
        "never mind",
        "nevermind",
        "scratch that",
        "cancel ",
        "abort ",
    ]
    .iter()
    .any(|p| low.starts_with(p))
}

/// Whether a voice **partial** may start or continue acting.
/// Default: wait for end-of-utterance. Real-time mode may only fire unambiguous open_app/open_url.
pub fn allow_partial_action(
    input: &SteerEvent,
    realtime_mode: bool,
    tool: &str,
    args: &Value,
) -> bool {
    if input.is_final {
        return true;
    }
    if !realtime_mode {
        return false;
    }
    is_unambiguous_open_fast_path(tool, args)
}

pub fn is_unambiguous_open_fast_path(tool: &str, args: &Value) -> bool {
    match tool {
        "open_app" => args
            .get("app")
            .or_else(|| args.get("name"))
            .and_then(|v| v.as_str())
            .is_some_and(|a| !a.trim().is_empty()),
        "open_url" => args
            .get("url")
            .and_then(|v| v.as_str())
            .is_some_and(|u| {
                let u = u.trim();
                (u.starts_with("http://") || u.starts_with("https://"))
                    && !u.contains("systempreferences")
                    && !u.contains("Privacy_Accessibility")
                    && !u.contains("Privacy_ScreenCapture")
            }),
        _ => false,
    }
}

/// Whether the idle event loop should start a run for this intent.
pub fn should_start_run_for_intent(ev: &SteerEvent, realtime_mode: bool) -> bool {
    if is_noise_utterance(&ev.text) {
        return false;
    }
    if ev.is_final {
        return true;
    }
    // Partials: only Real-time + unambiguous local open candidates may start a run early.
    if !realtime_mode {
        return false;
    }
    crate::local::early_launch(ev, None).is_some_and(|a| {
        is_unambiguous_open_fast_path(a.tool, &a.args) && !a.has_trailing_clause
    })
}

/// Destructive desktop mutations that must run at most once per goal, then verify.
pub fn is_destructive_desktop_action(tool: &str, args: &Value) -> bool {
    let (tool, args) = crate::skydive_verbs::expand_skydive_verb(tool, args);
    match tool.as_str() {
        "window_control" => matches!(
            args.get("action").and_then(|v| v.as_str()),
            Some("close" | "quit" | "force_quit")
        ),
        "hotkey" | "press" | "press_key" | "keypress" | "key" => {
            let keys = args
                .get("keys")
                .or_else(|| args.get("key"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase()
                .replace(' ', "");
            let keys = keys.replace("command", "cmd").replace("control", "ctrl");
            matches!(
                keys.as_str(),
                "cmd+w"
                    | "ctrl+w"
                    | "cmd+q"
                    | "alt+f4"
                    | "cmd+shift+w"
                    | "ctrl+shift+w"
                    | "cmd+option+w"
            )
        }
        _ => false,
    }
}

/// Quitting an app or closing a whole window (vs a single tab) needs confirmation.
pub fn requires_quit_or_window_close_confirm(tool: &str, args: &Value) -> bool {
    let (tool, args) = crate::skydive_verbs::expand_skydive_verb(tool, args);
    if tool == "window_control"
        && matches!(
            args.get("action").and_then(|v| v.as_str()),
            Some("close" | "quit" | "force_quit")
        )
    {
        return true;
    }
    if matches!(tool.as_str(), "hotkey" | "press" | "press_key" | "keypress" | "key") {
        let keys = args
            .get("keys")
            .or_else(|| args.get("key"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .replace(' ', "");
        let keys = keys.replace("command", "cmd").replace("control", "ctrl");
        return matches!(
            keys.as_str(),
            "cmd+q" | "alt+f4" | "cmd+shift+w" | "ctrl+shift+w"
        );
    }
    false
}

/// Goals that intentionally quit/close an app (confirmation still required).
pub fn goal_requests_quit_or_close_app(goal: &str) -> bool {
    let low = goal.to_ascii_lowercase();
    [
        "quit ",
        "quit the ",
        "force quit",
        "close google chrome",
        "close chrome",
        "close safari",
        "close firefox",
        "close the app",
        "close this app",
        "close the window",
        "close this window",
        "exit chrome",
        "exit the app",
    ]
    .iter()
    .any(|p| low.contains(p))
        || (low.contains("close") && low.contains("chrome") && !low.contains("tab"))
}

/// URLs / apps that reopen Accessibility Settings — blocked once AX is known missing.
pub fn is_accessibility_settings_loop(tool: &str, args: &Value) -> bool {
    let (tool, args) = crate::skydive_verbs::expand_skydive_verb(tool, args);
    match tool.as_str() {
        "open_url" => args
            .get("url")
            .and_then(|v| v.as_str())
            .is_some_and(|u| {
                let u = u.to_ascii_lowercase();
                u.contains("privacy_accessibility")
                    || u.contains("privacy_screencapture")
                    || (u.contains("systempreferences") && u.contains("privacy"))
                    || u.contains("x-apple.systempreferences")
            }),
        "open_app" => args
            .get("app")
            .or_else(|| args.get("name"))
            .and_then(|v| v.as_str())
            .is_some_and(|a| {
                let a = a.to_ascii_lowercase();
                a.contains("system settings")
                    || a.contains("system preferences")
                    || a.contains("com.apple.systempreferences")
                    || a.contains("com.apple.preference")
            }),
        "window_control" => args
            .get("title")
            .and_then(|v| v.as_str())
            .is_some_and(|t| {
                let t = t.to_ascii_lowercase();
                t.contains("system settings") || t.contains("privacy")
            }),
        // Spotlight can open System Settings by name after expansion → hotkey; still block
        // when the raw verb was spotlight with a settings query.
        "hotkey" if args.get("spotlight") == Some(&serde_json::json!(true)) => args
            .get("then_type")
            .and_then(|v| v.as_str())
            .is_some_and(|q| {
                let q = q.to_ascii_lowercase();
                q.contains("accessibility")
                    || q.contains("system settings")
                    || q.contains("privacy")
            }),
        _ => false,
    }
}

pub fn looks_like_accessibility_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("accessibility permission")
        || low.contains("axistrusted")
        || low.contains("not trusted")
        || (low.contains("accessibility") && low.contains("privacy"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use buadive_core::SteerEvent;
    use serde_json::json;

    #[test]
    fn noise_filters_japanese_and_fillers() {
        assert!(is_noise_utterance("はい。"));
        assert!(is_noise_utterance("uh"));
        assert!(is_noise_utterance("Saying that, uh,"));
        assert!(!is_noise_utterance("Open Google Chrome"));
        assert!(!is_noise_utterance("Can you open music?"));
    }

    #[test]
    fn correction_prefixes_cancel_old_plan() {
        for t in [
            "No, not set.",
            "No, go back.",
            "stop",
            "don't",
            "wait",
            "not that",
            "go back to Chrome",
        ] {
            assert!(is_correction_prefix(t), "{t}");
        }
        assert!(!is_correction_prefix("Open Google Chrome"));
        assert!(!is_correction_prefix("Show me all apps"));
        assert!(!correction_has_replacement_goal("No, not set."));
        assert!(correction_has_replacement_goal("No, can you open music?"));
        assert!(correction_has_replacement_goal("No, go back to Google Chrome."));
    }

    #[test]
    fn partial_gating_requires_realtime_and_open() {
        let partial = SteerEvent::voice_partial("Open Chrome", "Open Chrome", 2);
        let final_ev = SteerEvent::voice_final("Open Chrome", 2);
        let open = json!({"app": "Google Chrome"});
        let hotkey = json!({"keys": "cmd+t"});
        assert!(allow_partial_action(&final_ev, false, "open_app", &open));
        assert!(!allow_partial_action(&partial, false, "open_app", &open));
        assert!(allow_partial_action(&partial, true, "open_app", &open));
        assert!(!allow_partial_action(&partial, true, "hotkey", &hotkey));
        assert!(!allow_partial_action(
            &partial,
            true,
            "open_url",
            &json!({"url": "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"})
        ));
    }

    #[test]
    fn should_not_start_run_on_partial_without_realtime() {
        let partial = SteerEvent::voice_partial("Uh, open another", "Uh, open another", 3);
        assert!(!should_start_run_for_intent(&partial, false));
        assert!(!should_start_run_for_intent(
            &SteerEvent::voice_final("はい。", 1),
            true
        ));
        assert!(should_start_run_for_intent(
            &SteerEvent::voice_final("Open Google Chrome", 3),
            false
        ));
    }

    #[test]
    fn destructive_once_helpers() {
        assert!(is_destructive_desktop_action(
            "hotkey",
            &json!({"keys": "cmd+w"})
        ));
        assert!(is_destructive_desktop_action(
            "hotkey",
            &json!({"keys": "cmd+q"})
        ));
        assert!(is_destructive_desktop_action(
            "window_control",
            &json!({"action": "close", "title": "YouTube"})
        ));
        assert!(requires_quit_or_window_close_confirm(
            "hotkey",
            &json!({"keys": "cmd+q"})
        ));
        assert!(requires_quit_or_window_close_confirm(
            "window_control",
            &json!({"action": "close", "title": "Google Chrome"})
        ));
        assert!(!requires_quit_or_window_close_confirm(
            "hotkey",
            &json!({"keys": "cmd+w"})
        ));
        assert!(goal_requests_quit_or_close_app("Close Google Chrome"));
        assert!(!goal_requests_quit_or_close_app("close this tab"));
    }

    #[test]
    fn accessibility_loop_urls_detected() {
        assert!(is_accessibility_settings_loop(
            "open_url",
            &json!({"url": "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"})
        ));
        assert!(is_accessibility_settings_loop(
            "open_app",
            &json!({"app": "System Settings"})
        ));
        assert!(is_accessibility_settings_loop(
            "launch",
            &json!({"name": "System Settings"})
        ));
        assert!(is_accessibility_settings_loop(
            "spotlight",
            &json!({"query": "Accessibility"})
        ));
        assert!(looks_like_accessibility_error(
            "Accessibility permission is off. Please go to System Settings"
        ));
    }
}
