# BUA Dive verification map

Maintained recipes for proving companion behavior. Prefer Tier 1 harness over ad-hoc
`control say` when measuring latency or gates.

## Baseline preconditions

- Companion GUI running with Accessibility + Screen Recording.
- Same build as the branch under test (`control say` present).
- Optional: warm xAI `grok-4.20-non-reasoning` for latency samples.

## Features

| Feature | File |
| --- | --- |
| Voice-final injection (`control say`) | [control-say.md](control-say.md) |
| Tier 1 smoke suite | [tier1-smoke.md](tier1-smoke.md) |
| Failure clustering / verify loop | [failure-clusters.md](failure-clusters.md) |
