//! Turn-taking and goal safety: when partial speech may act, when noise is ignored,
//! when corrections cancel, and when destructive actions may run once per goal.

use buadive_core::SteerEvent;
use serde_json::Value;

/// Shown once when Accessibility (or equivalent) is missing — do not loop into System Settings.
pub const ACCESSIBILITY_HELP: &str = "Accessibility permission is off. Open System Settings > Privacy & Security > Accessibility, enable the app running BUA Dive, then restart it.";

/// Desktop imperatives / request verbs that make a final transcript actionable.
const ACTION_VERBS: &[&str] = &[
    "open", "launch", "start", "run", "go", "click", "tap", "press", "type", "write", "search",
    "find", "show", "list", "play", "pause", "scroll", "switch", "focus", "close", "quit", "exit",
    "force", "delete", "remove", "draw", "drag", "drop", "copy", "paste", "cut", "undo", "redo",
    "save", "send", "read", "highlight", "annotate", "minimize", "maximize", "restore", "zoom",
    "mute", "unmute", "volume", "next", "previous", "back", "forward", "refresh", "reload",
    "create", "make", "new", "move", "rename", "download", "upload", "install", "stop", "cancel",
    "wait", "look", "select", "check", "uncheck", "toggle", "expand", "collapse", "reply",
];

/// Non-imperative English fragments that must be no-ops (e.g. "At least 10 years ago.").
/// Bare known sites/apps ("LinkedIn.") are handled by `local::early_launch` and are not noise.
pub fn is_non_imperative_fragment(text: &str) -> bool {
    if is_noise_utterance(text) {
        return true;
    }
    let raw = text.trim().trim_end_matches(['.', '!', '?', ',']);
    if raw.is_empty() {
        return true;
    }
    let low = raw.to_ascii_lowercase();
    // Strip polite wrappers so "Can you open music?" / "I want to open Preview" stay actionable.
    let stripped = [
        "can you ",
        "could you ",
        "would you ",
        "please ",
        "hey ",
        "ok ",
        "okay ",
        "alright ",
        "i want to ",
        "i wanna ",
        "i would like to ",
        "i'd like to ",
    ]
    .iter()
    .fold(low.clone(), |acc, p| {
        acc.strip_prefix(p).unwrap_or(&acc).trim().to_string()
    });
    let words: Vec<&str> = stripped.split_whitespace().collect();
    if words.is_empty() {
        return true;
    }
    // Short bare targets (1–2 tokens) may be app/site launches — leave to local matcher.
    if words.len() <= 2 {
        return false;
    }
    let has_verb = words.iter().any(|w| {
        let w = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        ACTION_VERBS.iter().any(|v| w == *v)
    });
    if has_verb {
        return false;
    }
    // Questions that are status / clarify stay non-executing here (no tool spam).
    if stripped.contains('?') {
        return true;
    }
    // Declarative / reminiscing fragments with no desktop verb.
    true
}

/// True when the user asked about files/folders (allows list_files beyond strict defaults).
pub fn goal_requests_files(goal: &str) -> bool {
    let low = goal.to_ascii_lowercase();
    [
        "list file",
        "list files",
        "list the file",
        "show file",
        "show files",
        "find file",
        "find files",
        "search file",
        "search for file",
        "search for *.log",
        "*.log",
        "log files",
        "open folder",
        "open the folder",
        "in downloads",
        "in documents",
        "in desktop",
        "on desktop",
        "my downloads",
        "my documents",
        "my desktop",
        "list downloads",
        "what's in",
        "whats in",
        "files in ",
        "folder",
    ]
    .iter()
    .any(|p| low.contains(p))
}

/// Incomplete open/launch fragments that must clarify without acting.
/// Examples: "Uh, open another", "open one", "open a new", bare "open".
pub fn is_incomplete_open_fragment(text: &str) -> bool {
    let cmd = {
        let raw = text.trim().trim_end_matches(['.', '!', '?', ',']);
        if raw.is_empty() {
            return true;
        }
        let mut low = raw.to_ascii_lowercase().replace('’', "'");
        // Fillers may be "uh," / "um," (comma) or "uh " (space).
        for lead in [
            "uh,", "um,", "oh,", "ah,", "okay,", "ok,", "alright,", "hey,", "please,", "uh ", "um ",
            "oh ", "ah ", "okay ", "ok ", "alright ", "hey ", "please ",
        ] {
            if let Some(rest) = low.strip_prefix(lead) {
                low = rest.trim_start_matches([' ', ',']).to_string();
            }
        }
        for lead in ["can you ", "could you ", "would you ", "i want to ", "i wanna "] {
            if let Some(rest) = low.strip_prefix(lead) {
                low = rest.trim().to_string();
            }
        }
        low
    };
    let cmd = cmd.trim();
    if matches!(cmd, "open" | "launch" | "start" | "run") {
        return true;
    }
    let target = cmd
        .strip_prefix("open ")
        .or_else(|| cmd.strip_prefix("launch "))
        .or_else(|| cmd.strip_prefix("start "))
        .or_else(|| cmd.strip_prefix("run "));
    let Some(target) = target.map(str::trim) else {
        return false;
    };
    let target = target
        .strip_prefix("a ")
        .or_else(|| target.strip_prefix("an "))
        .or_else(|| target.strip_prefix("the "))
        .unwrap_or(target)
        .trim();
    matches!(
        target,
        "another"
            | "one"
            | "it"
            | "that"
            | "this"
            | "something"
            | "anything"
            | "new"
            | "a new"
            | "an other"
            | "other"
            | "some"
            | "app"
            | "an app"
            | "a app"
    ) || target.is_empty()
}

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

/// Browser/history back with a target — not a corrective protest.
/// Examples: "go back", "go back one page", "go back one page in Chrome", "navigate back".
pub fn is_navigation_go_back(text: &str) -> bool {
    let low = text
        .trim()
        .trim_end_matches(['.', '!', '?', ','])
        .to_ascii_lowercase()
        .replace('’', "'");
    let low = low
        .strip_prefix("please ")
        .or_else(|| low.strip_prefix("can you "))
        .or_else(|| low.strip_prefix("could you "))
        .unwrap_or(low.as_str())
        .trim();
    if matches!(
        low,
        "go back"
            | "navigate back"
            | "go backwards"
            | "previous page"
            | "back one page"
            | "back a page"
    ) {
        return true;
    }
    if let Some(rest) = low.strip_prefix("go back ") {
        // "go back to <app>" is switch_tab (also not a correction protest).
        if rest.starts_with("to ") {
            return true;
        }
        return [
            "page", "tab", "chrome", "safari", "firefox", "browser", "history", "site",
            "one", "a ", "the ",
        ]
        .iter()
        .any(|p| rest.contains(p));
    }
    if low.starts_with("navigate back") {
        return true;
    }
    false
}

/// Correction / cancel prefixes that must not keep executing the previous plan.
pub fn is_correction_prefix(text: &str) -> bool {
    // Browser back / "go back one page in Chrome" is navigation, not a protest.
    if is_navigation_go_back(text) {
        return false;
    }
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
        "open_app" => {
            // Extra args (e.g. model inventing `-q` for quit) are NOT a safe open fast-path.
            if open_app_has_extra_args(args) {
                return false;
            }
            args.get("app")
                .or_else(|| args.get("name"))
                .and_then(|v| v.as_str())
                .is_some_and(|a| !a.trim().is_empty())
        }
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

/// Local intents that must not wait on cloud `ensure_ready` (open / quit).
pub fn is_model_independent_fast_path(tool: &str, args: &Value) -> bool {
    if is_unambiguous_open_fast_path(tool, args) {
        return true;
    }
    if tool == "quit_app"
        && args
            .get("app")
            .or_else(|| args.get("name"))
            .and_then(|v| v.as_str())
            .is_some_and(|a| !a.trim().is_empty())
    {
        return true;
    }
    // Local type / nav / URL / window / scroll — never gate on provider readiness.
    matches!(
        tool,
        "type_text"
            | "open_url"
            | "hotkey"
            | "press"
            | "press_key"
            | "keypress"
            | "key"
            | "scroll"
            | "window_control"
            | "list_windows"
            | "click"
    )
}

fn open_app_has_extra_args(args: &Value) -> bool {
    match args.get("args") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(other) => !other.is_null(),
        None => false,
    }
}

/// Multi-tab / multi-document apps that need Confirm before quit_app (Calculator does not).
pub fn quit_app_needs_confirm(app: &str) -> bool {
    let a = app.to_ascii_lowercase();
    [
        "chrome",
        "safari",
        "firefox",
        "edge",
        "brave",
        "arc",
        "mail",
        "outlook",
        "slack",
        "discord",
        "teams",
        "code",
        "cursor",
        "xcode",
        "pages",
        "numbers",
        "keynote",
        "word",
        "excel",
        "powerpoint",
        "photoshop",
        "illustrator",
        "figma",
        "blender",
        "terminal",
        "iterm",
    ]
    .iter()
    .any(|p| a.contains(p))
}

/// Whether the idle event loop should start a run for this intent.
pub fn should_start_run_for_intent(ev: &SteerEvent, realtime_mode: bool) -> bool {
    if is_noise_utterance(&ev.text)
        || is_non_imperative_fragment(&ev.text)
        || is_incomplete_open_fragment(&ev.text)
    {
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
        "quit_app" => true,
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
    if tool == "quit_app" {
        let app = args
            .get("app")
            .or_else(|| args.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        return quit_app_needs_confirm(app);
    }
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

/// Live `AXIsProcessTrusted()` (macOS). Other platforms report trusted (no AX gate).
pub fn accessibility_permission_missing() -> bool {
    #[cfg(target_os = "macos")]
    {
        !buadive_uia::ax::trusted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// User explicitly asked to open System Settings / Preferences (must never be treated as a loop).
pub fn goal_requests_open_system_settings(goal: &str) -> bool {
    let low = goal.to_ascii_lowercase();
    let asks = ["open ", "launch ", "start ", "go to ", "show ", "open the "]
        .iter()
        .any(|p| low.contains(p));
    if !asks {
        return false;
    }
    low.contains("system settings")
        || low.contains("system preferences")
        || (low.contains("settings")
            && !low.contains("chrome")
            && !low.contains("firefox")
            && !low.contains("edge")
            && !low.contains("discord")
            && !low.contains("slack"))
}

/// Block Settings/Accessibility opens only after this run already hit a real AX permission
/// failure — never when the user asked to open System Settings.
pub fn should_block_accessibility_settings_loop(
    accessibility_blocked: bool,
    tool: &str,
    args: &Value,
    goal: &str,
) -> bool {
    accessibility_blocked
        && is_accessibility_settings_loop(tool, args)
        && !goal_requests_open_system_settings(goal)
}

/// Hard-block model (or any) opens of System Settings / `x-apple.systempreferences…`
/// unless the user goal explicitly asked for Settings/Preferences — **regardless of AX state**.
/// Prevents hallucinated "fix Accessibility" flows when permission is already granted.
pub fn should_block_unsolicited_system_settings(tool: &str, args: &Value, goal: &str) -> bool {
    is_accessibility_settings_loop(tool, args) && !goal_requests_open_system_settings(goal)
}

/// Note injected once after blocking an unsolicited Settings/Privacy open.
pub const ACCESSIBILITY_GRANTED_REPLAN_NOTE: &str = "Accessibility is granted. Do not open System Settings or x-apple.systempreferences Privacy panes. Continue the original user goal.";

/// URLs / apps that reopen Accessibility Settings — only blocked after a real AX failure
/// this run (see [`should_block_accessibility_settings_loop`]).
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
    fn non_imperative_fragments_are_noops() {
        assert!(is_non_imperative_fragment("At least 10 years ago."));
        assert!(is_non_imperative_fragment("That was a long time ago."));
        assert!(is_non_imperative_fragment("I think so."));
        assert!(!is_non_imperative_fragment("Open Calculator"));
        assert!(!is_non_imperative_fragment("Can you open music?"));
        assert!(!is_non_imperative_fragment("Quit Calculator"));
        assert!(!is_non_imperative_fragment("LinkedIn."));
        assert!(!is_non_imperative_fragment("list files in Downloads"));
        assert!(!should_start_run_for_intent(
            &SteerEvent::voice_final("At least 10 years ago.", 5),
            true
        ));
        assert!(should_start_run_for_intent(
            &SteerEvent::voice_final("Open Google Chrome", 3),
            false
        ));
    }

    #[test]
    fn quit_confirm_only_for_protected_apps() {
        assert!(!quit_app_needs_confirm("Calculator"));
        assert!(!quit_app_needs_confirm("TextEdit"));
        assert!(quit_app_needs_confirm("Google Chrome"));
        assert!(quit_app_needs_confirm("Mail"));
        assert!(!requires_quit_or_window_close_confirm(
            "quit_app",
            &json!({"app": "Calculator"})
        ));
        assert!(requires_quit_or_window_close_confirm(
            "quit_app",
            &json!({"app": "Google Chrome"})
        ));
        assert!(is_destructive_desktop_action(
            "quit_app",
            &json!({"app": "Calculator"})
        ));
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
    fn go_back_with_target_is_navigation_not_correction() {
        for t in [
            "Go back",
            "go back one page",
            "Go back one page in Chrome",
            "go back a page in Safari",
            "navigate back",
            "go back to Chrome",
        ] {
            assert!(is_navigation_go_back(t), "{t}");
            assert!(!is_correction_prefix(t), "{t} must not be a correction");
        }
        // Protest that happens to mention going back still corrects.
        assert!(is_correction_prefix("No, go back."));
        assert!(is_correction_prefix("No, go back to Chrome."));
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
    fn incomplete_open_fragments_never_start_a_run() {
        for t in [
            "Uh, open another",
            "open another",
            "open one",
            "open a new",
            "open something",
            "open",
            "launch it",
            "please open that",
        ] {
            assert!(is_incomplete_open_fragment(t), "{t}");
            assert!(
                !should_start_run_for_intent(&SteerEvent::voice_final(t, 2), false),
                "{t}"
            );
        }
        assert!(!is_incomplete_open_fragment("Open Calculator"));
        assert!(!is_incomplete_open_fragment("Open another Calculator"));
        assert!(should_start_run_for_intent(
            &SteerEvent::voice_final("Open Calculator", 2),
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

    #[test]
    fn user_open_system_settings_never_blocked_as_loop() {
        let args = json!({"app": "System Settings"});
        assert!(goal_requests_open_system_settings("Open System Settings"));
        assert!(goal_requests_open_system_settings("Can you open System Settings?"));
        // Without a prior AX failure this run, legacy loop gate does not fire.
        assert!(!should_block_accessibility_settings_loop(
            false,
            "open_app",
            &args,
            "click Submit"
        ));
        // User goal wins even if AX was previously blocked this run.
        assert!(!should_block_accessibility_settings_loop(
            true,
            "open_app",
            &args,
            "Open System Settings"
        ));
        // Model inventing Settings after AX failure is blocked.
        assert!(should_block_accessibility_settings_loop(
            true,
            "open_app",
            &args,
            "click Submit"
        ));
    }

    #[test]
    fn unsolicited_settings_blocked_even_when_ax_trusted() {
        let args = json!({"app": "System Settings"});
        let url = json!({"url": "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"});
        assert!(should_block_unsolicited_system_settings(
            "open_app",
            &args,
            "Focus Calculator"
        ));
        assert!(should_block_unsolicited_system_settings(
            "open_url",
            &url,
            "Close Google Chrome"
        ));
        assert!(!should_block_unsolicited_system_settings(
            "open_app",
            &args,
            "Open System Settings"
        ));
        assert!(!should_block_unsolicited_system_settings(
            "open_app",
            &json!({"app": "Calculator"}),
            "Open Calculator"
        ));
    }
}
