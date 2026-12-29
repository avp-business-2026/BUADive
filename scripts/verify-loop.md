# BUA Dive iterative verify loop

Goal: Tier 1 pass rate ≥ **97%**, with **zero** duplicate / stale / correction /
noise destructive actions, and speech-final→first-action **p50 &lt; 1 s**, or stop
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

## One-liner (copy/paste)

From the repo root on the Mac (companion already running; rebuild/restart after
agent pushes). The harness writes `verify-confirm-policy` so Confirm auto-allows
only Calculator/TextEdit/Notes/… — never a global Bypass. Per-item hard timeout
defaults to 20s and still emits an incremental `verify-report.json`.

```bash
./scripts/verify-mac.sh --out ~/Desktop/buadive-verify-$(date +%Y%m%d-%H%M%S)
```

Full suite: **136 commands × 3 repeats ≈ 408 samples** (Tier 1 manifest v1).
Expect ~5+ minutes depending on settle times and provider latency.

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
| `p50` speech-final→first-action | &lt; 1000 ms |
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

- Clock: `CommandLogEntry` Instant from speech-final (`timing: speech-final`)
- Metric: ms to `timing: first-action`
- Warmup: first 3 items excluded from p50/p95
- Excluded from latency pool: noise/correction with no first-action; runs with no action

## Related

- Tier 1 manifest: `scripts/verify/tier1-manifest.json`
- Tier 2 (Cua / macOSWorld subset): `scripts/verify/tier2-real-world.md`
- Tier 3 (Arena / OmniInteract, docs only): `scripts/verify/tier3-realtime.md`
- Skill: `.cursor/skills/verify-buadive/SKILL.md`
