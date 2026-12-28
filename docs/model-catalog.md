# Model catalog and cache affinity

Codex models and capabilities come from the account-visible upstream catalog. Export verification is recorded in [compatibility](compatibility.md#opencode-model-import); reviewed revisions are pinned in [protocol-sources.json](protocol-sources.json).

Configured [Platform routes](platform-api.md#read-only-model-availability) add
working-key-visible IDs with validated Responses streaming or embeddings support.
Platform-only models follow Codex models with `source: "platform"`. Shared IDs
keep a single Codex descriptor and gain `platform_fallback: true` only when
permitted by routing policy and observed for a usable Platform project. This
marks a fallback route, not an override or a guarantee of current capacity.
Search for `Platform API` in Models or `exr models --search 'Platform API'` to see
both categories. Unknown inventory entries are inspection-only. Embeddings
are listed in Models, not in generation-only client exports. A compatible
Platform-only Responses ID can route and appear in `/v1/models` without client
metadata. Client exports omit Platform-only entries that lack the fields needed
by that format; Codex entries still require their existing metadata validation.
Synthetic export tests do not extend the live/native-client compatibility matrix.

Display names use spaces rather than hyphens; technical IDs and copied/requested
model names remain unchanged. The ordinary model list also exposes `source` and
an allowlisted `capabilities` array for UI/CLI filtering. Reasoning, tools and
image-input badges require corresponding reported metadata; missing metadata is
not a positive capability. Native image generation/editing follows its explicit
adapter contract, not an inferred ability of a text model.

```sh
exr models --search sol --capability reasoning --capability tools
```

Repeated capabilities match all selected functions and combine with text search.

## Automatic discovery

A running standalone API or shared server checks which public sources are due
for refresh at startup and every 15 minutes in the background.
New compatible model IDs and Standard token prices do not require a router
release. A new endpoint, request format or unsupported pricing unit still
requires adapter work.

| Data | Source and cadence | What it can change |
| --- | --- | --- |
| Codex query revision | The stable [`@openai/codex` release](https://registry.npmjs.org/@openai%2fcodex/latest), hourly with Codex enabled | The `client_version` for account catalog GETs, after an authenticated compatibility check. |
| Platform contracts | [Model index](https://developers.openai.com/api/docs/models.md) and its public Markdown cards, every six hours with Platform configured and enabled | Which exact IDs in a project's working-key inventory can use a supported endpoint. |
| Standard prices | [API pricing](https://developers.openai.com/api/docs/pricing.md), every six hours | [Token estimates](usage-pricing.md), independently of routing and availability. |

Public reads require an active, enabled account. They use fixed HTTPS origins,
no redirects and no account credentials. Only IDs in the **public index**
generate card URLs. The router fetches at most four cards concurrently, with
12 seconds per GET and 90 seconds per source. It never submits inference,
redeems a credit, downloads client code or installs software to discover models.
Set `EXR_NO_UPDATE_CHECK=1` on the process serving the API to disable these
public checks. Authenticated account and working-key inventory reads still work.

The bundled Codex query revision is `0.177.3`. A newer stable release is tried
with current access on one eligible account, without rotating credentials.
The reply must contain visible models with usable Codex and OpenCode metadata.
A failed format check leaves the working version in place and defers the same
candidate for six hours. If a promoted version becomes incompatible, discovery
can try the previous working revision once. Authentication errors, access
denials, throttling, retry hints and transport failures do not trigger this
fallback. Account-specific catalogs expire normally after 15 minutes; the
trial does not replace them or give another account access.

Platform Responses cards must match their ID and declare text input and output,
`v1/responses`, streaming, function calling, a context window and an output limit.
Embeddings require an explicit `v1/embeddings` contract and text input.
Deprecated, incompatible, open-weight and separately gated variants are excluded.
The adapter exports its supported subset of modalities and explicit reasoning
options. An unsupported or unrecognized public format cannot create a route.
An unavailable card retains its last good contract; a partial pass retries
after an hour. A complete pass can retire models missing from the index.
Newly eligible IDs appear on the next working-key observation. Withdrawn
contracts are checked even against cached inventories and at request admission.

The router starts with a bundled snapshot and keeps normalized metadata in a
private, atomically replaced `<database>.catalog.json` cache (at most 256 KiB).
If a source is unavailable, the last usable data for that source remains in
effect. Missing or invalid cache files fall back to the bundle on startup.
No database migration or cache backup is required. `exr doctor --json` exposes
the working and latest Codex revisions, check and retry times, contract and
price counts, and refresh state under `catalog.discovery` (under `server` for
a remote profile). `bundled`, `current`, `partial` and `stale` refer to public
metadata, not account access or model availability.

## Metadata

Schema 6 saves an allowlist of Codex ModelInfo fields: context/compaction limits, reasoning levels/default, modalities, shell/tool modes, instruction settings, Responses Lite and other request-relevant capabilities. Arbitrary account fields are excluded. Per-model metadata is bounded to 256 KiB and the upstream catalog to 1 MiB.

| Authenticated route | Projection |
| --- | --- |
| GET /v1/models | OpenAI list; the `exetrouter` field contains allowed metadata when available. |
| GET /v1/models/codex | `models` with Codex ModelInfo descriptors. |
| GET /v1/models/opencode-v1 | V1 `provider.exetrouter.models` configuration fragment. |
| GET /v1/models/opencode-v2 | V2 `providers.exetrouter.models` configuration fragment. |

Duplicate Codex IDs use minimum numeric limits, intersected reasoning/modalities and positive capabilities enabled only when all accounts support them. Missing/false supports_experimental_context disables that shared capability. Incompatible instructions/tool modes or request-shaping fields reject client export with model_metadata_unavailable; the ordinary ID list remains accessible.

Optional `additional_speed_tiers` and `service_tiers` advertise only entries shared by all accounts offering the model. A missing list contributes no tiers. Different optional tiers do not discard the shared context limits or capabilities. This does not override inference service-tier policy or relax checks on incompatible defaults.

OpenCode receives reported context/input headroom, reasoning variants and modalities. Unreported output limits export as `output: 0`, its unknown-limit convention. Its output reserve is a heuristic; backend support for requested output caps is validated upstream. Client exports do not infer prices from model names.

For GPT-6.3 Astra, the Codex export preserves the subscription's reported
Persistent mode, instructions, clock capability and turn budget. When the pool
advertises `persistent`, the OpenCode V2 export provides the native variant
with `reasoningEffort: "disabled"`, automatic summaries and encrypted reasoning.
This includes Codex-first models with a linked Platform fallback. Use OpenCode
2.6.7 or later for this export: the client supplies the instructions, deadline
and time reminders. A direct Platform model uses the public `24h` setting
available in OpenCode 2.6. The server plugin hides each variant on unsupported
hosts. V1 omits both variants. All catalogs omit Ultra.

```sh
exr models
exr models --json --format codex-json > /absolute/path/models.json
exr models --json --format opencode-v1-json > /absolute/path/exetrouter-v1.json
exr models --json --format opencode-v2-json > /absolute/path/exetrouter-v2.json
```

Codex 0.160.0 supports live catalog discovery; older clients can use an exported snapshot. OpenCode imports the generated configuration with `OPENCODE_CONFIG`, using the standalone API address or saved remote URL (`--base-url` overrides one export). Regenerate snapshots after pool/catalog changes. See [client setup](compatibility.md#configure-your-client) and [output examples](model-export-examples.md).

## Cache keys

Responses/compact/Chat accept an optional prompt_cache_key: a nonempty control-free string up to 64 Unicode characters; null means absent. If absent, the first allowed session hint is considered: session_id, session-id, x-session-id, x-session-affinity, up to 256 bytes. Arbitrary client headers are not forwarded upstream.

The upstream body key is a 64-character hexadecimal HMAC scoped by user and request model. Same raw keys from different users/models remain isolated. Token rotation/restart preserves affinity with the same server key; raw client keys are not persisted/logged.

Without a client key/hint the router still generates a stable user/model cache key, while account selection continues by quota/load. Explicit hints use rendezvous hashing as a soft healthy-account preference. Checkpoints and open WS always take precedence.

The first request that binds a WebSocket fixes its effective client cache hint and scoped session/thread identities. Later requests may omit the cache key or thread ID (including null); changing either explicit hint produces `cache_key_changed` or `thread_changed` before inference. A model switch keeps the bound session/thread identities and re-scopes the upstream body key to the requested model. A new affinity needs a new connection/full context. Cache affinity does not guarantee hits or subscription quota savings; actual cached counters are measured separately.
