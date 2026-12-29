# Tier 3 — real-time axes (document only)

Optional later work. **No harness in this PR.** Track axes so Round 5+ can add
runners without re-researching the literature.

## Skydive-Arena

- Real-time control benchmark (clock does not pause): dynamic vision, A/V
  coordination, live collaboration, long-horizon memory, composite challenges.
- Scoring: up to 1000 points; programmatic state/time judges (not LLM-as-judge).
- Published reference (MiniSkydive paper, Dec 2026): proprietary Skydive **814.7**,
  MiniSkydive **453.0**, Baseline CUA **342.8**, Open-Skydive **226.8**.
- Relevance to BUA Dive: continuous listen + cancel/steer mid-task; not covered by
  Tier 1 smoke utterances.

## OmniInteract

- Streaming / full-duplex interaction quality (IA-QTF1 and nested interruption).
- Published: MiniSkydive Global IA-QTF1 **0.494** @ **865 ms** latency vs slower
  turn-based / omni baselines.
- Relevance: barge-in, correction while acting, noise under continuous ASR — overlaps
  Tier 1 correction/noise categories but needs timed interruption protocols.

## When to implement

Only after Tier 1 gates pass (≥97%, p50 &lt;1 s, zero duplicate/stale/correction/noise)
and Tier 2 local subset reports a stable success rate. Prefer adapters that reuse
`buadive control say` + synthetic timed interruptions rather than forking Arena VMs.

## Out of scope now

- Hosting Arena tasks or OmniInteract video corpora in-repo
- Claiming Skydive-Arena / OmniInteract scores without running those protocols
