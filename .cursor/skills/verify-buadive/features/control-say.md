# Voice-final injection (`buadive control say`)

Injects a spoken-style final transcript into the running companion without the mic,
through the same `SteerEvent::voice_final` → utterance gate → harness path as real speech.

## Sub-features

- Datagram protocol `say\n` + UTF-8 body (max 8 KiB) on the control socket
- App-command fast path when `app_command::parse` matches
- `commands.log` block with `timing: speech-final` / `timing: first-action`

## How to get to it (user POV)

1. Launch BUA Dive companion.
2. From Terminal: `buadive control say "Open Calculator"`.
3. Watch the notch / desktop act; inspect commands.log.

## Driving it with the harness

```bash
./scripts/verify-mac.sh --doctor
buadive control say "Open Calculator"
# or full suite
./scripts/verify-mac.sh --limit 5
```

Observable end state: a new `========` block in commands.log whose `transcript:`
matches the say text; for open-app goals, frontmost process contains the app name.

## Gotchas

- Companion must already be running or `control say` fails with "Start the BUA Dive companion first".
- Punctuation / casing in transcript matching is lowercased for offline parse-only.
- Live frontmost checks require macOS `osascript`.
