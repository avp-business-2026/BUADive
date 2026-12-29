pub mod app_command;
pub mod app_notes;
pub mod command_log;
pub mod config;
pub mod indonesian;
pub mod memory;
pub mod network;
pub mod paths;
pub mod arabic;
pub mod russian;
pub mod steer;
pub mod trace;
pub mod verify_guard;

pub use app_command::AppCommand;
pub use app_notes::{sanitize_note_line, AppNoteEntry, AppNotesStore};
pub use command_log::{
    command_log_dir, command_log_display_path, command_log_path, log_ignored_utterance,
    ActionSource, CommandLogEntry, COMMAND_LOG_ROTATE_BYTES,
};
pub use config::{
    default_excluded_apps, find_moonshine_medium, is_excluded_app, moonshine_medium_installed,
    AppConfig, ByokConfig, Dive4ExperimentsConfig, HotkeyConfig, NotchMode, ProviderKind,
    ReasoningEffort, SpeechModel, VoiceConfig, VoiceFeedbackMode, XAI_DEFAULT_BASE_URL,
    XAI_DEFAULT_FAST_MODEL, XAI_DEFAULT_SMART_MODEL,
};
pub use memory::{MemoryHit, MemoryStore, RecentVisit};
pub use network::{
    detect_quota_or_rate_limit, diagnose_provider_error, diagnose_slow_turn, FailureDiagnosis,
    NetworkMonitor, NetworkSnapshot, NetworkStatus,
};
pub use steer::{ControlPriority, SteerEvent, SteerSignal, SteerSource, SteeringHub};
pub use trace::{
    fnv1a_64, AttemptOutcome, AttemptSpan, CorrelationIds, ImageSourceKind, ImageTelemetry,
    LatencyStats, RunMetrics, RunTrace, TraceEvent, TraceEventKind, TraceStore, VerificationState,
    TRACE_SCHEMA_VERSION,
};

pub use uuid::Uuid;
pub use verify_guard::{
    block_personal_in_verify, is_verify_mode, personal_data_app_hit, request_new_session,
    take_new_session_request, PERSONAL_DATA_APPS,
};

/// The English phrase the local matchers know for a Russian, Arabic or Indonesian one.
pub fn to_english(raw: &str) -> Option<String> {
    russian::interpret(raw)
        .or_else(|| arabic::interpret(raw))
        .or_else(|| indonesian::command(raw).map(Into::into))
}

#[cfg(target_os = "linux")]
pub mod linux;
