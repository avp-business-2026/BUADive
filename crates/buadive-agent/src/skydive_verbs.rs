//! Normalize Skydive-style verbs onto executor tools **before** gates/consent/dedupe.
//!
//! Expansion used to run only inside `execute_batch_step`, so harness checks saw the raw
//! verb and missed Accessibility-loop, semantic dedupe, consent, and destructive quota.

use serde_json::{json, Value};

/// Map Skydive-style verbs onto existing executor tools (and normalize open_app args).
pub fn expand_skydive_verb(tool: &str, args: &Value) -> (String, Value) {
    match tool {
        "launch" => {
            let mut a = args.clone();
            fill_open_app_name(&mut a);
            ("open_app".into(), a)
        }
        "open_app" => {
            let mut a = args.clone();
            fill_open_app_name(&mut a);
            ("open_app".into(), a)
        }
        "spotlight" => {
            // cmd+space → type query → enter (macOS); win+s on Windows / super on Linux.
            let query = args
                .get("query")
                .or_else(|| args.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let open_keys = if cfg!(target_os = "macos") {
                "cmd+space"
            } else if cfg!(target_os = "windows") {
                "win+s"
            } else {
                "super"
            };
            (
                "hotkey".into(),
                json!({
                    "keys": open_keys,
                    "then_type": query,
                    "then_enter": true,
                    "spotlight": true,
                }),
            )
        }
        "space_left" => (
            "hotkey".into(),
            json!({"keys": if cfg!(target_os = "macos") { "ctrl+left" } else { "ctrl+alt+left" }}),
        ),
        "space_right" => (
            "hotkey".into(),
            json!({"keys": if cfg!(target_os = "macos") { "ctrl+right" } else { "ctrl+alt+right" }}),
        ),
        "paste" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if text.is_empty() {
                (
                    "hotkey".into(),
                    json!({"keys": if cfg!(target_os = "macos") { "cmd+v" } else { "ctrl+v" }}),
                )
            } else {
                let mut a = args.clone();
                a["paste"] = json!(true);
                a["text"] = json!(text);
                ("clipboard_write".into(), a)
            }
        }
        "confirm" => (
            "hotkey".into(),
            json!({"keys": "enter", "confirm": true}),
        ),
        other => (other.to_string(), args.clone()),
    }
}

fn fill_open_app_name(a: &mut Value) {
    if a.get("app")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .is_empty()
    {
        if let Some(name) = a
            .get("bundle_id")
            .or_else(|| a.get("name"))
            .or_else(|| a.get("target"))
            .and_then(|v| v.as_str())
        {
            a["app"] = json!(name);
        }
    }
}

/// True when the (possibly raw) tool expands to a bare Enter that can accept a close/quit sheet.
pub fn is_confirm_enter(tool: &str, args: &Value) -> bool {
    let (t, a) = expand_skydive_verb(tool, args);
    if !matches!(t.as_str(), "hotkey" | "press" | "press_key" | "keypress" | "key") {
        return false;
    }
    let keys = a
        .get("keys")
        .or_else(|| a.get("key"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .replace(' ', "");
    let keys = keys.replace("command", "cmd").replace("control", "ctrl");
    keys == "enter" || keys == "return"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_and_open_app_bundle_id_fill_app() {
        let (t, a) = expand_skydive_verb("launch", &json!({"bundle_id": "com.apple.Music"}));
        assert_eq!(t, "open_app");
        assert_eq!(a["app"], "com.apple.Music");

        let (t, a) = expand_skydive_verb("open_app", &json!({"bundle_id": "com.apple.Music"}));
        assert_eq!(t, "open_app");
        assert_eq!(a["app"], "com.apple.Music");
    }

    #[test]
    fn confirm_is_enter() {
        assert!(is_confirm_enter("confirm", &json!({})));
        let (t, a) = expand_skydive_verb("confirm", &json!({}));
        assert_eq!(t, "hotkey");
        assert_eq!(a["keys"], "enter");
    }

    #[test]
    fn space_left_is_workspace_hotkey() {
        let (t, a) = expand_skydive_verb("space_left", &json!({}));
        assert_eq!(t, "hotkey");
        assert!(a["keys"].as_str().unwrap().contains("left"));
    }
}
