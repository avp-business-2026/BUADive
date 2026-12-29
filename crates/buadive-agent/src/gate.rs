//! Single Desktop Execution Gate (DIVE2.md §3 & §4).
//!
//! Enforces strict safety & freshness invariants right before EVERY desktop action:
//! - Cancel-generation fencing (late responses from old generations can NEVER act)
//! - `(run_id, plan_revision, seq)` deduplication (streamed actions are NEVER replayed on final echo)
//! - Semantic fingerprint dedupe across local fast-path + streamed/planned re-plans (same utterance)
//! - Provider readiness gating (unknown/failed readiness holds desktop actions)
//! - Navigation invalidation barrier (element IDs from before navigation cannot dispatch until DOM refreshes)
//! - Window & target-identity binding checks
//! - Consequential-action authorization and zero-auto-retry protection (Send / Post / Purchase / Delete)

use buadive_providers::{is_consequential_step, is_navigation_tool};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ActionKey {
    pub run_id: String,
    pub plan_revision: u64,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowBinding {
    pub hwnd: isize,
    pub process_name: String,
    pub title: String,
}

impl WindowBinding {
    pub fn matches(&self, current: &WindowBinding) -> bool {
        if self.hwnd != 0 && current.hwnd != 0 && self.hwnd != current.hwnd {
            return false;
        }
        if !self.process_name.is_empty()
            && !current.process_name.is_empty()
            && !self.process_name.eq_ignore_ascii_case(&current.process_name)
        {
            return false;
        }
        if !self.title.is_empty()
            && !current.title.is_empty()
            && !self.title.eq_ignore_ascii_case(&current.title)
        {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone)]
pub struct DispatchCheck<'a> {
    pub key: ActionKey,
    pub action_cancel_generation: u64,
    pub current_cancel_generation: u64,
    pub action_dom_generation: u64,
    pub provider_ready: bool,
    pub tool: &'a str,
    pub args: &'a Value,
    pub bound_window: Option<&'a WindowBinding>,
    pub current_window: Option<&'a WindowBinding>,
    /// Standalone explicit user authorization for this exact consequential action & target.
    pub consequential_authorized: bool,
    /// Goal/utterance id that planned this action; must match `ExecutionGate::active_goal_id`.
    pub goal_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateVerdict {
    Allow,
    RejectStaleGeneration {
        expected: u64,
        got: u64,
    },
    RejectStaleIntentGeneration {
        expected: u64,
        got: u64,
    },
    RejectDuplicate(ActionKey),
    /// Same semantic action (e.g. open_app Chrome, cmd+w) already ran this utterance/run.
    RejectSemanticDuplicate(String),
    HoldReadinessUnknown,
    HoldNavigationBarrier {
        reason: String,
    },
    RejectWindowChanged {
        expected: String,
        actual: String,
    },
    HoldAuthorizationRequired {
        reason: String,
    },
    HoldUncertainDelivery {
        reason: String,
    },
    RejectStaleGoal {
        active: u64,
        got: u64,
    },
    RejectDestructiveQuota {
        reason: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct GateStats {
    pub allowed: usize,
    pub stale_rejected: usize,
    pub duplicate_rejected: usize,
    pub unauthorized_blocked: usize,
    pub navigation_held: usize,
    pub window_mismatch_rejected: usize,
}

/// Normalize app / tab target names so "Google Chrome", "chrome", and "Google Chrome.app"
/// collapse to one fingerprint.
fn normalize_target_name(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(stripped) = s.strip_suffix(".app") {
        s = stripped.to_string();
    }
    if let Some(stripped) = s.strip_prefix("google ") {
        s = stripped.to_string();
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_hotkey(keys: &str) -> String {
    keys.trim()
        .to_ascii_lowercase()
        .replace("command", "cmd")
        .replace("control", "ctrl")
        .replace(' ', "")
}

/// Idempotent browser/desktop hotkeys that must fire at most once per utterance/run
/// unless the model explicitly asks for a counted repeat (not used for close-tab).
fn is_once_per_run_hotkey(keys: &str) -> bool {
    let k = normalize_hotkey(keys);
    matches!(
        k.as_str(),
        "cmd+w"
            | "ctrl+w"
            | "cmd+t"
            | "ctrl+t"
            | "cmd+["
            | "alt+left"
            | "cmd+]"
            | "alt+right"
            | "cmd+r"
            | "ctrl+r"
            | "cmd+shift+t"
            | "ctrl+shift+t"
    )
}

/// Semantic fingerprint for actions that must not re-run after a local fast-path or earlier
/// streamed step in the same run (partial re-plans / final echo / duplicate model steps).
pub fn semantic_action_fingerprint(tool: &str, args: &Value) -> Option<String> {
    let (tool, args) = crate::skydive_verbs::expand_skydive_verb(tool, args);
    match tool.as_str() {
        "open_app" => args
            .get("app")
            .or_else(|| args.get("name"))
            .or_else(|| args.get("target"))
            .and_then(|v| v.as_str())
            .map(|a| format!("open_app:{}", normalize_target_name(a))),
        "quit_app" => args
            .get("app")
            .or_else(|| args.get("name"))
            .and_then(|v| v.as_str())
            .map(|a| format!("quit_app:{}", normalize_target_name(a))),
        "open_url" => args
            .get("url")
            .and_then(|v| v.as_str())
            .map(|u| {
                format!(
                    "open_url:{}",
                    u.trim().trim_end_matches('/').to_ascii_lowercase()
                )
            }),
        "switch_tab" => args
            .get("target")
            .and_then(|v| v.as_str())
            .map(|t| format!("switch_tab:{}", normalize_target_name(t))),
        "focus_window" => args
            .get("app")
            .or_else(|| args.get("name"))
            .or_else(|| args.get("title"))
            .and_then(|v| v.as_str())
            .map(|a| format!("focus_window:{}", normalize_target_name(a))),
        "hotkey" | "press" | "press_key" | "keypress" | "key" => args
            .get("keys")
            .or_else(|| args.get("key"))
            .and_then(|v| v.as_str())
            .and_then(|keys| {
                let norm = normalize_hotkey(keys);
                if is_once_per_run_hotkey(&norm) {
                    // Collapse press/key aliases onto the same hotkey fingerprint.
                    Some(format!("hotkey:{norm}"))
                } else {
                    None
                }
            }),
        _ => None,
    }
}

/// True for hotkeys that close every tab or quit the app — never valid for a single-tab close goal.
pub fn is_close_all_or_quit_hotkey(keys: &str) -> bool {
    matches!(
        normalize_hotkey(keys).as_str(),
        "cmd+shift+w" | "ctrl+shift+w" | "cmd+q" | "alt+f4"
    )
}

/// Canonical single-tab close chord (never shift+w / quit).
pub fn single_tab_close_hotkey() -> String {
    if cfg!(target_os = "macos") {
        "cmd+w".into()
    } else {
        "ctrl+w".into()
    }
}

/// Owns dispatch authorization, deduplication, generation fencing, and navigation barriers
/// for all local, streamed, and buffered desktop actions.
#[derive(Debug, Default)]
pub struct ExecutionGate {
    plan_revision: u64,
    dom_generation: u64,
    nav_dirty: bool,
    executed_keys: HashSet<ActionKey>,
    /// Semantic fingerprints already dispatched this run (spans plan revisions + local/streamed).
    executed_semantic: HashSet<String>,
    attempted_consequential: HashSet<String>,
    /// Utterance/goal fence — actions from a superseded goal id are rejected.
    active_goal_id: u64,
    /// At most one destructive close/quit hotkey or window_control close per goal.
    destructive_committed: bool,
    stats: GateStats,
}

impl ExecutionGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind subsequent dispatches to this utterance/goal; clears destructive quota.
    pub fn begin_goal(&mut self, goal_id: u64) {
        self.active_goal_id = goal_id;
        self.destructive_committed = false;
        self.executed_semantic.clear();
        self.attempted_consequential.clear();
        self.executed_keys.clear();
        self.plan_revision += 1;
    }

    pub fn active_goal_id(&self) -> u64 {
        self.active_goal_id
    }

    pub fn destructive_committed(&self) -> bool {
        self.destructive_committed
    }

    pub fn plan_revision(&self) -> u64 {
        self.plan_revision
    }

    pub fn next_plan_revision(&mut self) -> u64 {
        self.plan_revision += 1;
        self.plan_revision
    }

    pub fn dom_generation(&self) -> u64 {
        self.dom_generation
    }

    pub fn stats(&self) -> &GateStats {
        &self.stats
    }

    /// Call whenever a fresh UIA DOM snapshot has been captured after a navigation.
    pub fn note_dom_refreshed(&mut self) {
        self.dom_generation += 1;
        self.nav_dirty = false;
    }

    /// Call immediately when Stop/Cancel fires to discard navigation state for aborted work.
    pub fn on_cancel(&mut self) {
        self.nav_dirty = false;
        self.plan_revision += 1;
    }

    /// Secondary monotonic fence checked right before native dispatch AND after any blocking lookup
    /// so queued or late provider tokens from a superseded intent generation can NEVER act (D4.1 §4).
    pub fn check_intent_generation(
        &mut self,
        action_intent_generation: u64,
        current_intent_generation: u64,
    ) -> GateVerdict {
        if action_intent_generation != current_intent_generation {
            self.stats.stale_rejected += 1;
            GateVerdict::RejectStaleIntentGeneration {
                expected: current_intent_generation,
                got: action_intent_generation,
            }
        } else {
            GateVerdict::Allow
        }
    }

    /// Checks whether an action with `(run_id, plan_revision, seq)` was already dispatched
    /// (used to skip re-executing streamed steps when the final turn response finishes!).
    pub fn already_executed(&self, key: &ActionKey) -> bool {
        self.executed_keys.contains(key)
    }

    /// True when a semantically identical action already ran this utterance/run.
    pub fn already_semantic(&self, tool: &str, args: &Value) -> bool {
        semantic_action_fingerprint(tool, args)
            .is_some_and(|fp| self.executed_semantic.contains(&fp))
    }

    /// Record a semantic fingerprint without a full gate commit (e.g. thought-nav precommit).
    pub fn note_semantic(&mut self, tool: &str, args: &Value) {
        if let Some(fp) = semantic_action_fingerprint(tool, args) {
            self.executed_semantic.insert(fp);
        }
    }

    /// Evaluates every pre-dispatch invariant in strict priority order.
    pub fn check_and_commit(&mut self, req: &DispatchCheck<'_>) -> GateVerdict {
        // 1. Cancel-generation fencing (highest priority — late responses from old generations CANNOT act)
        if req.action_cancel_generation != req.current_cancel_generation {
            self.stats.stale_rejected += 1;
            return GateVerdict::RejectStaleGeneration {
                expected: req.current_cancel_generation,
                got: req.action_cancel_generation,
            };
        }

        // 1b. Goal/utterance fence — discard actions planned for a previous spoken command
        if req.goal_id != self.active_goal_id {
            self.stats.stale_rejected += 1;
            return GateVerdict::RejectStaleGoal {
                active: self.active_goal_id,
                got: req.goal_id,
            };
        }

        // 2. Deduplication by (run_id, plan_revision, seq)
        if self.executed_keys.contains(&req.key) {
            self.stats.duplicate_rejected += 1;
            return GateVerdict::RejectDuplicate(req.key.clone());
        }

        // 2b. Semantic fingerprint across local fast-path + streamed/planned re-plans
        if let Some(fp) = semantic_action_fingerprint(req.tool, req.args) {
            if self.executed_semantic.contains(&fp) {
                self.stats.duplicate_rejected += 1;
                return GateVerdict::RejectSemanticDuplicate(fp);
            }
        }

        // 2c. One destructive close/quit per goal (cmd+w / cmd+q / window_control close).
        // Also block confirm/Enter after a close — Enter accepts quit/save sheets.
        if self.destructive_committed
            && (crate::utterance_gate::is_destructive_desktop_action(req.tool, req.args)
                || crate::skydive_verbs::is_confirm_enter(req.tool, req.args))
        {
            self.stats.duplicate_rejected += 1;
            return GateVerdict::RejectDestructiveQuota {
                reason: "Already performed one close/quit for this goal; verify state before another.".into(),
            };
        }

        // 3. Provider readiness contract: hold desktop actions if readiness is unknown
        if !req.provider_ready {
            return GateVerdict::HoldReadinessUnknown;
        }

        // 4. Window identity guard (e.g. user switched WhatsApp chats or sandbox lost focus)
        if let (Some(bound), Some(curr)) = (req.bound_window, req.current_window) {
            if !bound.matches(curr) {
                self.stats.window_mismatch_rejected += 1;
                return GateVerdict::RejectWindowChanged {
                    expected: format!("{} ({})", bound.title, bound.process_name),
                    actual: format!("{} ({})", curr.title, curr.process_name),
                };
            }
        }

        // 5. Navigation barrier: element IDs from before a navigation are stale!
        let uses_element_id = req
            .args
            .get("id")
            .and_then(|v| v.as_str())
            .is_some_and(|id| !id.trim().is_empty());
        if uses_element_id && (self.nav_dirty || req.action_dom_generation < self.dom_generation) {
            self.stats.navigation_held += 1;
            return GateVerdict::HoldNavigationBarrier {
                reason: "A prior navigation invalidated old UIA element IDs; refresh DOM before clicking.".into(),
            };
        }

        // 6. Consequential action authorization + zero-auto-retry protection
        if is_consequential_step(req.tool, req.args) {
            if !req.consequential_authorized {
                self.stats.unauthorized_blocked += 1;
                return GateVerdict::HoldAuthorizationRequired {
                    reason: format!(
                        "Consequential action '{}' requires explicit authorization and verified target binding.",
                        req.tool
                    ),
                };
            }
            let dedup_sig = format!(
                "{}:{}:{}:{}",
                req.key.run_id,
                req.bound_window.map(|w| w.title.as_str()).unwrap_or(""),
                req.tool,
                req.args
            );
            if !self.attempted_consequential.insert(dedup_sig) {
                self.stats.duplicate_rejected += 1;
                return GateVerdict::HoldUncertainDelivery {
                    reason: "This send/post/delete action was already dispatched; inspect visible evidence instead of auto-retrying.".into(),
                };
            }
        }

        // Commit dispatch key, semantic fingerprint, & mark navigation barrier if this action navigates
        self.executed_keys.insert(req.key.clone());
        if let Some(fp) = semantic_action_fingerprint(req.tool, req.args) {
            self.executed_semantic.insert(fp);
        }
        if crate::utterance_gate::is_destructive_desktop_action(req.tool, req.args) {
            self.destructive_committed = true;
        }
        if is_navigation_tool(req.tool) {
            self.nav_dirty = true;
        }
        self.stats.allowed += 1;
        GateVerdict::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn enforces_generation_dedup_readiness_navigation_window_and_consequential_guards() {
        let mut gate = ExecutionGate::new();
        let rev = gate.next_plan_revision();
        let key1 = ActionKey {
            run_id: "r1".into(),
            plan_revision: rev,
            seq: 1,
        };

        // 1. Unknown readiness blocks desktop action
        let v0 = gate.check_and_commit(&DispatchCheck {
            key: key1.clone(),
            action_cancel_generation: 3,
            current_cancel_generation: 3,
            action_dom_generation: 0,
            provider_ready: false,
            tool: "open_url",
            args: &json!({"url": "https://youtube.com"}),
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert_eq!(v0, GateVerdict::HoldReadinessUnknown);

        // 2. Stale cancel generation is rejected
        let v_stale = gate.check_and_commit(&DispatchCheck {
            key: key1.clone(),
            action_cancel_generation: 2,
            current_cancel_generation: 3,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "open_url",
            args: &json!({"url": "https://youtube.com"}),
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert!(matches!(v_stale, GateVerdict::RejectStaleGeneration { expected: 3, got: 2 }));

        // 3. Valid navigation commits and raises navigation barrier
        let v_ok = gate.check_and_commit(&DispatchCheck {
            key: key1.clone(),
            action_cancel_generation: 3,
            current_cancel_generation: 3,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "open_url",
            args: &json!({"url": "https://youtube.com"}),
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert_eq!(v_ok, GateVerdict::Allow);

        // 4. Replaying same (run_id, plan_revision, seq) when final response echoes it is rejected!
        let v_dup = gate.check_and_commit(&DispatchCheck {
            key: key1.clone(),
            action_cancel_generation: 3,
            current_cancel_generation: 3,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "open_url",
            args: &json!({"url": "https://youtube.com"}),
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert!(matches!(v_dup, GateVerdict::RejectDuplicate(_)));

        // 5. Clicking old element ID e5 before DOM refreshes is blocked by navigation barrier!
        let key2 = ActionKey {
            run_id: "r1".into(),
            plan_revision: rev,
            seq: 2,
        };
        let v_nav = gate.check_and_commit(&DispatchCheck {
            key: key2.clone(),
            action_cancel_generation: 3,
            current_cancel_generation: 3,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "click",
            args: &json!({"id": "e5"}),
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert!(matches!(v_nav, GateVerdict::HoldNavigationBarrier { .. }));

        // After DOM refreshes, fresh element click succeeds!
        gate.note_dom_refreshed();
        let dom_gen = gate.dom_generation();
        let v_click = gate.check_and_commit(&DispatchCheck {
            key: key2,
            action_cancel_generation: 3,
            current_cancel_generation: 3,
            action_dom_generation: dom_gen,
            provider_ready: true,
            tool: "click",
            args: &json!({"id": "e5"}),
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert_eq!(v_click, GateVerdict::Allow);

        // 6. Window switch blocks sending to the wrong WhatsApp chat!
        let bound = WindowBinding {
            hwnd: 50,
            process_name: "Dia.exe".into(),
            title: "Ahmed - WhatsApp".into(),
        };
        let switched = WindowBinding {
            hwnd: 50,
            process_name: "Dia.exe".into(),
            title: "Work Group - WhatsApp".into(),
        };
        let key3 = ActionKey {
            run_id: "r1".into(),
            plan_revision: rev,
            seq: 3,
        };
        let v_win = gate.check_and_commit(&DispatchCheck {
            key: key3.clone(),
            action_cancel_generation: 3,
            current_cancel_generation: 3,
            action_dom_generation: dom_gen,
            provider_ready: true,
            tool: "click",
            args: &json!({"name": "Send"}),
            bound_window: Some(&bound),
            current_window: Some(&switched),
            goal_id: 0,
            consequential_authorized: true,
        });
        assert!(matches!(v_win, GateVerdict::RejectWindowChanged { .. }));

        // 7. Unauthorized Send is blocked; authorized Send runs ONCE and refuses automatic retry!
        let v_unauth = gate.check_and_commit(&DispatchCheck {
            key: key3.clone(),
            action_cancel_generation: 3,
            current_cancel_generation: 3,
            action_dom_generation: dom_gen,
            provider_ready: true,
            tool: "click",
            args: &json!({"name": "Send"}),
            bound_window: Some(&bound),
            current_window: Some(&bound),
            goal_id: 0,
            consequential_authorized: false,
        });
        assert!(matches!(v_unauth, GateVerdict::HoldAuthorizationRequired { .. }));

        let v_send = gate.check_and_commit(&DispatchCheck {
            key: key3,
            action_cancel_generation: 3,
            current_cancel_generation: 3,
            action_dom_generation: dom_gen,
            provider_ready: true,
            tool: "click",
            args: &json!({"name": "Send"}),
            bound_window: Some(&bound),
            current_window: Some(&bound),
            goal_id: 0,
            consequential_authorized: true,
        });
        assert_eq!(v_send, GateVerdict::Allow);

        // Automatic retry on new seq for the exact same Send is blocked as uncertain delivery!
        let key4 = ActionKey {
            run_id: "r1".into(),
            plan_revision: rev,
            seq: 4,
        };
        let v_retry = gate.check_and_commit(&DispatchCheck {
            key: key4,
            action_cancel_generation: 3,
            current_cancel_generation: 3,
            action_dom_generation: dom_gen,
            provider_ready: true,
            tool: "click",
            args: &json!({"name": "Send"}),
            bound_window: Some(&bound),
            current_window: Some(&bound),
            goal_id: 0,
            consequential_authorized: true,
        });
        assert!(matches!(v_retry, GateVerdict::HoldUncertainDelivery { .. }));
    }

    #[test]
    fn semantic_dedupe_blocks_local_then_streamed_open_app_and_hotkeys() {
        let mut gate = ExecutionGate::new();
        let rev1 = gate.next_plan_revision();
        let open_args = json!({"app": "Google Chrome"});
        let v1 = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r1".into(),
                plan_revision: rev1,
                seq: 1,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "open_app",
            args: &open_args,
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert_eq!(v1, GateVerdict::Allow);

        // Streamed duplicate under a new plan revision / seq must still be rejected.
        let rev2 = gate.next_plan_revision();
        let open_args2 = json!({"app": "chrome"});
        let v2 = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r1".into(),
                plan_revision: rev2,
                seq: 1,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "open_app",
            args: &open_args2,
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert!(matches!(v2, GateVerdict::RejectSemanticDuplicate(_)));

        let tab = json!({"keys": if cfg!(target_os = "macos") { "cmd+t" } else { "ctrl+t" }});
        let v_tab = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r1".into(),
                plan_revision: rev2,
                seq: 2,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "hotkey",
            args: &tab,
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert_eq!(v_tab, GateVerdict::Allow);

        let v_tab2 = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r1".into(),
                plan_revision: rev2,
                seq: 3,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "hotkey",
            args: &tab,
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert!(matches!(v_tab2, GateVerdict::RejectSemanticDuplicate(_)));
    }

    #[test]
    fn close_tab_hotkey_is_once_per_run_and_helpers_reject_close_all() {
        assert!(is_close_all_or_quit_hotkey("cmd+shift+w"));
        assert!(is_close_all_or_quit_hotkey("ctrl+shift+w"));
        assert!(is_close_all_or_quit_hotkey("cmd+q"));
        assert!(!is_close_all_or_quit_hotkey("cmd+w"));
        assert!(!is_close_all_or_quit_hotkey("ctrl+w"));
        assert_eq!(
            single_tab_close_hotkey(),
            if cfg!(target_os = "macos") {
                "cmd+w"
            } else {
                "ctrl+w"
            }
        );

        let mut gate = ExecutionGate::new();
        let rev = gate.next_plan_revision();
        let close = json!({"keys": single_tab_close_hotkey()});
        let v_ok = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r1".into(),
                plan_revision: rev,
                seq: 1,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "hotkey",
            args: &close,
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert_eq!(v_ok, GateVerdict::Allow);
        assert!(gate.already_semantic("hotkey", &close));

        let v_dup = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r1".into(),
                plan_revision: rev,
                seq: 2,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "hotkey",
            args: &close,
            bound_window: None,
            current_window: None,
            goal_id: 0,
            consequential_authorized: false,
        });
        assert!(matches!(v_dup, GateVerdict::RejectSemanticDuplicate(_)));
    }

    #[test]
    fn fingerprints_normalize_chrome_app_names() {
        assert_eq!(
            semantic_action_fingerprint("open_app", &json!({"app": "Google Chrome"})),
            semantic_action_fingerprint("open_app", &json!({"app": "chrome"}))
        );
        assert_eq!(
            semantic_action_fingerprint("hotkey", &json!({"keys": "Cmd + W"})),
            Some("hotkey:cmd+w".into())
        );
    }

    #[test]
    fn stale_goal_and_destructive_quota_reject() {
        let mut gate = ExecutionGate::new();
        gate.begin_goal(7);
        let close = json!({"keys": single_tab_close_hotkey()});
        let v1 = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r".into(),
                plan_revision: gate.plan_revision(),
                seq: 1,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "hotkey",
            args: &close,
            bound_window: None,
            current_window: None,
            goal_id: 7,
            consequential_authorized: false,
        });
        assert_eq!(v1, GateVerdict::Allow);

        let v_stale = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r".into(),
                plan_revision: gate.plan_revision(),
                seq: 2,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "window_control",
            args: &json!({"action": "close", "title": "YouTube"}),
            bound_window: None,
            current_window: None,
            goal_id: 6, // previous goal
            consequential_authorized: false,
        });
        assert!(matches!(v_stale, GateVerdict::RejectStaleGoal { .. }));

        let v_quota = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r".into(),
                plan_revision: gate.plan_revision(),
                seq: 3,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "window_control",
            args: &json!({"action": "close", "title": "YouTube"}),
            bound_window: None,
            current_window: None,
            goal_id: 7,
            consequential_authorized: false,
        });
        assert!(matches!(v_quota, GateVerdict::RejectDestructiveQuota { .. }));
    }

    #[test]
    fn launch_dedupes_with_open_app_and_confirm_blocked_after_close() {
        let mut gate = ExecutionGate::new();
        gate.begin_goal(1);
        let open = json!({"app": "Chrome"});
        assert_eq!(
            gate.check_and_commit(&DispatchCheck {
                key: ActionKey {
                    run_id: "r".into(),
                    plan_revision: gate.plan_revision(),
                    seq: 1,
                },
                action_cancel_generation: 1,
                current_cancel_generation: 1,
                action_dom_generation: 0,
                provider_ready: true,
                tool: "open_app",
                args: &open,
                bound_window: None,
                current_window: None,
                goal_id: 1,
                consequential_authorized: false,
            }),
            GateVerdict::Allow
        );
        let launch = json!({"app": "Chrome"});
        let dup = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r".into(),
                plan_revision: gate.plan_revision(),
                seq: 2,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "launch",
            args: &launch,
            bound_window: None,
            current_window: None,
            goal_id: 1,
            consequential_authorized: false,
        });
        assert!(matches!(dup, GateVerdict::RejectSemanticDuplicate(_)));

        gate.begin_goal(2);
        let close = json!({"keys": single_tab_close_hotkey()});
        assert_eq!(
            gate.check_and_commit(&DispatchCheck {
                key: ActionKey {
                    run_id: "r".into(),
                    plan_revision: gate.plan_revision(),
                    seq: 1,
                },
                action_cancel_generation: 1,
                current_cancel_generation: 1,
                action_dom_generation: 0,
                provider_ready: true,
                tool: "hotkey",
                args: &close,
                bound_window: None,
                current_window: None,
                goal_id: 2,
                consequential_authorized: false,
            }),
            GateVerdict::Allow
        );
        let confirm_blocked = gate.check_and_commit(&DispatchCheck {
            key: ActionKey {
                run_id: "r".into(),
                plan_revision: gate.plan_revision(),
                seq: 2,
            },
            action_cancel_generation: 1,
            current_cancel_generation: 1,
            action_dom_generation: 0,
            provider_ready: true,
            tool: "confirm",
            args: &json!({}),
            bound_window: None,
            current_window: None,
            goal_id: 2,
            consequential_authorized: false,
        });
        assert!(matches!(
            confirm_blocked,
            GateVerdict::RejectDestructiveQuota { .. }
        ));
    }
}
