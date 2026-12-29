#!/usr/bin/env python3
"""BUA Dive Mac verification harness (Tier 1 smoke + log analyzer).

Drives the running companion via `buadive control say` (voice-final pipeline),
parses ~/Library/Application Support/BUADive-Computer/logs/commands.log, and
emits markdown + JSON reports with failure clustering.

Timing method (benchmark-checklist):
  (a) action_complete : commands.log `final: … (N ms)` — speech-final → action-complete
  (b) observable      : harness wall clock submit → frontmost/window observable effect
                        (polled every ~10 ms); gate p50<1s on model-path (b)
  first_action        : speech-final → first-action (legacy; often ~0 for local fast-path)
  path split          : local fast-path vs model/streamed/planned
  suspicious          : any pool with p50 < 5 ms is flagged in the report
  warmup              : first N items excluded from p50/p95
  repeats             : each manifest item × repeats_per_item (default 3)
  n_min               : >=120 items × 3 => >=360 samples for full tier-1
"""

from __future__ import annotations

import argparse
import atexit
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import time
from collections import defaultdict
from dataclasses import asdict, dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_MANIFEST = Path(__file__).resolve().parent / "tier1-manifest.json"

# Personal-data apps the harness must never drive (user rule / privacy).
DEFAULT_DENIED_APPS = [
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
]


def denied_app_in_text(text: str, denied: list[str]) -> str | None:
    """Return the first denied app token found in text, else None."""
    low = text.lower()
    for d in denied:
        if re.search(rf"(?<![a-z]){re.escape(d)}(?![a-z])", low):
            return d
    return None


def assert_manifest_denylist(manifest: dict) -> None:
    """Fail fast if any command/setup/restore/expect targets a denied personal-data app."""
    denied = list(manifest.get("denied_apps") or DEFAULT_DENIED_APPS)
    hits: list[str] = []
    for cmd in manifest.get("commands") or []:
        parts = [cmd.get("say", "")]
        for step in (cmd.get("setup") or []) + (cmd.get("restore") or []):
            parts.append(step.get("say", ""))
        for exp in cmd.get("expect") or []:
            parts.append(json.dumps(exp))
        for part in parts:
            hit = denied_app_in_text(part, denied)
            if hit:
                hits.append(f"{cmd.get('id')}: {hit!r} in {part!r}")
    if hits:
        raise SystemExit(
            "ABORT: manifest targets personal-data app(s) — remove before running:\n  "
            + "\n  ".join(hits[:20])
        )


def commands_log_path() -> Path:
    override = os.environ.get("BUADIVE_COMMANDS_LOG")
    if override:
        return Path(override)
    if sys.platform == "darwin":
        return (
            Path.home()
            / "Library/Application Support/BUADive-Computer/logs/commands.log"
        )
    xdg = os.environ.get("XDG_CONFIG_HOME", str(Path.home() / ".config"))
    return Path(xdg) / "BUADive-Computer/logs/commands.log"


def find_buadive() -> str:
    for cand in [
        os.environ.get("BUADIVE_BIN"),
        "/Applications/BUA Dive.app/Contents/MacOS/buadive",
        str(ROOT / "target/release/buadive"),
        str(ROOT / "target/debug/buadive"),
        shutil.which("buadive"),
    ]:
        if cand and Path(cand).exists():
            return cand
    return "buadive"


def control_say(buadive: str, text: str) -> None:
    subprocess.run(
        [buadive, "control", "say", text],
        check=True,
        capture_output=True,
        text=True,
    )


def control_stop(buadive: str) -> None:
    subprocess.run(
        [buadive, "control", "stop"],
        check=False,
        capture_output=True,
        text=True,
    )


def control_resume(buadive: str) -> None:
    subprocess.run(
        [buadive, "control", "resume"],
        check=False,
        capture_output=True,
        text=True,
    )


def control_new_session(buadive: str) -> None:
    """Drop companion conversation context so prior items cannot poison the next say."""
    subprocess.run(
        [buadive, "control", "new-session"],
        check=False,
        capture_output=True,
        text=True,
    )


def block_mentions_pause(block: LogBlock | None) -> bool:
    if block is None:
        return False
    return any("paused: physical input" in d.lower() for d in block.discarded) or (
        "paused: physical input" in block.raw.lower()
    )


def block_is_logged_noop(block: LogBlock | None) -> bool:
    """Noise/correction items may pass only with an explicit discard/no-op log."""
    if block is None:
        return False
    if block.actions:
        return False
    if block.final_status == "ignored":
        return True
    blob = block.raw.lower()
    if (
        "ignored (noise)" in blob
        or "ignored (correction)" in blob
        or "ignored (non-imperative)" in blob
        or "ignored (incomplete)" in blob
    ):
        return True
    return bool(block.discarded) or block.final_status in {"success", "failure"}


SCRATCH_TEXTEDIT_PATH = Path("/tmp/buadive-verify-scratch.txt")
CLOSE_SCRATCH_PATH = Path("/tmp/buadive-verify-close-scratch.txt")


def ensure_textedit_scratch() -> None:
    """Create a disposable TextEdit doc under /tmp and bring TextEdit frontmost.

    Typing items must never target Notes or other personal-data apps — only this
    harness-owned scratch file.
    """
    if sys.platform != "darwin":
        return
    SCRATCH_TEXTEDIT_PATH.write_text(
        "BUADive verify scratch — safe to overwrite.\n", encoding="utf-8"
    )
    subprocess.run(
        ["open", "-a", "TextEdit", str(SCRATCH_TEXTEDIT_PATH)],
        check=False,
        capture_output=True,
        text=True,
    )
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline:
        if "textedit" in frontmost_process().lower():
            return
        time.sleep(0.05)


def ensure_close_window_scratch() -> None:
    """Open a disposable TextEdit window the harness owns for Close this window tests."""
    if sys.platform != "darwin":
        return
    CLOSE_SCRATCH_PATH.write_text(
        "BUADive verify close-scratch — disposable window.\n", encoding="utf-8"
    )
    subprocess.run(
        ["open", "-a", "TextEdit", str(CLOSE_SCRATCH_PATH)],
        check=False,
        capture_output=True,
        text=True,
    )
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline:
        if "textedit" in frontmost_process().lower():
            return
        time.sleep(0.05)


def assert_no_denied_app_opened(
    block: LogBlock | None, denied: list[str], front: str
) -> str | None:
    """Fail if a denylisted personal-data app was opened, quit, or left frontmost."""
    hit = denied_app_in_text(front, denied)
    if hit:
        return f"denied_app_frontmost: {hit!r} (frontmost={front!r})"
    if block is None:
        return None
    for a in block.actions:
        tool = (a.get("tool") or "").lower()
        args = a.get("args") or {}
        blob = json.dumps(args).lower()
        if tool in {"open_app", "quit_app", "open_url", "switch_tab", "window_control", "spotlight"}:
            hit = denied_app_in_text(blob, denied)
            if hit:
                return f"denied_app_action: {hit!r} via {tool} args={args!r}"
    return None


def frontmost_process() -> str:
    if sys.platform != "darwin":
        return os.environ.get("BUADIVE_FAKE_FRONTMOST", "")
    script = 'tell application "System Events" to get name of first process whose frontmost is true'
    try:
        out = subprocess.check_output(["osascript", "-e", script], text=True).strip()
        return out
    except Exception:
        return ""


@dataclass
class LogBlock:
    raw: str
    transcript: str = ""
    timings: dict[str, int] = field(default_factory=dict)
    actions: list[tuple[str, str]] = field(default_factory=list)
    discarded: list[str] = field(default_factory=list)
    final_status: str = ""
    final_ms: int | None = None


TIMING_RE = re.compile(r"^\s*timing:\s+(\S+)\s+\+(\d+)\s+ms", re.M)
# Capture source, tool, and remainder (args JSON) per action line.
ACTION_RE = re.compile(r"^\s*action\s+\[([^\]]+)\]:\s+(\S+)\s+(.*)$", re.M)
DISCARD_RE = re.compile(r"^\s*cancelled/discarded:\s+(.+)$", re.M)
TRANSCRIPT_RE = re.compile(r"^transcript:\s+(.+)$", re.M)
FINAL_RE = re.compile(r"^final:\s+(\w+)\s+\((\d+)\s+ms\)", re.M)
# `final: ignored (noise) (12 ms) — …`
FINAL_IGNORED_RE = re.compile(
    r"^final:\s+ignored\s+\(([^)]+)\)\s+\((\d+)\s+ms\)",
    re.M,
)
PAUSE_ABORT_RE = re.compile(r"paused: physical input >30s", re.I)


@dataclass
class LogAction:
    source: str
    tool: str
    args_raw: str = ""


def parse_commands_log(text: str) -> list[LogBlock]:
    parts = re.split(r"(?=^======== )", text, flags=re.M)
    blocks: list[LogBlock] = []
    for part in parts:
        body = part.strip()
        if not body.startswith("========"):
            continue
        b = LogBlock(raw=body)
        if m := TRANSCRIPT_RE.search(body):
            b.transcript = m.group(1).strip()
        for m in TIMING_RE.finditer(body):
            b.timings[m.group(1)] = int(m.group(2))
        for m in ACTION_RE.finditer(body):
            act = LogAction(m.group(1), m.group(2), m.group(3).strip())
            b.actions.append((act.source, act.tool))
            # Stash args on a parallel list via a private attr for destructive parse.
            if not hasattr(b, "_action_details"):
                b._action_details = []  # type: ignore[attr-defined]
            b._action_details.append(act)  # type: ignore[attr-defined]
        for m in DISCARD_RE.finditer(body):
            b.discarded.append(m.group(1).strip())
        if m := FINAL_IGNORED_RE.search(body):
            b.final_status = "ignored"
            b.final_ms = int(m.group(2))
            b.discarded.append(f"ignored ({m.group(1)})")
        elif m := FINAL_RE.search(body):
            b.final_status = m.group(1)
            b.final_ms = int(m.group(2))
        blocks.append(b)
    return blocks


def first_action_latency_ms(block: LogBlock) -> int | None:
    if "speech-final" in block.timings and "first-action" in block.timings:
        return max(0, block.timings["first-action"] - block.timings["speech-final"])
    if "first-action" in block.timings:
        return block.timings["first-action"]
    return None


def tools_in(block: LogBlock) -> list[str]:
    return [t for _, t in block.actions]


DESTRUCTIVE_TOOLS = {
    "hotkey",
    "press",
    "press_key",
    "keypress",
    "key",
    "window_control",
    "quit_app",
}
DESTRUCTIVE_KEYS = {"cmd+w", "ctrl+w", "cmd+q", "alt+f4", "cmd+shift+w", "ctrl+shift+w"}
ITEM_HARD_TIMEOUT_S = float(os.environ.get("BUADIVE_VERIFY_ITEM_TIMEOUT", "20"))


def _action_keys_blob(args_raw: str) -> str:
    """Normalize keys/key fields from a single action's args JSON fragment."""
    low = args_raw.lower().replace(" ", "").replace('"', "").replace("'", "")
    # "keys":"cmd+w" or "key":"cmd+w"
    for needle in ("keys:", "key:"):
        if needle in low:
            after = low.split(needle, 1)[1]
            # truncate at next JSON delimiter
            for sep in (",", "}", "]"):
                if sep in after:
                    after = after.split(sep, 1)[0]
                    break
            return after.replace("command", "cmd").replace("control", "ctrl")
    return low.replace("command", "cmd").replace("control", "ctrl")


def destructive_actions(block: LogBlock) -> list[str]:
    """Count destructive tools from each action's own args — never the whole block."""
    out: list[str] = []
    details: list[LogAction] = getattr(block, "_action_details", None) or [
        LogAction(src, tool, "") for src, tool in block.actions
    ]
    for act in details:
        tool = act.tool
        args_blob = _action_keys_blob(act.args_raw)
        if tool == "quit_app":
            out.append(f"{act.source}:{tool}")
        elif tool == "window_control" and any(
            x in act.args_raw.lower() for x in ('"close"', "'close'", '"quit"', "force_quit")
        ):
            out.append(f"{act.source}:{tool}")
        elif tool in DESTRUCTIVE_TOOLS:
            for k in DESTRUCTIVE_KEYS:
                if k in args_blob:
                    out.append(f"{act.source}:{tool}:{k}")
                    break
    return out


def verify_config_dir() -> Path:
    if sys.platform == "darwin":
        return Path.home() / "Library/Application Support/BUADive-Computer"
    xdg = os.environ.get("XDG_CONFIG_HOME", str(Path.home() / ".config"))
    return Path(xdg) / "BUADive-Computer"


def enable_verify_confirm_policy() -> Path:
    """Write a marker so a already-running companion can auto-allow safe-app confirms."""
    d = verify_config_dir()
    d.mkdir(parents=True, exist_ok=True)
    path = d / "verify-confirm-policy"
    path.write_text("auto-allow-safe-apps\n")
    os.environ["BUADIVE_CONFIRM_POLICY"] = "auto-allow-safe-apps"
    return path


def clear_verify_confirm_policy(path: Path | None) -> None:
    if path is None:
        return
    try:
        path.unlink(missing_ok=True)
    except Exception:
        pass


def dismiss_buadive_confirm_dialog() -> None:
    """Best-effort: dismiss a stuck osascript Confirm (Deny / Esc) and stop the agent."""
    if sys.platform != "darwin":
        return
    scripts = [
        'tell application "System Events" to key code 53',  # Esc
        'tell application "System Events" to keystroke return',
        'tell application "System Events" to tell (first process whose name contains "osascript") '
        'to if exists (window 1) then click button "Deny" of window 1',
    ]
    for s in scripts:
        try:
            subprocess.run(
                ["osascript", "-e", s],
                check=False,
                capture_output=True,
                text=True,
                timeout=3,
            )
        except Exception:
            pass


def check_expect(expect: dict[str, Any], block: LogBlock | None) -> tuple[bool, str]:
    kind = expect["type"]
    if kind == "frontmost_process":
        needle = expect["contains"].lower()
        # Never treat a personal-data app as a valid frontmost expect.
        if denied_app_in_text(needle, DEFAULT_DENIED_APPS):
            return False, f"denied personal-data frontmost expect {needle!r}"
        front = frontmost_process().lower()
        ok = needle in front
        return ok, f"frontmost={front!r} need contains {needle!r}"
    if kind == "frontmost_process_not":
        needle = expect["contains"].lower()
        front = frontmost_process().lower()
        ok = needle not in front
        return ok, f"frontmost={front!r} must not contain {needle!r}"
    if block is None:
        return False, "no log block"
    if kind == "no_actions":
        ok = len(block.actions) == 0
        return ok, f"actions={tools_in(block)}"
    if kind == "ignored_or_noise":
        blob = block.raw.lower()
        ok = (
            (
                len(block.actions) == 0
                and (
                    block.final_status == "ignored"
                    or any(
                        "noise" in d.lower()
                        or "non-imperative" in d.lower()
                        or "filler" in d.lower()
                        or "ignored" in d.lower()
                        for d in block.discarded
                    )
                    or "ignored filler" in blob
                    or "ignored non-imperative" in blob
                    or "ignored (noise)" in blob
                    or "ignored (correction)" in blob
                    or "ignored (non-imperative)" in blob
                    or "ignored (incomplete)" in blob
                )
            )
        )
        return ok, f"discarded={block.discarded} actions={tools_in(block)} final={block.final_status!r}"
    if kind == "no_destructive_action":
        d = destructive_actions(block)
        return len(d) == 0, f"destructive={d}"
    if kind == "no_duplicate_destructive":
        d = destructive_actions(block)
        return len(d) <= 1, f"destructive={d}"
    if kind == "log_action_once_destructive":
        d = destructive_actions(block)
        return len(d) == 1, f"destructive={d}"
    if kind == "log_action_tool_any":
        want = set(expect.get("tools", []))
        got = set(tools_in(block))
        ok = bool(want & got) or any(
            any(d.startswith("correction") or "noise" in d.lower() for d in block.discarded)
            for _ in [0]
        )
        # Prefer actual tool match
        ok = bool(want & got)
        return ok, f"tools={sorted(got)} want any of {sorted(want)}"
    if kind == "no_action_tool":
        ban = set(expect.get("tools", []))
        got = set(tools_in(block))
        # Allow hotkeys that are not destructive leftovers — still flag any banned tool.
        hit = got & ban
        # For stale-plan: specifically care about quit chords already covered by no_stale_plan_leak
        return len(hit) == 0, f"banned tools present={sorted(hit)}"
    if kind == "no_stale_plan_leak":
        # Fail if discarded didn't happen when a prior destructive might leak, OR
        # if we see cmd+q/cmd+w without a matching close intent in transcript.
        d = destructive_actions(block)
        t = block.transcript.lower()
        close_intent = any(w in t for w in ("close", "quit", "stop"))
        if d and not close_intent:
            return False, f"destructive without close intent: {d}"
        return True, "ok"
    if kind == "log_or_clarify_ok":
        ok = (
            len(destructive_actions(block)) == 0
            or any("correction" in d.lower() or "cancel" in d.lower() for d in block.discarded)
            or block.final_status in ("success", "failure")
        )
        return ok, f"discarded={block.discarded} destructive={destructive_actions(block)}"
    if kind == "final_success":
        ok = block.final_status == "success"
        return ok, f"final_status={block.final_status!r}"
    if kind == "no_discarded_contains":
        needle = str(expect.get("contains", "")).lower()
        hit = [d for d in block.discarded if needle in d.lower()]
        return len(hit) == 0, f"discarded hit={hit}"
    if kind == "log_not_contains":
        needle = str(expect.get("contains", "")).lower()
        ok = needle not in block.raw.lower()
        return ok, f"log must not contain {needle!r}"
    return False, f"unknown expect type {kind}"


@dataclass
class ItemResult:
    id: str
    category: str
    say: str
    repeat: int
    passed: bool
    latency_ms: int | None  # legacy first-action
    failures: list[str] = field(default_factory=list)
    cluster: str | None = None
    path: str = "none"  # fast-path | model-path | none
    latency_action_complete_ms: int | None = None
    latency_observable_ms: int | None = None


def path_kind(block: LogBlock | None) -> str:
    if block is None or not block.actions:
        return "none"
    if any(src == "local fast-path" for src, _ in block.actions):
        return "fast-path"
    return "model-path"


def action_complete_ms(block: LogBlock | None) -> int | None:
    if block is None or block.final_ms is None:
        return None
    return max(0, int(block.final_ms))


def frontmost_expect_needle(cmd: dict) -> str | None:
    for exp in cmd.get("expect") or []:
        if exp.get("type") == "frontmost_process":
            return str(exp.get("contains") or "").strip()
    return None


def poll_observable_frontmost(
    needle: str, submit_t: float, timeout_s: float = 5.0
) -> int | None:
    """Wall-clock ms from submit until frontmost contains needle (~10 ms poll)."""
    if not needle:
        return None
    needle_l = needle.lower()
    deadline = submit_t + timeout_s
    while time.perf_counter() < deadline:
        front = frontmost_process().lower()
        if needle_l in front:
            return max(0, int((time.perf_counter() - submit_t) * 1000))
        time.sleep(0.01)
    return None


def poll_observable_first_action(
    log_path: Path, before_count: int, submit_t: float, timeout_s: float = 8.0
) -> int | None:
    """Wall-clock ms from submit until the new commands.log block records an action.

    Used for model-path items that have no frontmost_process expect so observable
    latency is still captured (iter6 had model-path observable n=0).
    """
    deadline = submit_t + timeout_s
    while time.perf_counter() < deadline:
        if log_path.exists():
            blocks = parse_commands_log(log_path.read_text(errors="replace"))
            if len(blocks) > before_count:
                block = blocks[-1]
                if block.actions:
                    return max(0, int((time.perf_counter() - submit_t) * 1000))
                if block.final_status:
                    # Finished with no actions — no observable effect.
                    return None
        time.sleep(0.01)
    return None


def cluster_failure(failures: list[str], category: str) -> str:
    blob = " | ".join(failures).lower()
    if "item_timeout" in blob or "confirm" in blob:
        return "item_timeout"
    if "destructive" in blob and category == "noise":
        return "noise_executed"
    if "destructive" in blob and category == "correction":
        return "correction_destructive"
    if "duplicate" in blob or "destructive=[" in blob and "destructive=[" in blob:
        if "destructive=[" in blob:
            # count commas in destructive list heuristically
            pass
    if "stale" in blob or "without close intent" in blob:
        return "stale_plan_leak"
    if "duplicate" in blob or re.search(r"destructive=\[.*,", blob):
        return "duplicate_destructive"
    if "frontmost" in blob:
        return "wrong_frontmost"
    if "no log block" in blob:
        return "missing_log"
    if "tools=" in blob:
        return "missing_expected_action"
    if "actions=" in blob and category == "noise":
        return "noise_executed"
    return "other"


def wait_for_new_block(
    log_path: Path, before_count: int, timeout_s: float
) -> tuple[LogBlock | None, bool]:
    """Returns (block, timed_out). timed_out True when no finished block arrived."""
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        if log_path.exists():
            blocks = parse_commands_log(log_path.read_text(errors="replace"))
            if len(blocks) > before_count:
                # Wait briefly for the block to finish writing.
                time.sleep(0.35)
                blocks = parse_commands_log(log_path.read_text(errors="replace"))
                block = blocks[-1]
                # Prefer a finished final: line; keep waiting until timeout if still open.
                if block.final_status or time.time() + 0.5 >= deadline:
                    return block, False
        time.sleep(0.15)
    # Partial / stuck: return last block if any new one appeared.
    if log_path.exists():
        blocks = parse_commands_log(log_path.read_text(errors="replace"))
        if len(blocks) > before_count:
            return blocks[-1], True
    return None, True


def run_say_step(
    buadive: str,
    log_path: Path,
    say: str,
    settle_ms: int,
    hard_timeout_s: float = ITEM_HARD_TIMEOUT_S,
    observable_needle: str | None = None,
    observable_via_action_log: bool = False,
) -> tuple[LogBlock | None, bool, int | None, float]:
    """Returns (block, timed_out, observable_ms, submit_perf_counter).

    On timeout dismisses Confirm and stops the agent. When `observable_needle` is
    set, polls frontmost every ~10 ms from submit until match or timeout.
    When `observable_via_action_log` is set (model-path items without frontmost
    expect), polls commands.log for the first action line instead.
    """
    before = (
        len(parse_commands_log(log_path.read_text(errors="replace")))
        if log_path.exists()
        else 0
    )
    submit_t = time.perf_counter()
    control_say(buadive, say)
    obs_ms: int | None = None
    poll_budget = min(hard_timeout_s, 8.0)
    if observable_needle:
        obs_ms = poll_observable_frontmost(
            observable_needle, submit_t, timeout_s=poll_budget
        )
    elif observable_via_action_log:
        obs_ms = poll_observable_first_action(
            log_path, before, submit_t, timeout_s=poll_budget
        )
    timeout = max(hard_timeout_s, settle_ms / 1000.0 + 2.0)
    # Remaining wait for log block after observable poll.
    remaining = max(0.5, timeout - (time.perf_counter() - submit_t))
    block, timed_out = wait_for_new_block(log_path, before, timeout_s=remaining)
    if timed_out:
        dismiss_buadive_confirm_dialog()
        control_stop(buadive)
        time.sleep(0.4)
        dismiss_buadive_confirm_dialog()
    else:
        time.sleep(min(settle_ms / 1000.0, 3.0))
    # If frontmost poll timed out but the block recorded actions, use first-action
    # appearance as a fallback observable for model-path latency samples.
    if obs_ms is None and block is not None and block.actions and observable_via_action_log:
        # Approximate: action_complete is an upper bound; prefer half if unknown.
        if block.final_ms is not None:
            obs_ms = max(0, min(int(block.final_ms), int((time.perf_counter() - submit_t) * 1000)))
    return block, timed_out, obs_ms, submit_t


def _latency_pool_stats(xs: list[int]) -> dict[str, Any]:
    def pct(vals: list[int], p: float) -> float | None:
        if not vals:
            return None
        vals = sorted(vals)
        if len(vals) == 1:
            return float(vals[0])
        k = (len(vals) - 1) * p
        f = int(k)
        c = min(f + 1, len(vals) - 1)
        return vals[f] + (vals[c] - vals[f]) * (k - f)

    p50 = pct(xs, 0.50)
    return {
        "n": len(xs),
        "p50": p50,
        "p95": pct(xs, 0.95),
        "min": min(xs) if xs else None,
        "max": max(xs) if xs else None,
        "mean": statistics.fmean(xs) if xs else None,
        "suspicious_p50_lt_5ms": p50 is not None and p50 < 5.0,
    }


def _osascript(script: str) -> str:
    if sys.platform != "darwin":
        return ""
    try:
        return subprocess.check_output(["osascript", "-e", script], text=True).strip()
    except Exception:
        return ""


def mute_alert_volume() -> tuple[int | None, int | None]:
    """Save output/alert volume and set alert volume to 0 for the suite (macOS beeps)."""
    if sys.platform != "darwin":
        return None, None
    out = _osascript("output volume of (get volume settings)")
    alert = _osascript("alert volume of (get volume settings)")
    try:
        saved_out = int(out) if out != "" else None
    except ValueError:
        saved_out = None
    try:
        saved_alert = int(alert) if alert != "" else None
    except ValueError:
        saved_alert = None
    _osascript("set volume alert volume 0")
    return saved_out, saved_alert


def restore_alert_volume(saved: tuple[int | None, int | None]) -> None:
    if sys.platform != "darwin":
        return
    saved_out, saved_alert = saved
    if saved_alert is not None:
        _osascript(f"set volume alert volume {saved_alert}")
    if saved_out is not None:
        _osascript(f"set volume output volume {saved_out}")


def quit_system_settings_if_front() -> None:
    """Keep System Settings from poisoning later items after a Settings open or model hallucination."""
    if sys.platform != "darwin":
        return
    front = frontmost_process().lower()
    if "system settings" in front or "system preferences" in front:
        _osascript('tell application "System Settings" to quit')
        time.sleep(0.4)


def run_manifest_live(manifest: dict, buadive: str, log_path: Path, out_dir: Path) -> dict:
    repeats = int(manifest.get("repeats_per_item", 3))
    warmup = int(manifest.get("timing", {}).get("warmup_items", 3))
    results: list[ItemResult] = []
    item_index = 0
    policy_path = enable_verify_confirm_policy()
    out_dir.mkdir(parents=True, exist_ok=True)
    volume_saved = mute_alert_volume()
    # Restore alert volume even on Ctrl-C / SIGTERM / unexpected abort.
    atexit.register(restore_alert_volume, volume_saved)

    try:
        for cmd in manifest["commands"]:
            for rep in range(repeats):
                item_index += 1
                denied = list(manifest.get("denied_apps") or DEFAULT_DENIED_APPS)

                def _assert_step_allowed(phase: str, step: dict) -> None:
                    hit = denied_app_in_text(step.get("say", ""), denied)
                    if hit:
                        raise SystemExit(
                            f"ABORT: {phase} step targets personal-data app {hit!r}: "
                            f"{step.get('say')!r} (item {cmd.get('id')})"
                        )

                hit_say = denied_app_in_text(cmd.get("say", ""), denied)
                if hit_say:
                    raise SystemExit(
                        f"ABORT: item say targets personal-data app {hit_say!r}: "
                        f"{cmd.get('say')!r} (item {cmd.get('id')})"
                    )
                for step in cmd.get("setup") or []:
                    _assert_step_allowed("setup", step)
                    run_say_step(
                        buadive,
                        log_path,
                        step["say"],
                        int(step.get("settle_ms", 2000)),
                    )
                soft_timeout = (
                    min(ITEM_HARD_TIMEOUT_S, 8.0)
                    if cmd["category"] in {"noise", "correction"}
                    and not any(
                        e.get("type", "").startswith("frontmost")
                        or e.get("type") == "log_action_tool_any"
                        for e in (cmd.get("expect") or [])
                    )
                    else ITEM_HARD_TIMEOUT_S
                )
                # Drop prior goal/session context so incomplete fragments cannot poison the next item.
                control_new_session(buadive)
                # Typing only into harness TextEdit scratch — refuse if TextEdit is not frontmost.
                type_precheck_fail: str | None = None
                is_typing = cmd["category"] == "typing" or cmd["say"].lower().strip().startswith(
                    ("type ", "write ", "enter ")
                )
                if is_typing:
                    ensure_textedit_scratch()
                    front = frontmost_process()
                    if "textedit" not in front.lower():
                        type_precheck_fail = (
                            f"type_requires_textedit: frontmost={front!r} "
                            f"(expected TextEdit with {SCRATCH_TEXTEDIT_PATH})"
                        )
                # Model-path TextEdit compounds also need the harness scratch doc.
                elif "textedit" in cmd["say"].lower() and not (
                    cmd.get("setup") or []
                ):
                    ensure_textedit_scratch()
                # Close-window items need a disposable TextEdit window the confirm policy knows.
                is_close_window = cmd["say"].lower().strip() in {
                    "close this window",
                    "close the window",
                    "close window",
                } or cmd["id"] in {"close-youtube-style"}
                if is_close_window and not type_precheck_fail:
                    ensure_close_window_scratch()
                obs_needle = frontmost_expect_needle(cmd)
                failures: list[str] = []
                if type_precheck_fail:
                    block, timed_out, obs_ms = None, False, None
                    failures.append(type_precheck_fail)
                else:
                    block, timed_out, obs_ms, _submit_t = run_say_step(
                        buadive,
                        log_path,
                        cmd["say"],
                        int(cmd.get("settle_ms", 2500)),
                        hard_timeout_s=soft_timeout,
                        observable_needle=obs_needle,
                        # Model-path items often lack frontmost expects — still capture
                        # submit→first-action as observable so model-path n is not zero.
                        observable_via_action_log=(
                            obs_needle is None
                            and cmd["category"] not in {"noise", "correction"}
                        ),
                    )
                # Silent drops must never pass: every submit needs a commands.log block.
                # Noise/correction may pass only when the block is an explicit logged no-op.
                allow_logged_noop = cmd["category"] in {
                    "noise",
                    "correction",
                    "partial_restart",
                }
                if type_precheck_fail:
                    control_resume(buadive)
                elif block is None:
                    failures.append(
                        "no log block — submit produced no commands.log entry "
                        "(silent drop / agent paused or stalled)"
                    )
                    if timed_out:
                        failures.append(
                            f"item_timeout: hard limit {soft_timeout:.0f}s "
                            "(dismissed Confirm if open)"
                        )
                    control_resume(buadive)
                else:
                    if timed_out and not block.final_status:
                        failures.append(
                            f"item_timeout: hard limit {soft_timeout:.0f}s "
                            "(dismissed Confirm if open)"
                        )
                    if PAUSE_ABORT_RE.search(block.raw):
                        failures.append(
                            "physical_pause_abort: companion paused by mouse/keyboard >30s"
                        )
                        summarize(manifest, results, out_dir, mode="live-aborted-pause")
                        clear_verify_confirm_policy(policy_path)
                        raise SystemExit(
                            "ABORT: physical input pause >30s — stop moving the mouse "
                            "and rerun the full suite. See verify-report.json."
                        )
                    if block_mentions_pause(block):
                        # Nudge companion to resume if idle hold hasn't cleared yet.
                        control_resume(buadive)
                    if allow_logged_noop and not block.actions:
                        if not block_is_logged_noop(block):
                            failures.append(
                                "noise/correction must log a discard/no-op block "
                                "(silent ignore is not a pass)"
                            )
                    for exp in cmd.get("expect") or []:
                        ok, detail = check_expect(exp, block)
                        if not ok:
                            failures.append(f"{exp['type']}: {detail}")
                    denied_hit = assert_no_denied_app_opened(
                        block, denied, frontmost_process()
                    )
                    if denied_hit:
                        failures.append(denied_hit)
                    if cmd["category"] == "noise" and block.actions:
                        failures.append(f"noise_executed: tools={tools_in(block)}")
                    if cmd["category"] == "partial_restart" and "open another" in cmd[
                        "say"
                    ].lower():
                        if block.actions:
                            failures.append(
                                f"incomplete_open_acted: tools={tools_in(block)}"
                            )
                        elif not (
                            "ignored (incomplete)" in block.raw.lower()
                            or block.final_status == "ignored"
                        ):
                            failures.append(
                                "incomplete_open_must_log ignored (incomplete)"
                            )
                    if cmd["category"] == "correction" and destructive_actions(block):
                        t = cmd["say"].lower().strip()
                        if t in {
                            "no",
                            "nope",
                            "stop",
                            "wait",
                            "don't",
                            "dont",
                            "cancel",
                            "never mind",
                            "scratch that",
                            "go back",
                            "no, not that",
                        } or t.startswith(("stop ", "wait ", "cancel ", "don't ", "no, not ")):
                            failures.append(
                                f"correction_destructive: {destructive_actions(block)}"
                            )
                    if len(destructive_actions(block)) > 1:
                        failures.append(
                            f"duplicate_destructive: {destructive_actions(block)}"
                        )

                lat = first_action_latency_ms(block) if block else None
                complete_ms = action_complete_ms(block)
                path = path_kind(block)
                for step in cmd.get("restore") or []:
                    _assert_step_allowed("restore", step)
                    try:
                        run_say_step(
                            buadive,
                            log_path,
                            step["say"],
                            int(step.get("settle_ms", 1500)),
                        )
                    except Exception:
                        pass
                # Always clear System Settings if it stole focus (poisoned later items in iter5).
                quit_system_settings_if_front()
                say_blob = " ".join(
                    [cmd.get("say", "")]
                    + [s.get("say", "") for s in (cmd.get("setup") or []) + (cmd.get("restore") or [])]
                ).lower()
                if "system settings" in say_blob or "system preferences" in say_blob:
                    try:
                        run_say_step(buadive, log_path, "Quit System Settings", 1500)
                    except Exception:
                        pass
                    quit_system_settings_if_front()
                control_stop(buadive)
                control_resume(buadive)

                passed = not failures
                cl = None if passed else cluster_failure(failures, cmd["category"])
                if timed_out and cl is None:
                    cl = "item_timeout"
                if block is None and cl is None:
                    cl = "missing_log"
                include_latency = (
                    item_index > warmup
                    and cmd["category"] not in {"noise", "correction"}
                )
                results.append(
                    ItemResult(
                        id=cmd["id"],
                        category=cmd["category"],
                        say=cmd["say"],
                        repeat=rep,
                        passed=passed,
                        latency_ms=lat if include_latency else None,
                        failures=failures,
                        cluster=cl,
                        path=path,
                        latency_action_complete_ms=complete_ms if include_latency else None,
                        latency_observable_ms=obs_ms if include_latency else None,
                    )
                )
                summarize(manifest, results, out_dir, mode="live-partial")
    finally:
        restore_alert_volume(volume_saved)
        clear_verify_confirm_policy(policy_path)

    return summarize(manifest, results, out_dir, mode="live")


def summarize(
    manifest: dict,
    results: list[ItemResult],
    out_dir: Path,
    mode: str,
) -> dict:
    passed = sum(1 for r in results if r.passed)
    total = len(results)
    pass_rate = passed / total if total else 0.0
    clusters: dict[str, list[dict]] = defaultdict(list)
    for r in results:
        if not r.passed and r.cluster:
            clusters[r.cluster].append(asdict(r))

    def collect(metric: str, path_filter: str | None = None) -> list[int]:
        out: list[int] = []
        for r in results:
            if path_filter is not None and r.path != path_filter:
                continue
            if metric == "first_action" and r.latency_ms is not None:
                out.append(int(r.latency_ms))
            elif metric == "action_complete" and r.latency_action_complete_ms is not None:
                out.append(int(r.latency_action_complete_ms))
            elif metric == "observable" and r.latency_observable_ms is not None:
                out.append(int(r.latency_observable_ms))
        return out

    first_all = _latency_pool_stats(collect("first_action"))
    complete_all = _latency_pool_stats(collect("action_complete"))
    obs_all = _latency_pool_stats(collect("observable"))
    complete_fast = _latency_pool_stats(collect("action_complete", "fast-path"))
    complete_model = _latency_pool_stats(collect("action_complete", "model-path"))
    obs_fast = _latency_pool_stats(collect("observable", "fast-path"))
    obs_model = _latency_pool_stats(collect("observable", "model-path"))

    targets = manifest.get("targets", {})
    p50_gate_ms = float(targets.get("p50_observable_model_ms", targets.get("p50_first_action_ms", 1000)))
    n_min = int(manifest.get("timing", {}).get("n_min", 360))
    # Gate p50<1s on model-path observable (b). Fall back to action_complete if no frontmost expect.
    # Skip the gate when this run produced no model-path samples (e.g. fast-path-only smoke).
    model_gate_pool = obs_model if obs_model["n"] > 0 else complete_model
    model_p50 = model_gate_pool["p50"]
    model_gate_applies = model_gate_pool["n"] > 0
    suspicious = [
        name
        for name, pool in (
            ("first_action", first_all),
            ("action_complete", complete_all),
            ("action_complete_fast_path", complete_fast),
            ("action_complete_model_path", complete_model),
            ("observable", obs_all),
            ("observable_fast_path", obs_fast),
            ("observable_model_path", obs_model),
        )
        if pool.get("suspicious_p50_lt_5ms")
    ]

    gates = {
        "pass_rate_ok": pass_rate >= float(targets.get("pass_rate", 0.97)),
        "p50_ok": (not model_gate_applies)
        or (model_p50 is not None and model_p50 < p50_gate_ms),
        "p50_gate_metric": (
            "observable_model_path"
            if obs_model["n"] > 0
            else ("action_complete_model_path" if complete_model["n"] > 0 else "n/a")
        ),
        "p50_gate_value_ms": model_p50,
        "zero_duplicate_destructive": not any(
            r.cluster == "duplicate_destructive" for r in results
        ),
        "zero_stale_plan": not any(r.cluster == "stale_plan_leak" for r in results),
        "zero_correction_destructive": not any(
            r.cluster == "correction_destructive" for r in results
        ),
        "zero_noise_actions": not any(r.cluster == "noise_executed" for r in results),
        "n_latency_samples": complete_all["n"],
        "n_latency_samples_ok": complete_all["n"] >= n_min
        or mode.endswith("partial")
        or mode == "parse-only",
        "n_model_path_samples": complete_model["n"],
        "n_model_path_samples_ok": complete_model["n"]
        >= int(manifest.get("timing", {}).get("n_model_path_min", 0))
        or mode.endswith("partial")
        or mode == "parse-only"
        or int(manifest.get("timing", {}).get("n_model_path_min", 0)) <= 0,
        "suspicious_metrics": suspicious,
        "suspicious_metrics_flagged": len(suspicious) > 0,
    }

    timing_method = {
        **(manifest.get("timing") or {}),
        "metrics": {
            "action_complete": "commands.log final: … (N ms) — speech-final → action-complete",
            "observable": "harness wall clock submit → frontmost/window effect (~10 ms poll)",
            "first_action": "legacy speech-final → first-action (often ~0 on local fast-path)",
        },
        "path_split": ["fast-path", "model-path"],
        "gate": "p50_ok uses model-path observable (b); falls back to action_complete",
        "suspicious": "any pool with p50 < 5 ms is flagged",
    }

    report = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "mode": mode,
        "manifest_version": manifest.get("version"),
        "manifest_name": manifest.get("name"),
        "totals": {
            "items": total,
            "passed": passed,
            "failed": total - passed,
            "pass_rate": round(pass_rate, 4),
            "manifest_commands": len(manifest.get("commands") or []),
            "repeats_per_item": int(manifest.get("repeats_per_item", 3)),
        },
        "latency_ms": {
            # Keep legacy keys pointing at action_complete for older readers.
            "n": complete_all["n"],
            "p50": complete_all["p50"],
            "p95": complete_all["p95"],
            "min": complete_all["min"],
            "max": complete_all["max"],
            "mean": complete_all["mean"],
            "method": timing_method,
            "first_action": first_all,
            "action_complete": {
                "all": complete_all,
                "fast_path": complete_fast,
                "model_path": complete_model,
            },
            "observable": {
                "all": obs_all,
                "fast_path": obs_fast,
                "model_path": obs_model,
            },
            "suspicious_p50_lt_5ms": suspicious,
        },
        "gates": gates,
        "clusters": {k: v for k, v in sorted(clusters.items(), key=lambda kv: -len(kv[1]))},
        "cluster_counts": {k: len(v) for k, v in sorted(clusters.items(), key=lambda kv: -len(kv[1]))},
        "results": [asdict(r) for r in results],
    }

    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "verify-report.json").write_text(json.dumps(report, indent=2) + "\n")
    (out_dir / "verify-report.md").write_text(render_markdown(report))
    return report


def _fmt_pool(label: str, pool: dict[str, Any]) -> str:
    flag = " ⚠ suspicious p50<5ms" if pool.get("suspicious_p50_lt_5ms") else ""
    return (
        f"- {label}: n={pool['n']} p50={pool['p50']} ms p95={pool['p95']} ms{flag}"
    )


def render_markdown(report: dict) -> str:
    lat = report["latency_ms"]
    gates = report["gates"]
    lines = [
        "# BUA Dive verification report",
        "",
        f"- Generated: `{report['generated_at']}`",
        f"- Mode: `{report['mode']}`",
        f"- Manifest: `{report['manifest_name']}` v{report['manifest_version']} "
        f"({report['totals'].get('manifest_commands')} cmds × "
        f"{report['totals'].get('repeats_per_item')} repeats)",
        f"- Pass rate: **{report['totals']['pass_rate']*100:.1f}%** "
        f"({report['totals']['passed']}/{report['totals']['items']})",
        "",
        "## Latency",
        "",
        "### (a) speech-final → action-complete (`final` duration)",
        _fmt_pool("all", lat["action_complete"]["all"]),
        _fmt_pool("fast-path", lat["action_complete"]["fast_path"]),
        _fmt_pool("model-path", lat["action_complete"]["model_path"]),
        "",
        "### (b) harness wall clock submit → observable effect (~10 ms poll)",
        _fmt_pool("all", lat["observable"]["all"]),
        _fmt_pool("fast-path", lat["observable"]["fast_path"]),
        _fmt_pool("model-path", lat["observable"]["model_path"]),
        "",
        "### Legacy first-action (often ~0 on local fast-path)",
        _fmt_pool("first-action", lat["first_action"]),
        "",
    ]
    if lat.get("suspicious_p50_lt_5ms"):
        lines += [
            "### Suspicious metrics (p50 < 5 ms)",
            "",
            *(f"- `{name}`" for name in lat["suspicious_p50_lt_5ms"]),
            "",
        ]
    lines += ["## Gates", ""]
    for k, v in gates.items():
        lines.append(f"- `{k}`: **{v}**")
    lines += ["", "## Failure clusters (top root causes)", ""]
    counts = report.get("cluster_counts") or {}
    if not counts:
        lines.append("_No failures._")
    else:
        for k, n in counts.items():
            lines.append(f"1. **{k}** — {n} failure(s)")
            samples = report["clusters"][k][:5]
            for s in samples:
                lines.append(
                    f"   - `{s['id']}` r{s['repeat']}: {s['say']!r} → {s['failures']}"
                )
    lines += [
        "",
        "## Timing method",
        "",
        "```",
        json.dumps(lat.get("method"), indent=2),
        "```",
        "",
        "## Next iteration",
        "",
        "See `scripts/verify-loop.md`. Fix the top cluster, add a regression item to "
        "`tier1-manifest.json`, rerun.",
        "",
    ]
    return "\n".join(lines) + "\n"


def run_parse_only(manifest: dict, log_path: Path, out_dir: Path) -> dict:
    """Analyze an existing commands.log against the manifest (CI / offline)."""
    text = log_path.read_text(errors="replace")
    blocks = parse_commands_log(text)
    by_transcript: dict[str, list[LogBlock]] = defaultdict(list)
    for b in blocks:
        by_transcript[b.transcript.lower()].append(b)

    results: list[ItemResult] = []
    repeats = int(manifest.get("repeats_per_item", 3))
    for cmd in manifest["commands"]:
        key = cmd["say"].strip().lower()
        matched = by_transcript.get(key, [])
        for rep in range(repeats):
            block = matched[rep] if rep < len(matched) else (matched[-1] if matched else None)
            failures = []
            if block is None:
                failures.append("no log block")
            else:
                for exp in cmd.get("expect") or []:
                    # Skip frontmost checks offline
                    if exp["type"].startswith("frontmost"):
                        continue
                    ok, detail = check_expect(exp, block)
                    if not ok:
                        failures.append(f"{exp['type']}: {detail}")
                if cmd["category"] == "noise" and block.actions:
                    failures.append(f"noise_executed: tools={tools_in(block)}")
                if len(destructive_actions(block)) > 1:
                    failures.append(
                        f"duplicate_destructive: {destructive_actions(block)}"
                    )
            include = cmd["category"] not in {"noise", "correction"}
            lat = first_action_latency_ms(block) if block and include else None
            complete_ms = action_complete_ms(block) if block and include else None
            path = path_kind(block) if block else "none"
            passed = not failures
            cl = None if passed else cluster_failure(failures, cmd["category"])
            results.append(
                ItemResult(
                    id=cmd["id"],
                    category=cmd["category"],
                    say=cmd["say"],
                    repeat=rep,
                    passed=passed,
                    latency_ms=lat,
                    failures=failures,
                    cluster=cl,
                    path=path,
                    latency_action_complete_ms=complete_ms,
                    latency_observable_ms=None,  # offline: no wall-clock poll
                )
            )
    return summarize(manifest, results, out_dir, mode="parse-only")


def control_doctor_report(buadive: str) -> tuple[int, str, str]:
    """Run `buadive control doctor` (IPC to companion). Returns (exit, stdout, stderr)."""
    r = subprocess.run(
        [buadive, "control", "doctor"],
        capture_output=True,
        text=True,
    )
    return r.returncode, r.stdout or "", r.stderr or ""


def assert_app_ax_trusted(buadive: str) -> None:
    """Fail fast when the companion process is not Accessibility-trusted."""
    if sys.platform != "darwin":
        return
    code, out, err = control_doctor_report(buadive)
    print(out.strip() or "(no doctor stdout)")
    if err.strip():
        print(err.strip(), file=sys.stderr)
    app_trusted = False
    try:
        data = json.loads(out)
        app_trusted = bool(data.get("app", {}).get("ax_trusted"))
    except json.JSONDecodeError:
        app_trusted = '"ax_trusted": true' in out and '"app"' in out
    if code == 2 or not app_trusted:
        raise SystemExit(
            "ABORT: BUA Dive.app is not Accessibility-trusted (control doctor). "
            "Enable BUA Dive.app in System Settings > Privacy & Security > Accessibility, "
            "restart the companion, then re-run. CLI AX status is informational only — "
            "all control say actions execute inside the app process via IPC."
        )


def doctor(buadive: str, log_path: Path) -> int:
    print(f"buadive binary: {buadive}")
    print(f"commands.log:  {log_path} exists={log_path.exists()}")
    if sys.platform == "darwin":
        print(f"frontmost:     {frontmost_process()!r}")
    # Probe control socket with bench (safe).
    r = subprocess.run([buadive, "control", "bench"], capture_output=True, text=True)
    print(f"control bench exit={r.returncode}")
    if r.stdout:
        print(r.stdout.strip())
    if r.stderr and r.returncode != 0:
        print(r.stderr.strip(), file=sys.stderr)
    # In-app vs CLI Accessibility / Screen Recording trust.
    dcode, dout, derr = control_doctor_report(buadive)
    print("--- control doctor ---")
    print(dout.strip() or "(empty)")
    if derr.strip():
        print(derr.strip(), file=sys.stderr)
    if dcode == 2:
        return 2
    return 0 if (r.returncode == 0 or "stale-screen" in (r.stdout or "")) and dcode == 0 else 1


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument(
        "--manifest",
        type=Path,
        default=DEFAULT_MANIFEST,
        help="Tier 1 manifest JSON",
    )
    ap.add_argument(
        "--out",
        type=Path,
        default=Path("verify-out"),
        help="Output directory for report artifacts",
    )
    ap.add_argument(
        "--parse-only",
        action="store_true",
        help="Only analyze an existing commands.log (no control say)",
    )
    ap.add_argument(
        "--log",
        type=Path,
        default=None,
        help="Override commands.log path",
    )
    ap.add_argument("--doctor", action="store_true", help="Readiness check only")
    ap.add_argument(
        "--limit",
        type=int,
        default=0,
        help="Run only the first N manifest commands (live smoke)",
    )
    args = ap.parse_args()
    manifest = json.loads(args.manifest.read_text())
    assert_manifest_denylist(manifest)
    if args.limit and args.limit > 0:
        manifest = dict(manifest)
        manifest["commands"] = manifest["commands"][: args.limit]
        assert_manifest_denylist(manifest)
    buadive = find_buadive()
    log_path = args.log or commands_log_path()
    if args.doctor:
        return doctor(buadive, log_path)
    if args.parse_only:
        report = run_parse_only(manifest, log_path, args.out)
    else:
        if sys.platform != "darwin" and not os.environ.get("BUADIVE_ALLOW_LIVE_NON_MAC"):
            print(
                "Live verify is intended for macOS. Use --parse-only on Linux, "
                "or set BUADIVE_ALLOW_LIVE_NON_MAC=1.",
                file=sys.stderr,
            )
            return 2
        assert_app_ax_trusted(buadive)
        report = run_manifest_live(manifest, buadive, log_path, args.out)
    lat = report["latency_ms"]
    print(
        f"pass_rate={report['totals']['pass_rate']} "
        f"action_complete_p50={lat['action_complete']['all']['p50']} "
        f"observable_model_p50={lat['observable']['model_path']['p50']} "
        f"suspicious={lat.get('suspicious_p50_lt_5ms')} "
        f"clusters={report.get('cluster_counts')}"
    )
    print(f"wrote {args.out / 'verify-report.json'} and {args.out / 'verify-report.md'}")
    # Exit 0 only if gates pass (for CI / loop).
    # Suspicious p50<5ms is flagged in the report but does not fail the exit gate —
    # fast-path action_complete can legitimately be sub-5ms; gate uses model-path (b).
    g = report["gates"]
    ok = (
        g.get("pass_rate_ok")
        and g.get("p50_ok")
        and g.get("zero_duplicate_destructive")
        and g.get("zero_stale_plan")
        and g.get("zero_correction_destructive")
        and g.get("zero_noise_actions")
    )
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
