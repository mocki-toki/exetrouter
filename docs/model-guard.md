# Model guard

Existing and new tokens inherit the server setting, **off by default**. In the
Tokens tab of `exr` or the OpenCode Rune dashboard, choose **Model guard →
Default / On / Off**. Default clears the override. Use matching server, CLI and
plugin builds. Alternatively:

```sh
exr token model-guard TOKEN_ID on
exr token show TOKEN_ID
exr token model-guard TOKEN_ID off
exr token model-guard TOKEN_ID inherit
```

Rotation copies the override. The server checks policy
on each request, including the next frame of an open WebSocket. Enabling this
costs upstream quota, including billable usage on Platform. A cold request
waits for verification; allow time for three model calls. No idle probes run.

## Server configuration

Set `model_guard.default` to `true` in the saved configuration to enable verification
for inheriting tokens. `exrd serve --model-guard-default true|false` overrides
the saved default. Standalone defaults to off. Explicit token overrides take
precedence in both modes. `exr token show TOKEN_ID --json` reports the override
as `model_guard` (`true`, `false` or `null` for inherit).

Omit `model_guard.models` to keep the built-in mappings shown below. Providing
the map replaces them; an empty map blocks all guarded models. Each key is
both the requested model ID and its expected
[Dubias](https://github.com/Ikaleio/dubias) fingerprint ID. List other exact
reference IDs under `downgrades`. Restart the
server after changing the map. Standalone uses the defaults.

```json
{
  "model_guard": {
    "default": false,
    "models": {
      "gpt-6.3-astra": {
        "downgrades": ["gpt-5.6-luna", "gpt-6-luna"]
      }
    }
  }
}
```

Only mapped text generation routes (Responses including compaction, and Chat)
can pass verification. Unmapped models, auxiliary calls using such models,
embeddings, native images, search and MCP are blocked for guarded tokens.
Model discovery remains available. Test each new mapping against independent
samples before relying on it.

## Offline data

Nix and Docker package the pinned data. For native installations, stage both
files under `/usr/local/share/exetrouter/dubias` or set `EXR_DUBIAS_DIR` on the
process serving inference. Use a directory writable only by the operator.
Download at installation time, never from a request handler:

```sh
base=https://raw.githubusercontent.com/Ikaleio/dubias/fec1f13a4a747eddbe6b787dd07d4d70a6eb5c08/data
curl -fSLO "$base/unified_bank.json"
curl -fSLO "$base/shared_detector.bin"
sha256sum -c <<'EOF'
1968cc40427d4f6b437c7630975fe60e58eb010bd53ae15e325bf34eaaae7899  unified_bank.json
3910a6041914fdcee18b55bbd7e210a1d59164087365d81e934023549a8b0a82  shared_detector.bin
EOF
```

The server checks both hashes and loads the detector once, lazily. Missing or
corrupt data fails closed; restart after repair. No customer input, credentials
or inference outputs are sent to Dubias. Only synthetic challenges are sent
to the selected upstream resource. Usage events have `api_surface=model_guard`
and are attributed to the token that initiated the shared check.

## Enforcement

The router uses three independent challenges on the selected account and
resource, without user context, tools, continuation or replay state. Concurrent
checks share results for the same resource, credential generation, model,
service tier, effort and Lite setting. Recheck on route changes or after five
minutes or 25 verified admissions, whichever comes first. Negative results
last five minutes, inconclusive results 30 seconds. SQLite preserves verdicts,
usage counts and expiry across restarts. Only in-flight coordination and live
stream cancellation are process local. A credential generation or model rule
change makes the previous observation ineligible. Expiry triggers no idle work.

A fresh confirmed downgrade terminates the requesting session without retry.
New guarded requests skip known downgraded routes for that profile. An eligible
alternative must pass its own verification. If no safe route is available or
the conversation is pinned, refuse the request without terminating a second
session based on the cached verdict. Account health and unguarded traffic
are unaffected by the classification.
If a successful Codex HTTP response loses a previously observed
`x-codex-safety-buffering-enabled: true` header, expire that positive result
for the next check. This hint alone never verifies or terminates a session.

Dubias confidence is relative to the reference bank. It does not prove which
model served an individual request. Upstream changes between checks can go
undetected and already delivered output cannot be recalled.

- Require three valid replies, reference calibration and at least 95% for the
  expected model. Errors, partial rankings and ambiguous results refuse the
  request without terminating the session (`model_verification_failed`).
- A configured downgrade at 99% or higher terminates the requesting session
  (`model_fallback_detected`). No automatic account retry. Future guarded turns
  return `session_terminated` even after restart, rotation or model changes.
- Refusals use HTTP 403, `retryable:false`, or an error frame and WS close
  1008. Interrupted Responses SSE streams receive `response.failed`.

Send a unique, stable `x-exetrouter-session` per conversation. The OpenCode
plugin sends the SHA-256 digest of the actual session ID, matching the `chat`
field used for checkpoint replay. It stays stable through model switches,
compaction and restart. A fork gets its own digest.

This distinction matters even when cache keys look like session IDs. In
OpenCode 2.5.1, `session.fork` shares the parent's `prompt_cache_key`,
`x-session-id` and `x-session-affinity`. Using these for enforcement would
terminate the parent and its forks together. The dedicated header lets them
share cache affinity while keeping termination independent.

Without the header, the server uses thread, session or explicit prompt cache
hints, in that order.
Do not share hints between conversations. A socket retains its binding across
incremental frames. Missing identity returns `model_guard_session_required`.
Identities are client supplied: a new ID starts a new session. The database
stores a keyed digest of the user and conversation ID, a machine-readable
reason (`model_fallback_detected`) and the termination time. The first reason
and timestamp are retained. All guarded tokens of that user share the denial,
including rotated credentials. Turning verification off bypasses enforcement
without deleting the record. Other conversations and users are independent.

## Schema 23 and rollback

Stop writers, take and verify a private snapshot with the old binary and
retain the original binaries, keys and configuration. Upgrade all writers
together. Migration 023 adds nullable `access_tokens.model_guard` and the
`terminated_sessions` and `model_guard_observations` tables. Existing tokens
inherit the server setting. Verify
`PRAGMA user_version` (23), integrity and foreign keys before reopening traffic.
For rollback before accepting writes, restore the verified pre-upgrade snapshot
and matching binaries and configuration. After new writes, do not restore a
stale snapshot: stop writers and review a schema downgrade offline. Back up
schema 23 and record the token overrides before dropping the `model_guard`
column. Retain `terminated_sessions` for re-upgrade and discard temporary
`model_guard_observations` before downgrading. Verify integrity and foreign
keys before setting `user_version=22`. Remove the `model_guard` configuration.
Schema 22 cannot enforce guard policy; keep affected tokens out of service.
Reapply overrides on re-upgrade before reopening traffic.

## Optional offline integration test

With `EXR_DUBIAS_DIR` set as above, use public numeric samples only:

```sh
curl -fsSL https://raw.githubusercontent.com/Armancollab/gpt-6-3-astra-routing-evidence/021fe611c4aad43f4bff1b650a34abea82ee6a37/evidence/dec24-silent-audio-drop.json | jq '[.accounts[0,2].dubias_samples | map(.text)]' > target/samples.json
EXR_TEST_FINGERPRINTS=target/samples.json cargo test --locked --test responses model_guard_real_detector -- --ignored
```
