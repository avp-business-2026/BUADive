# Tier 1 smoke suite

120+ short voice-style commands × 3 repeats (≥360 samples) across open/switch/close,
tabs, typing, search, corrections/cancel, noise/foreign-language, partial restarts,
ambiguous open-music, multi-window close.

## Sub-features

- Versioned JSON manifest with per-item `expect` pass checks
- Latency: action_complete + observable-effect, split fast-path vs model-path
- Gate bundle (≥97% pass, model-path observable p50 &lt;1 s, zero duplicate/stale/correction/noise)

## How to get to it (user POV)

Same as launching the companion, then running the verify script from the repo.

## Driving it with the harness

```bash
./scripts/verify-mac.sh --out ~/Desktop/buadive-verify-$(date +%Y%m%d-%H%M%S)
```

Observable end state: `verify-report.json` with `gates.pass_rate_ok` and
`gates.p50_ok` true, `cluster_counts` empty.

## Gotchas

- Full suite takes several minutes (settle_ms per item).
- First 3 items excluded from latency stats (warmup).
- Noise/correction items excluded from latency pools.
- Fast-path first-action can be ~0 ms; report flags p50&lt;5 ms as suspicious.
