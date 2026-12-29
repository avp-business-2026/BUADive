---
name: verify-buadive
description: >-
  Drive and prove BUA Dive companion behavior on macOS via `buadive control say`
  and the Tier 1 verify harness (commands.log timings + pass checks). Use when
  verifying voice→action latency, turn-taking, noise/correction gates, or when
  the user pastes a verify-report.json from the Mac mini loop.
---

# Verify BUA Dive

## Launch

1. Build/package from this branch (preserve `BUADIVE_SIGN_IDENTITY` on Mac).
2. Start the companion GUI and leave it running (`open -a "BUA Dive"`).
3. Accessibility + Screen Recording granted to BUA Dive.
4. Ready when `./scripts/verify-mac.sh --doctor` prints a successful control probe
   (or at least finds the binary + log path).

There is no long-lived “server” beyond the companion process. Do not start a
second companion against the same Application Support tree.

## Doctor

```bash
./scripts/verify-mac.sh --doctor
```

Checks: binary path, `commands.log` location, frontmost process (macOS),
`buadive control bench` (stale-screen microbench + socket ping).

## Drive

Primary harness: inject voice-finals (no mic) through the same utterance gate as
spoken finals:

```bash
# Full Tier 1 (~162 items × 3)
./scripts/verify-mac.sh --out ~/Desktop/buadive-verify-$(date +%Y%m%d-%H%M%S)

# Smoke
./scripts/verify-mac.sh --limit 10 --out ~/Desktop/buadive-verify-smoke

# Single utterance
buadive control say "Open Calculator"
```

Offline (Linux CI / fixture):

```bash
./scripts/verify-mac.sh --parse-only \
  --log scripts/verify/fixtures/sample-commands.txt \
  --manifest scripts/verify/tier1-manifest.json \
  --out /tmp/buadive-parse
```

Manifest: `scripts/verify/tier1-manifest.json` (versioned; each item has `expect`
pass checks). Loop: `scripts/verify-loop.md`.

## Evidence

| Artifact | Path |
| --- | --- |
| JSON report (gates, clusters, per-item) | `$OUT/verify-report.json` |
| Markdown summary | `$OUT/verify-report.md` |
| Raw timing/actions | `~/Library/Application Support/BUADive-Computer/logs/commands.log` |

Proof standards:

- Exercise `control say` → utterance gate → harness (not internal test hooks alone).
- Latency (a) action_complete = commands.log `final` duration; (b) observable =
  harness submit → frontmost/window (~10 ms poll). Gate p50 on model-path (b).
  Flag any pool with p50 &lt; 5 ms as suspicious (legacy first-action often ~0).
- Pass checks: frontmost process, tool presence/absence, no duplicate destructive,
  noise/correction produce no destructive tools.
- Never open personal-data apps (Notes, Mail, Messages, Photos, Reminders,
  Contacts, Calendar, FaceTime, Wallet/Passwords, Keychain). Manifest denylist
  aborts if any item/setup/restore targets them. Typing requires TextEdit
  frontmost on the harness `/tmp` scratch doc.
- Warmup: first 3 items excluded from p50/p95.

## Cleanup

- Do not kill the user's companion.
- Scratch under verify restore steps (`Quit …` says) is best-effort.
- Keep `$OUT/verify-report.*` — never delete evidence.

## Helpers

| Script | Role |
| --- | --- |
| `scripts/verify-mac.sh` | Entrypoint |
| `scripts/verify/verify_mac.py` | Runner + parser + clustering |
| `scripts/verify/tier1-manifest.json` | Tier 1 commands |
| `scripts/verify/tier2-real-world.md` | Cua / macOSWorld subset plan |
| `scripts/verify/tier3-realtime.md` | Arena / OmniInteract (docs only) |

## Feature map

See `features/` for voice-final injection, Tier 1 smoke, and failure clustering.
