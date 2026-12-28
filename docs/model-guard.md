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
costs upstream quota, including billable usage on Platform. The account check runs in
the background. **Output can arrive before detection and cannot be recalled.**
Idle accounts never trigger probes. By default only guarded requests do.

## Server configuration

Set `model_guard.default` to `true` in the saved configuration to enable verification
for inheriting tokens. `exrd serve --model-guard-default true|false` overrides
the saved default. Standalone defaults to off. Explicit token overrides take
precedence in both modes. `exr token show TOKEN_ID --json` reports the override
as `model_guard` (`true`, `false` or `null` for inherit).

Set `model_guard.monitor_unguarded` to `true` to let all inference requests
for models listed in `model_guard.models` trigger background account checks
and recovery, even when the token explicitly disables guard enforcement.
This setting defaults to `false` and is independent of `model_guard.default`.
Unguarded traffic does not wait for verification, require a session ID, avoid
quarantined routes, or enter session investigations. A confirmed downgrade
still protects guarded conversations on that route. Both sources of demand
share one verification interval, in-flight check and subscription budget.

There are no built-in model mappings. Configure `model_guard.models` before
enabling the guard. An empty map prevents enabling verification or monitoring.
If the map is later removed, existing guarded tokens fail closed. Each key is
both the requested model ID and its expected
[Dubias](https://github.com/Ikaleio/dubias) fingerprint ID. List other exact
reference IDs under `downgrades`. Restart the
server after changing the map. Example `exrd` configuration:

```json
{
  "model_guard": {
    "default": false,
    "monitor_unguarded": false,
    "verification_interval_seconds": 3600,
    "quarantine_seconds": 900,
    "weekly_budget_percent": 2,
    "plus_weekly_capacity_usd": 100,
    "models": {
      "gpt-6.3-astra": {
        "downgrades": ["gpt-5.6-luna", "gpt-6-luna"]
      }
    }
  }
}
```

For standalone, save **only the inner object** as `model-guard.json` in the
standalone state directory (default `$XDG_DATA_HOME/exr` or `~/.local/share/exr`).
Use a regular file owned by you with mode 600. For example:

```json
{"models":{"gpt-6.3-astra":{"downgrades":["gpt-5.6-luna","gpt-6-luna"]}}}
```

Install the offline files and restart the process serving the standalone API
before enabling a token. Attached dashboards use the running API's policy for
inference. Restart after any change to the file.

With a configured map, only listed text generation models (Responses including
compaction, and Chat) require verification. Unlisted models and auxiliary calls
pass through without probes or a required session ID. An identified terminated
conversation remains denied across model switches. Embeddings, native images,
search and MCP are outside the guard. Native WebSocket `generate=false` warmups
never schedule checks or recovery. The next generating frame evaluates policy again.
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
and belong to **System · Model guard** (ID `-1`). Negative IDs are reserved
for system identities, zero is invalid and regular users have positive IDs.
This system-managed user is created
on the first probe. It cannot sign in or receive API tokens or SSH keys.
In both the TUI and Rune dashboard choose **Usage → User** to chart its
requests, tokens and API-equivalent cost. Probes count toward model and
subscription totals, but not individual users' usage, personal token charts
or active-client counts. The triggering token still authorizes the check.

## Account monitoring

Guarded HTTP and WebSocket conversations use normal pool routing, including
per-conversation cache preferences, economic tiers, capacity and pinned context.
There is no shared model guard affinity. New conversations exclude quarantined
routes for the requested model, including during failover. Verification and
quarantine span reasoning efforts, service tiers and Lite settings.

On first use or the next eligible request after expiry, the router starts one
background round per resource, credential generation and model. The account
probe uses the triggering request’s effort, tier and Lite settings; routing
differences specific to another setting may therefore go undetected.
It sends three independent synthetic challenges with fresh session, thread and
cache identities. They use their own generation slots, no conversation history,
no tools or continuation state and `store: false`. Other guarded requests can
proceed while a routine check runs. Expiry is time-based, not request-count
based. Response model labels and safety buffering metadata never trigger a
check, invalidate a verdict, quarantine a route or terminate a session.

For diagnostics, `usage_events` records `safety_buffering_enabled` (1, 0 or
NULL for unknown) and `safety_buffering_faster_model` (a bounded model ID or
NULL) on individual requests, including synthetic probes. The source is the
upstream HTTP or WebSocket handshake headers or equivalent response events.
An explicit buffering episode counts as enabled if no flag was supplied;
its release does not erase the observation. The faster model is a suggested
retry target, not the identity of the serving model. No free-form safety
reasons, use cases or raw headers are stored.

A calibrated triple needs at least 95% confidence for the expected fingerprint
or 99% for a configured downgrade. Missing detector files block admission.
Inconclusive routine checks block further use of that model on the resource for 30 seconds;
the next request can trigger another round. Stale results after credential
changes, replacement probes or expired worker leases cannot authorize traffic
or terminate a conversation.

## Quarantine and session investigation

A confirmed **account** downgrade quarantines that model on the affected resource.
New guarded sessions avoid it. Pinned requests cannot bypass context ownership.
The router records pending investigations for active guarded conversations and
those admitted during the check, including the triggering conversation if its
request has already finished. Additional turns on the affected route are blocked
while a session is under investigation. Already running streams can continue
until a session downgrade is confirmed.

Each investigation repeats the triple with the conversation's own effort, tier,
Lite setting and scoped upstream session headers, fresh thread and prompt cache keys and no customer context.
The upstream session header is distinct from the router's termination digest.

- Verified sessions can continue on that route until their verification expires.
- An inconclusive session remains suspended. A subsequent turn after 30 seconds
  can schedule another investigation. A reconnect supplies the upstream identity
  after restart; it is not stored in the database.
- Only a confirmed **session** downgrade records `model_fallback_detected`,
  cancels sibling streams and permanently denies that conversation. No automatic
  account retry. Future guarded turns return `session_terminated` even after
  restart, rotation or model changes.
- Refusals use HTTP 403, `retryable:false`, or an error frame and WS close
  1008. Interrupted Responses SSE streams receive `response.failed`.

After the cooldown, demand that would select the quarantined account can start
one recovery round. The route stays quarantined until positive verification;
a failed or inconclusive recovery extends the cooldown. Account health and
unguarded traffic are independent of these classifications.

Dubias confidence is relative to the reference bank, not proof about a specific
response. Isolated probes may miss session- or content-dependent routing.
Reusing session headers does not guarantee identical routing or cache isolation.

## Weekly probe budget

`weekly_budget_percent` allocates a share of the same Plus-equivalent
[weekly capacity](account-pool.md#weekly-capacity) used for routing and the
dashboard. It covers investigations, recovery and linked Platform probes. Zero
disables new rounds. The router uses the recorded weekly reset boundary, or a
rolling seven days if unavailable. `plus_weekly_capacity_usd` (default $100)
converts estimated API prices to those capacity units for probe accounting;
it is a calibration heuristic, **not** an upstream quota conversion or guarantee.
An unknown tier retains the baseline probe budget.

Existing `weekly_capacity_usd` overrides still work but are deprecated. Use an
account multiplier override to change capacity, or `weekly_budget_percent` to
change the share available to Model Guard.

Before starting a round the router reserves an estimated $0.12 for three
challenges and counts other outstanding rounds. It prices recorded probe usage
with the model rates; missing counts use estimates of 200 input and 1,000 output
tokens per probe, or $0.04 per unpriced probe. Reasoning and tier pricing can
make actual consumption different. With insufficient budget, unverified or
expired routes refuse guarded admission and pending investigations stay blocked.

## Session identity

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

## Subscription status

In the TUI and Rune dashboard, Overview shows the highest-priority current
guard status beside each subscription: **Downgraded**, **Recovering**,
**Inconclusive**, **Checking**, then **Verified**. The downgrade countdown
is time until a recheck is eligible, not a promise of recovery. The warning
stays visible when a recheck is due. Expired routine observations and accounts
without observations have no badge. Best describes general routing, not
eligibility for every guarded model.

Open Account details → Model guard for each model and route, the detector's
prediction and confidence when available, observation time, and estimated
weekly probe spend versus the configured limit. An active incident shows the
latest completed investigation outcome per conversation across the subscription.
Retries do not double-count a conversation. During recovery the original
downgrade evidence stays visible. Refreshing this view uses stored observations
and does not schedule probes.

## Comparing account and session checks

`model_guard_observations` holds one current row per `(model, resource_id)`.
The credential generation must match before the router uses that row.
`check_id` points to the latest account check; during quarantine `incident_id`
continues to identify the original downgrade even as recovery checks run.
`model_guard_sessions` stores temporary state keyed by `(incident_id, digest)`.
Successful recovery removes that state without deleting history or terminations.

`model_guard_checks` retains one row per round across restarts, recovery and
route deletion. `initial` and `periodic` checks use an isolated session.
`investigation` and `recovery` rows point to the original account downgrade
via `parent_check_id`. The row is reserved at admission and finalized once.
`applied=0` marks pending, interrupted or stale results. An inconclusive
recovery records `unknown` even though the account stays quarantined.
Prediction and confidence are nullable when calibrated scoring is unavailable.

Compare distinct investigated sessions for each incident, excluding stale
results and counting inconclusive retries separately:

```sql
SELECT a.id, a.account_id, a.resource_id, a.generation, a.model, a.started_at,
       a.predicted_model, a.confidence,
       count(DISTINCT CASE WHEN s.verdict='verified' THEN s.session_digest END) AS verified,
       count(DISTINCT CASE WHEN s.verdict='downgrade' THEN t.digest END) AS terminated,
       count(CASE WHEN s.verdict='unknown' THEN 1 END) AS inconclusive_rounds
FROM model_guard_checks a
LEFT JOIN model_guard_checks s ON s.parent_check_id=a.id
  AND s.trigger='investigation' AND s.applied=1
LEFT JOIN terminated_sessions t ON t.digest=s.session_digest
WHERE a.trigger IN ('initial','periodic') AND a.applied=1 AND a.verdict='downgrade'
GROUP BY a.id ORDER BY a.started_at DESC;
```

Join `usage_events.model_guard_check_id` to `model_guard_checks.id` for
probe costs and buffering diagnostics. Guarded inference and investigation
probes share the keyed `session_digest`; isolated account probes leave it NULL.
Filter ordinary traffic by `model_guard_check_id IS NULL` and compare the
same account and time window. History has no automatic expiry.

Mixed results suggest session-dependent routing, but timing and synthetic
inputs can also explain differences. Only account downgrades trigger session
checks, so this cannot measure session-only downgrades on clean accounts.

## Schema 24 and rollback

Stop writers, take and verify a private snapshot with the old binary and
retain the original binaries, keys and configuration. Upgrade all writers
together in a maintenance window. Standard Docker updates refuse schema
changes. Rehearse on an isolated copy. The released schema 23 already has
`oauth_chatgpt_credits`; migration 024 preserves it and adds nullable
`access_tokens.model_guard`, usage diagnostics and the
`terminated_sessions`, `model_guard_checks`, `model_guard_observations` and `model_guard_sessions` tables. Existing tokens
inherit the server setting. Verify
`PRAGMA user_version` (24), integrity, foreign keys, credit balances, token
overrides and usage before reopening traffic. Development schema 23 databases
with only Model Guard require a separate migration; do not relabel them.
Schema 24 with both complete migrations needs no reordering.
For rollback before accepting writes, restore the verified pre-upgrade snapshot
and matching binaries and configuration. After new writes, do not restore a
stale snapshot: stop writers and review a schema downgrade offline. Back up
schema 24 and record the token overrides before dropping the `model_guard`
column. Retain `terminated_sessions` for re-upgrade and discard temporary
`model_guard_sessions`, then `model_guard_observations` and the `model_guard_usage`
index. Retain `model_guard_checks` for re-upgrade. Archive usage links before
dropping the `usage_guard_session` and `usage_guard_check` indexes, then
the `session_digest`, `model_guard_check_id`, `safety_buffering_enabled` and `safety_buffering_faster_model`
columns from `usage_events` before downgrading. Keep `oauth_chatgpt_credits`.
If probes ran, the system user and token own usage rows. Older standalone
builds require exactly one user. Do not remove accounting rows or start those
builds until the ownership migration has been reviewed and tested on a copy.
Verify integrity and foreign keys before setting `user_version=23`. Remove
the `model_guard` configuration. Schema 23 cannot enforce guard policy;
keep affected tokens out of service.
Reapply overrides on re-upgrade before reopening traffic.

## Offline integration tests

Linux x86_64 CI runs the real detector against a loopback upstream. To repeat
both tests with `EXR_DUBIAS_DIR` set as above, use public numeric samples only:

```sh
curl -fsSL https://raw.githubusercontent.com/Armancollab/gpt-6-3-astra-routing-evidence/021fe611c4aad43f4bff1b650a34abea82ee6a37/evidence/dec24-silent-audio-drop.json | jq '[.accounts[0,2].dubias_samples | map(.text)]' > target/samples.json
EXR_TEST_FINGERPRINTS=target/samples.json cargo test --locked --test responses model_guard_ -- --include-ignored
```
