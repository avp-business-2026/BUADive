# Failure clustering / verify loop

Harness emits `verify-report.json` with failures grouped by root-cause cluster so
each Mac iteration fixes the top cluster and adds a regression item to the manifest.

## Sub-features

- Clusters: `noise_executed`, `correction_destructive`, `duplicate_destructive`,
  `stale_plan_leak`, `wrong_frontmost`, `missing_expected_action`, `missing_log`, `other`
- Loop doc: `scripts/verify-loop.md` (max 5 iterations)

## How to get to it (user POV)

Run Tier 1; open `verify-report.md` → "Failure clusters".

## Driving it with the harness

```bash
./scripts/verify-mac.sh --out ~/Desktop/buadive-verify-1
# send verify-report.json to the agent → fix → rebuild → rerun
```

Observable end state: top `cluster_counts` key shrinks after a targeted fix; a new
manifest item covering the failure appears under `scripts/verify/tier1-manifest.json`.

## Gotchas

- Agents cannot drive macOS; human must paste reports each iteration.
- Stop at 5 iterations with a written leftover list even if gates fail.
