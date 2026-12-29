# BUA Dive iterative verify loop

Goal: Tier 1 pass rate ≥ **97%**, with **zero** duplicate / stale / correction /
noise destructive actions, and model-path observable-effect **p50 &lt; 1 s**, or stop
after **5** iterations with a written leftover list.

You (human) run Mac; the agent fixes code from your report. Cloud agents cannot
drive macOS Accessibility / GUI.

## Prerequisites (Mac mini)

1. Build or install a companion that includes `buadive control say`
   (same branch as this PR).
2. Grant Accessibility + Screen Recording to **BUA Dive**.
3. Start the companion GUI once and leave it running
   (`open -a "BUA Dive"` or the packaged app).
4. Prefer a warm xAI session (`grok-4.20-non-reasoning`) so first samples are not
   cold-start dominated; the harness still drops the first 3 items from latency.
5. **Do not touch the mouse/keyboard** during a full run — physical motion pauses
   the agent; the harness aborts if pause lasts &gt;30 s. Use `buadive control resume`
   if you bumped the desk and the companion looks stuck.

## One-liner (copy/paste)

From the repo root on the Mac (companion already running; rebuild/restart after
agent pushes). The harness writes `verify-confirm-policy` so Confirm auto-allows
only Calculator/TextEdit/Preview/… — never Notes/Mail/personal-data apps (harness
`denied_apps` fail-fast), never a global Bypass. Typing uses `/tmp` TextEdit
scratch only. Ignored noise/correction must log `final: ignored (noise|…)`.
Alert volume muted for the run; System Settings quit after Settings items.
Harness runs `buadive control doctor` first and aborts if the companion process
is not Accessibility-trusted (CLI trust is informational — actions are IPC-only).
Between items it sends `buadive control new-session` so incomplete fragments cannot
poison the next goal. In verify mode the companion hard-blocks personal-data apps
(Notes/Mail/…) for every tool; the harness also fails if any denylisted app is
opened or left frontmost. Per-item hard timeout defaults to 20s and still emits an
incremental `verify-report.json`.

Always package with a stable `BUADIVE_SIGN_IDENTITY` — ad-hoc signing resets
Accessibility / Screen Recording TCC on every reinstall.

```bash
./scripts/verify-mac.sh --out ~/Desktop/buadive-verify-$(date +%Y%m%d-%H%M%S)
```

Full suite: **≥120 commands × 3 repeats ≥ 360 samples** (Tier 1 manifest;
currently 140 × 3 = 420). Expect ~5+ minutes depending on settle times and
provider latency.

Quick smoke before a full run:

```bash
./scripts/verify-mac.sh --limit 10 --out ~/Desktop/buadive-verify-smoke
```

Doctor (control socket + binary):

```bash
./scripts/verify-mac.sh --doctor
```

## Artifacts to send back

Attach or paste:

- `verify-report.json` (required — clustered failures + gates + latencies)
- `verify-report.md` (optional human summary)

Do **not** need the full `commands.log` unless the report says `missing_log`.

## Loop (max 5 iterations)

```
run on Mac → send report → agent clusters by root cause
  → fix top cluster + add regression item to tier1-manifest.json
  → push → you rebuild/rerun → …
```

Stop when **all** of these hold:

| Gate | Target |
| --- | --- |
| `pass_rate` | ≥ 0.97 |
| `p50` model-path observable (b) | &lt; 1000 ms |
| `zero_duplicate_destructive` | true |
| `zero_stale_plan` | true |
| `zero_correction_destructive` | true |
| `zero_noise_actions` | true |

Or after iteration 5: write `scripts/verify/leftovers-iter5.md` listing remaining
clusters, suspected root causes, and deferred Tier 2 work.

## Failure cluster IDs (harness)

| Cluster | Meaning |
| --- | --- |
| `noise_executed` | Filler / foreign / cough produced tools |
| `correction_destructive` | Pure cancel/no still quit/closed |
| `duplicate_destructive` | Two+ close/quit chords in one utterance |
| `stale_plan_leak` | Destructive action without close/quit intent |
| `wrong_frontmost` | Expected app not frontmost |
| `missing_expected_action` | Expected tool never logged |
| `missing_log` | `control say` did not produce a commands.log block |
| `other` | Unclassified |

## Timing method

Documented in the manifest (`timing`) and echoed in every report:

- **(a) action_complete**: commands.log `final: … (N ms)` — speech-final → action-complete
- **(b) observable**: harness wall clock submit → frontmost/window effect (~10 ms poll)
- Path split: local **fast-path** vs **model-path**; gate `p50_ok` uses model-path **(b)**
  (falls back to action_complete when no frontmost expect)
- Suspicious: any pool with p50 &lt; 5 ms is flagged (fast-path first-action often ~0)
- Warmup: first 3 items excluded from p50/p95
- Excluded: noise/correction; setup/restore says

## Related

- Tier 1 manifest: `scripts/verify/tier1-manifest.json`
- Tier 2 (Cua / macOSWorld subset): `scripts/verify/tier2-real-world.md`
- Tier 3 (Arena / OmniInteract, docs only): `scripts/verify/tier3-realtime.md`
- Skill: `.cursor/skills/verify-buadive/SKILL.md`
