# Changelog

## 0.18.0

- Measure [inference traffic](https://github.com/mocki-toki/exetrouter/blob/v0.18.0/docs/server-cli.md#inference-traffic) with `exr traffic --since 24h --by transport` (#32). Use `--by reason` to investigate retries and context replay. Operators can run `exrd traffic --by user` locally across all users.
- Use `--json` for compression, socket reuse and efficiency metrics. Compare measured attempts with total attempts: older requests and some interrupted requests lack measurements. The outbound estimate excludes handshakes, idle traffic and some protocol overhead.
- **Database upgrade:** review the [schema 25 migration and rollback](https://github.com/mocki-toki/exetrouter/blob/v0.18.0/docs/server-cli.md#schema-25-and-rollback) before upgrading shared or standalone installations. Stop writers and verify a private backup first. The Docker updater requires a separate migration from schema 24.

## 0.17.0

- Distribute new dialogs using [weekly capacity](https://github.com/mocki-toki/exetrouter/blob/v0.17.0/docs/account-pool.md#weekly-capacity), remaining quota and time to reset (#31). Default weights are 1× for Plus and 10×, 20× and 50× for Pro 100, 200 and 500. Existing dialogs keep their account affinity. Reset eligibility is unchanged.
- Set per-plan overrides in `weekly_capacity.plans` on the server or standalone connection. Restart the API to apply changes. Nix profiles support `extraConfig.weekly_capacity` and restart managed services when the profile changes.
- **Model Guard:** with default settings, the estimated weekly probe budget doubles for the three Pro plans. Set `api_equivalent_usd_per_week` per plan to adjust it. Existing `weekly_capacity_usd` overrides still take precedence.
- Update `exr` and the Rune dashboard to use the same capacity weights for the Weekly percentage and time estimate. Rune 0.1.6 excludes unknown plans from the aggregate and keeps the price-based estimate with older clients or servers.
- The database remains on schema 24. No migration is required from 0.16.x.

## 0.16.1

- Configure simultaneous client WebSockets with `exrd serve --websockets-global` and `--websockets-per-user` (#29). Defaults remain 64 in total and 12 per user. The per-user limit can now exceed 64 if the global limit allows it. Generation limits are unchanged.
- Both WebSocket limits must be positive, and the per-user limit cannot exceed the global limit. Invalid settings stop startup before `exrd` changes the saved routing policy.
- Update the Rune dashboard to 0.1.5 from `exetrouter-rune.zip` for a plan-weighted Weekly percentage and time estimate (#30). The dashboard uses the monthly plan price as a capacity estimate and assumes $20 when unknown. Routing and individual quotas are unchanged.
- The database remains on schema 24. No migration is required from 0.16.0.

## 0.16.0

- Redesign Rune Overview with weekly forecasts, a separate Platform API summary, estimated credit balances and clearer account availability. Update the Rune dashboard from this release.
- Add opt-in [Model Guard](https://github.com/mocki-toki/exetrouter/blob/v0.16.0/docs/model-guard.md) for shared and standalone servers. Background checks consume quota; confirmed session downgrades end the affected conversation. Install the matching OpenCode server plugin for independent fork identities.
- Review the [schema 24 upgrade and rollback](https://github.com/mocki-toki/exetrouter/blob/v0.16.0/docs/model-guard.md#schema-24-and-rollback) before upgrading. Existing tokens inherit the default (off). Native installations need pinned detector data only when using Model Guard. Source builds require Rust 1.89 or newer.

## 0.15.0

- Enable GPT-6.3 Astra Persistent on supported Codex subscriptions in OpenCode 2.6.7+, including shared models. Update `clients/opencode-desktop` from this tag or regenerate your V2 export. Codex retains its native budget and clock. Direct Platform routes retain hosted timing. Persistent cannot switch between these backends.
- Remove Ultra from model catalogs and reject explicit Ultra requests before generation. Choose another advertised effort in saved configurations.
- Prefer included Codex usage, then fresh ChatGPT Credits, then enabled same-model Platform API fallback. ChatGPT Credits may include purchased funds. Review the [schema 23 upgrade and rollback](docs/account-pool.md#schema-23-upgrade-and-rollback).
- Show ChatGPT credit observations separately from rate-limit resets. Use compact native progress rings in OpenCode Dashboard account cards and details.
- Include the Platform daily Costs freshness fixes from 0.14.2 and 0.14.3. Keep test ports reserved through server startup.

## 0.14.3

- Correct the Platform delayed-Costs regression test and keep successful daily coverage current.

## 0.14.2

- Do not mark Platform budgets stale solely because OpenAI has not published the current UTC daily Costs bucket. Failed refreshes remain visibly delayed.

## 0.14.1

- Restore OpenCode subscription failover after portable summary compaction. The server plugin sends replay headers only for active checkpoint rebuilds. Update `clients/opencode-desktop` from this tag for the fix (#27).
- Support Apple Silicon on macOS and both x86_64 and ARM64 on Linux. Retire Intel Mac builds from CI, release archives, the installer and Homebrew.

- Estimate the remaining Platform budget from organization Costs every five minutes. Start a new cycle on the expected billing day in UTC. Support $100, $200 and $500 defaults and explicit allowance overrides.
- Show delayed coverage and organization-based history in CLI, TUI, Rune and VS Code. Keep request pricing separate from the budget.
- Remove `set-balance`, manual reconciliation points, the extra anchored Costs query and the old `balance` JSON object. Update clients together for `platform.budget` and `platform_budget` history.
- Schema 22 separates key maintenance from billing polls. Review the [upgrade and rollback plan](docs/platform-api.md#schema-22-upgrade-and-rollback) before installation.

## 0.13.5

- Refresh stale or missing quota for the linked Codex account when a chat returns from Platform to a shared model. The bounded check reads quota without submitting inference or spending a reset credit. Existing context and fallback rules still apply.
- The database remains on schema 21. No migration is required from 0.13.4.

## 0.13.4

- Allow shared-server operators to set `exrd serve --generations-per-user` as high as 100. The per-user default stays at 12 and the shared generation limit stays at 64 unless an operator configures a higher value. WebSocket connections and MCP streams keep their own limits.
- The database remains on schema 21. No migration is required from 0.13.3.

## 0.13.3

- Compress eligible Codex Responses uploads with zstd. A session using upstream HTTP for a large turn can return to native WebSocket deltas once its full context fits, without closing the client connection or replaying inference.
- Keep Codex routing available through brief catalog outages using the last successful catalog for up to five minutes after its normal expiry. Authentication, quota and inference backoff rules still apply.
- Prefer Codex accounts with shared allowance remaining for image generation and editing. Show active image cooldowns separately in `exr limits`, `exr doctor` and the terminal dashboard.
- Package the Rune dashboard for Nix and add optional Home Manager installation alongside the OpenCode server plugin.
- The database remains on schema 21. No migration is required from 0.13.1.

## 0.13.1

- Use the native Rune dashboard on OpenCode 2.6.0 and declare the permission it needs to run `exr`. Remove the Electron GUI bundle and keep the OpenCode server plugin for model discovery, account observations and history recovery.
- Support GPT-6.3 Astra Persistent mode in native Codex and expose the distinct 24-hour Persistent reasoning variant in OpenCode 2.6 when Astra is directly routed to Platform. Existing resource-selection policy remains in effect.
- The database remains on schema 21.

## 0.13.0

- Discover compatible Codex and Platform models without rebuilding the router. Validate newer stable Codex catalog revisions in the background and keep a working fallback. Platform routing requires both a supported public contract and access through the project's working key.
- Add GPT-6.3 Astra to the bundled catalog. Refresh Standard token prices independently of model availability, correct GPT-5.6 Sol rates and keep finalized Platform usage at its original estimate. Unknown costs stay unknown.
- Fix Platform cost refreshes for high-precision USD amounts by summing daily line items exactly before rounding.
- Show the active Codex query revision and public catalog and price freshness in `exr doctor`. Set `EXR_NO_UPDATE_CHECK=1` on the API host to disable public metadata checks.
- Ship the five-tab Rune Desktop dashboard in `exetrouter-rune.zip` for Psychoscript contract 1.19. Use the matching `exr` client for profile-guarded actions, token management and Platform refresh status.
- The server still uses database schema 21. No migration is required from 0.12.x.

## 0.12.3

- Preserve conversation replay within linked Codex and Platform resources when switching models. Keep the existing WebSocket binding when the new route fails its eligibility or admission checks.
- Route reviewed, key-visible Platform models even when they lack optional client catalog metadata. Client-specific exports still require the fields their formats need.
- OpenCode Desktop plugin 0.7.3 distinguishes the configured Platform allowance from remaining funds and disables token rotation after expiry or revocation. Expired tokens can still be revoked.
- The server still uses database schema 21. No migration is required from 0.12.0 through 0.12.2.

## 0.12.2

- Continue a chat on a linked Platform project when Codex quota is exhausted, and return to Codex on the first eligible request after recovery. Clients that send complete history or a textual summary need no plugin.
- OpenCode Desktop plugin 0.7.2 uses portable summary compaction and can rebuild saved history for a legacy encrypted checkpoint. Manual compaction and recovery from a context ownership rejection can rebuild on the original eligible resource. The existing chat, selected model, tool settings, and prompt cache key are preserved.
- Show the resource actually serving each OpenCode chat and round the composer's quota percentages to whole numbers. Simplify Platform balance displays; the dashboard preserves the last observed balance without adding refresh-error text.
- Add a VS Code extension with ExetRouter chat models and a dashboard for account quotas, usage, tokens, and models. The extension can be built from source.
- Accept `max_output_tokens` from compatible clients and omit it on Codex subscriptions, including translated Chat and WebSocket requests. Platform receives the limit unchanged, including on otherwise eligible quota fallback.
- The server still uses database schema 21. No migration is required from 0.12.0 or 0.12.1.

## 0.12.1

- OpenCode Desktop plugin 0.7.1 keeps the last catalog visible across plugin reloads while the router refreshes it. Reuse is limited to the same endpoint and unchanged active credential. Unchanged refreshes no longer invalidate the OpenCode model registry.
- The server uses the existing database schema 21. No migration is required from 0.12.0.

## 0.12.0

- Raise default per-user capacity to 12 concurrent generations and 12 client WebSockets. Explicit server overrides and global limits are unchanged.
- Show one cached, compact quota ETA in the TUI and Desktop, refining the live estimate with history when both are available. Put the Codex and Platform API cards together and chart percent remaining on one axis.
- Show a partial estimate of Platform funds after known costs when some requests are unpriced. Keep the complete estimate unknown in JSON; billing observations and admission are unchanged.
- Route observed embedding models through Platform projects and meter input tokens. Add reviewed callable Platform Responses models and distinguish direct Platform models from shared Codex fallbacks in Models without changing native model limits.
- Add operator selection of Codex and Platform routing resources. This release uses schema 21; use the [reviewed migration](docs/platform-api.md#select-routing-resources) from schema 20. Existing schema-21 deployments can use the same-schema updater.
- Keep the deployed upstream HTTP/WebSocket diagnostics, SSE for Chat Completions by default, and a bounded wait for brief operational backoff before generation admission.
- Publish OpenCode Desktop plugin 0.7.0 with the shared dashboard changes and the OpenCode 2.3 compatibility update from PR #16.
- Add interactive local reset-credit redemption through `exrd admin oauth reset` and standalone `exr account reset`. Require fresh weekly depletion and explicit confirmation, share automatic recovery fences, and leave automatic policy and remote management unchanged.

## 0.11.0

- Update Codex catalog discovery to client version 0.169.0 so account-visible GPT-6.2 Sol and Astra models are discovered without hardcoded model IDs. Existing catalogs expire within 15 minutes; this is not a renewed native-client inference compatibility claim.
- Add shared read-only, history-based quota depletion estimates to CLI, TUI and Desktop, comparing current and usual consumption and warning on sustained acceleration. Retain unknown and stale observations; these estimates do not change routing, polling or reset-credit rules.
- Include conditional weekly estimates with repeated short-window exhaustion pauses when fresh, aligned observations support both rates. Label unadjusted fallbacks and expire current pace when quota stops increasing without extending predictions on unchanged observations.
- Add private passive quota-history export and causal offline replay of the Rust forecast implementation, with chronological validation and explicit sparse-history and calibration limitations.
- Publish matching OpenCode Desktop plugin 0.6.0, preserving Platform metadata, ten-minute and legacy history compatibility, bounded history replies and reload-safe charts from 0.10.0. No database schema change: schema 20 installations use the same-schema update path.

## 0.10.0

- Prepare native 0.10.0 and OpenCode Desktop plugin 0.5.0 together. Older native clients omit Platform metadata even when the GUI is new. Retain the 0.9.2 history compatibility fixes and both public and pre-release normalized IPC interval shapes.
- Add operator-entered Platform balance reconciliation with independent estimated remaining funds: ExetRouter standard token costs by default, and delayed organization Costs in account details. Each manual entry replaces both starting points; never assume a monthly refill or use the estimate as a routing cap. Schema 20 preserves numeric frozen request estimates and fenced manual epochs; follow `docs/platform-api.md` for migration and rollback.
- Decrypt client labels in standalone `doctor` reports, hide encrypted labels from older native reports in Desktop, and format last-request ages in seconds, minutes, hours or days while preserving the exact local date.
- Add operator-owned expected subscription billing days, plan prices and exact USD API allowance overrides through shared standalone/server configuration. Schema 17 is additive; follow `docs/subscription-metadata.md` for migration and rollback.
- Add encrypted, account-bound Platform Admin Key provisioning from private files for the local operator or standalone owner, with redacted diagnostics and verified backups.
- Add actual organization-wide daily Platform Costs, bounded numeric history and shared GUI/TUI/CLI spending views, without treating costs or configured allowances as verified free credit. Schema 18 adds managed thirty-day `exetrouter` service-account keys with encrypted one-time secrets, durable pre-POST fences and no retry of uncertain mutations. Project management is explicit. Follow `docs/platform-api.md` for migration and rollback.
- Add bounded read-only Platform model availability for local operators/standalone owners using the actual working key, with credential/project generation fences and no guessed capabilities. Authenticate and validate model access before marking working keys active; failed checks preserve the confirmed secret rather than recreating it. Restrict Admin requests to the explicit management route/method allowlist.
- Add shared Platform Responses JSON/SSE, translated Chat, unary compaction and HTTP-backed client WS routing. Schema 19 keeps project context/health separate from OAuth while retaining parent-account durable usage. Enable same-model API fallback only after all eligible Codex quotas are exhausted and the operator policy permits it; never replay ambiguous inference or migrate opaque state across backends/projects. Append distinct reviewed, key-visible Platform models after Codex without changing native descriptors. Native non-generating warmup is refused locally without spending.
- Use compact human USD formatting (`$5k`, `$12.5k`, `$1.2M`) across CLI, TUI and Desktop without changing numeric automation values; remove the redundant model-filter explanation.
- Remove the Capacity outlook forecast and its backend, schemas, styles and calibration. Simplify Desktop/native account details and Overview, compact token dates, hide default Fast badges and use background status badges in the TUI. Preserve token actions and add native pause/enable and Fast confirmations.
- Normalize human-readable model names without changing IDs, report observed capabilities and add combined text/capability filters in CLI, TUI and Desktop.
- Bring native Usage rolling ranges, previous/next paging and standard API-equivalent USD estimates in line with Desktop. Add 24-hour/7-day/30-day/90-day native account history paging and raise the shared control reply bound to 8 MiB for complete histories.
- Bring the native dashboard closer to the Desktop layout with subdued account/resource surfaces, neutral selected tabs and a labeled Controls area. Separate model names, exact IDs and capability badges; add token search/ID copy, filtered selection preservation, keyboard paging and resize-safe mouse targets. Standalone account rows expose Reauthorize/Disable actions and scroll selected settings into view.
- Add native Usage all-series selection for up to eight groups and a scrollable read-only counter breakdown, retaining unknown usage and partial price estimates without extra requests.

- Cache account model catalogs for 15 minutes instead of one minute, with matching routing, recommendation and diagnostic freshness checks. Quota freshness and credential expiry safeguards are unchanged.

- Change subscription history and native TUI/Desktop quota charts to ten-minute buckets while retaining seven-day snapshots, 90-day paging and 365-day retention. Preserve legacy observations at their actual observation times without backfilling gaps; keep the existing passive polling frequency. Updated clients also accept older hourly reports. Schema 16 requires the migration/rollback procedure in `docs/quota-history.md`.

## 0.9.2

- Fix OpenCode Desktop Overview with routers reporting ten-minute quota history. Plugin 0.4.1 accepts both 600-second and legacy 3600-second buckets, preserves gaps and paging alignment, and keeps malformed optional history from hiding current account metadata. Thanks to @Exeteres for PR #13.
- Preserve chart rendering across GUI reloads with older normalized IPC state, avoiding empty charts and Invalid Date axes.
- Bound Doctor and explicit history subprocess output to 8 MiB, and let the native SSH client receive history-sized replies from compatible servers without the previous 1 MiB truncation. Other plugin reads retain their 1 MiB bound.
- This compatibility patch retains schema 15 and does not introduce Platform API routing, manual balances or a server database migration. A shared server already returning ten-minute history does not need replacing to apply the client fix.

## 0.9.1

- Remove the OpenCode Desktop plugin's system-instruction injection, including its per-request random image-reference prefix. Leave model context unchanged and retain rendering of saved image references; new custom image cards are no longer requested through prompt instructions.
- Refresh the Nix plugin dependency hash for 0.4.0 and make the small-value USD chart test tolerant of floating-point rounding across supported Node versions.
- Gate Fast (`service_tier: priority`) at the server: disabled by default, globally configurable with per-token on/off/inherit overrides across HTTP, Chat, compaction and native WebSockets. Schema 15 stores only nullable token preferences; rotation preserves them.
- Allow token owners to temporarily disable and re-enable an API token without changing its secret. Revocation stays irreversible; token disable/enable takes effect on subsequent authenticated requests.
- Add a model-weighted standard OpenAI API USD estimate to usage reports and the OpenCode Desktop Usage chart. Keep unknown and unpriced requests visible; this is not actual ChatGPT subscription spending.
- Isolate OpenCode Desktop Usage render failures to its view instead of blanking the dashboard; offer a retry without exposing report contents or errors.
- Keep Usage compatible with older IPC reports that omit USD fields: show unavailable prices as unknown instead of throwing during dollar formatting or inventing zero-cost usage.
- Simplify Desktop token actions with a Fast mode submenu, adjacent status/preference badges and inline details. Replace calendar chart tabs with rolling 24-hour/7-day/30-day/90-day windows and previous/next paging for Usage and Limit history. Retain bounded numeric limit observations for 365 days; previously discarded hours cannot be backfilled.
- Hide quota-history series with unknown window durations and completed `Auto reset: reset` notices in the OpenCode Desktop dashboard. Keep meaningful reset states visible and preserve the underlying account metadata.
- Publish OpenCode Desktop plugin 0.4.0. New dashboard metadata and interval reads require matching router/native clients; older data remains explicitly unavailable.
- Keep inference rejection diagnostics restricted to exact allowlisted status/code/type/parameter labels and safe correlation IDs; never log upstream messages or payloads. Match Linux HTTP TCP unacknowledged-data timeouts to the existing inference/metadata read budgets, without replaying uncertain requests.
- Deploy schema 15 only through the reviewed migration and rollback in `docs/fast-mode-migration.md`; ordinary Docker updates still refuse a schema mismatch. Existing tokens start enabled with inherited Fast policy, and keys/OAuth state are preserved.

## 0.8.4

- Add durable, bounded hourly subscription history to account details in the native TUI and OpenCode Desktop plugin (0.3.0). Plot short and weekly windows together over seven days with separate colors, shared percentage axes and an hourly cursor; show used/remaining quota without inventing missing hours or smoothing quota resets.
- Refresh account detail layouts with compact current-window summaries and stable background updates. Restyle Usage charts with fine lines, restrained containers, readable axes, identity-based colors and interval selection; retain unknown token counts as gaps. TUI Usage uses Shift+Left/Right and Home/End without changing tab navigation.
- Keep the actual-chat account indicator visible between responses; metadata without an account alias no longer clears the last confirmation.
- Introduce additive schema 14 for numeric hourly observations only, collected through existing quota metadata paths without new inference or reset-credit actions. Existing days cannot be backfilled. Deployment requires the reviewed migration/rollback in `docs/quota-history.md`; routine Docker updates still refuse a schema mismatch.

## 0.8.3

- Refactor the experimental OpenCode Desktop plugin (0.2.0) into a compact native-component panel with Overview, Usage, Tokens, Models and Settings. Add TUI-equivalent native actions, connection editing, OAuth and clipboard-safe token management through a private bounded stdio bridge; never return token secrets to the GUI.
- Keep snapshots, account dialogs, drafts, filters and scroll stable during background refresh. Use one shared refresh action, highlight available updates first in Settings, preserve proportional typography, and add a contained activity chart with offset hover/keyboard values and concise timestamps.
- Show the actual current chat's account quotas in the native composer indicator instead of the global Best recommendation. Add opt-in HTTP/per-turn WebSocket account observations using user-scoped HMAC aliases, including socket reuse and account transfer, without new persistent state, public management endpoints or inference probes.
- Preserve routing, server-wide client activity and automatic-reset metadata when the native client decodes remote doctor reports. Keep missing counts unknown and avoid a false pool-wide cooldown when only some accounts are paused. No database schema change is required.

## 0.8.2

- Refresh catalog freshness without deleting/reinserting unchanged account model metadata. Preserve the 60-second refresh, active-generation fence, catalog changes, SQLite durability and accounting without a schema migration.
- Include the OpenCode V1 request-copy context plugin and its synthetic compaction-recovery tests, plus corrected Nix hashes for the pinned WebSocket dependencies.

## 0.8.1

- Make account `Clients` counts and activity lists server-wide. Keep the 15-minute idle window, running-request visibility and bounded lists; expose other users' clients only through stable keyed aliases, never private names or raw token/user identities. Keep `Best` and target shares identical for every viewer of the same server snapshot.
- Remove personal account activation and custom account labels from the dashboard, CLI and management protocol. Ignore retired personal availability records; preserve operator account controls, encrypted token names and dashboard preferences without a schema change.

## 0.8.0

- Add an experimental OpenCode Desktop provider and usage-dashboard plugin with a separate client build and test workflow; enabling it remains an explicit client-side action.
- Expose a bearer-authenticated `/mcp` Streamable HTTP endpoint with agent-discoverable `generate_image`/`edit_image` tools and native image results. Reuse native routing/quota/accounting, scope legacy cancellation to user/client sessions, and bound/cancel response streams without replay. Support modern and legacy MCP discovery; include Codex/OpenCode configuration, SDK fixtures and explicit ingress routing. New tools are discovered on catalog refresh/reconnect, not via a claimed live notification service.
- Add native Codex JSON image generation/editing and standalone search routes, with separate feature pauses, private user-scoped search affinity, bounded output and durable unknown-aware accounting. Include a shell-agent image helper in the exr skill; unmodified Codex's native image-tool auth gate remains an explicit limitation. Schema 13 requires the reviewed migration/rollback in `docs/native-tools.md`; no automatic deployment or live inference is implied.
- Remove router-defined inference request-size ceilings for HTTP, compressed/decoded zstd and client WebSockets, including bundled nginx ingress. Leave model/context validation to upstream while retaining authorization, concurrency, decoder deadlines and output/recovery bounds.
- Fragment outgoing upstream WebSocket requests without truncating context. Report upstream close 1009 as `upstream_request_too_large` without pausing the entire account, replaying inference or moving accounts.
- Negotiate upstream WebSocket `permessage-deflate` using the exact transport revisions pinned by Codex 0.164.0. Preserve plain fragmentation when declined and retain decoded upstream event bounds; do not replay a rejected inference.
- Select upstream HTTP SSE before submitting complete generation requests of at least 16 MiB, preserving the client's WebSocket, account affinity and full input. Recover HTTP continuations from the bounded latest window or request client-controlled full-context recovery before inference; never replay a WS size rejection or turn native warmup into generation.
- Compress large completed continuation windows in transient memory so HTTP-backed WebSockets can continue tool deltas without requiring full client reconstruction every turn. Keep the retained per-window/global budgets, bound decoded recovery separately, and preserve exact opaque/tool history, account checks and unknown usage.
- Distribute new independent dialogs within each eligible routing tier using remaining weekly quota and time until reset. Concentrate weekly quota in its final 24 hours; retain the separate 72-hour expiring-reset priority, short-window reserves and owned-dialog affinity.
- Show a green `Best` routing recommendation and per-account `Clients` counts. Account details list only the current user's recent API tokens, locally decrypted labels, running requests and last-request times; idle tokens disappear after 15 minutes without changing session ownership or usage history.

## 0.7.1

- Replace the reserve label with a red `Priority` marker for enabled accounts with urgent routing deadlines.
- Continue recoverable HTTP and WebSocket conversations on an eligible active account after personal, operator or standalone OAuth deactivation. Preserve encrypted history, tool results, concurrent forks and downstream session identity; discard old account-specific turn state.

## 0.7.0

- Replace manual account priorities and switching rules with automatic deadline-aware routing. Use short-window subscriptions before weekly-only reserves, return recoverable sessions to restored short windows, and prioritize expiring credits/weekly refreshes within 72 hours. Use ordinary quota through exhaustion; strategic reset inventory never affects ranking.
- Automatically spend only expiring reset credits: <72 hours and ≤1% weekly remaining, or one final-day salvage for the already-expiring cohort. Require new depletion before spending further cohort credits. Remove manual redemption controls.
- Add randomized live preflight, account/weekly-cycle cross-host idempotency, durable recovery and inventory fences, and safe reconsideration of confirmed no-ops. Verify recovery after successful as well as uncertain submissions. Document upstream consistency and independent-host history limits.
- Preserve quota-window absence ordering against late observations. Introduce schema 12 with a reviewed additive migration and rollback; routine Docker updates still refuse an unreviewed schema change.

## 0.6.0

- Remove the router's 24-hour opaque-context expiry, including for already-issued authenticated reasoning, compaction, encrypted tool arguments, turn state and saved conversation envelopes. Replace new per-element transfer registry writes with encrypted client-carried portability receipts, retaining legacy overrides without growing their registry. Preserve forks, restart/reopen, current authorization and account affinity without changing keys or schema. Older binaries cannot read the new transfer receipts; see the account-pool rollback contract.
- Preserve explicitly requested Responses Lite mode without requiring a visible tool prefix, including compaction, continuations and replacement WebSocket handshakes. Keep opaque-context ownership checks and arbitrary-header filtering unchanged.
- Authenticate and discard retired WebSocket turn state before checking full-context ownership after an authorized account transfer, avoiding false mixed-account errors when native clients replay their original turn token.
- Recover the Docker API and restricted SSH gateway after transient boot failures. Recreate the runtime directory before the systemd sandbox is prepared, retain bounded restart attempts and cover a missing boot-time runtime directory in the isolated unit fixture.

## 0.5.4

- Raise inference HTTP bodies, compressed and decoded zstd bodies, and incoming client WebSocket messages/frames from 16 MiB to 128 MiB. Match the bundled nginx templates and add large-request regression coverage. Keep output buffering and retained recovery history limits unchanged.
- Release stale subscription-reset cooldowns after a fresh live usage check explicitly allows requests. Fence concurrent rejections, retain other pause sources and report any retained cooldown honestly. Add the schema-10-to-11 per-account ordering fence and reviewed migration/rollback procedure; no automatic deployment or reset-credit consumption.
- Require the reviewed [schema 10 to 11 migration](docs/cooldown-recovery-migration.md) for existing servers; the Docker updater intentionally refuses a schema mismatch. Publishing this release does not migrate deployed servers.
- Bound and resume upstream compatibility evidence reads, avoid duplicate CI runs, and cache trusted main-build Rust dependencies.

## 0.5.3

- Order inference quota observations with the shared upstream operation clock, so live limits refreshes do not suppress later HTTP/WS updates. Preserve stale-observation and credential-generation fences without a schema change.
- Revoke the previous bearer immediately when rotating an API token.
- Rename encrypted token labels in the CLI/dashboard and show decrypted labels in user-scoped usage reports, including revoked tokens without merging identical names.
- Improve privacy-safe WebSocket interruption diagnostics and label the connection type in Settings.
- Add bounded upstream compatibility automation and isolated synthetic native-client fixtures; keep first-run dashboard tests independent of GitHub availability.

## 0.5.2

- Raise the bounded opaque-context snapshot limit from 128 to 16,384 unique values so long native histories can continue before compaction. Preserve ownership proofs, account affinity and request-size limits, and avoid quadratic reference deduplication.
- Add regression coverage for long reasoning/tool histories, foreign-user rejection and the exact snapshot boundary. No database schema change is required.

## 0.5.1

- Wait for modal dismissal in terminal integration tests before sending subsequent input, preventing Escape/character races on macOS runners.

## 0.5.0

- Stop writing a context binding for every output: return authenticated user/account envelopes for opaque context, turn state and saved conversation IDs, and restore original values before upstream dispatch. Require authenticated envelopes for all opaque continuations and preserve concurrent quota-transfer forks. Remove the former raw-context fallback and prune unpaired registry rows at startup. Full transfer storage fails before replacement inference instead of interrupting ordinary output.

- Encrypt native-client token names, personal account labels and dashboard preferences with an automatically created client-held key. Add bounded user-scoped ciphertext storage, automatic migration of existing token names, and the schema-9-to-10 migration/rollback plan.
- Support mouse navigation, token actions and model-ID copying, clickable controls and EN/RU command shortcuts without transliterating text input.
- Move Settings actions inline, put Configure connection in Connection, and replace Check updates with Update when a newer version is available.
- Publish matching schema-10 native gateway and container artifacts. Existing schema-9 servers require the reviewed migration and rollback procedure.

## 0.4.0

- Configure soft per-account switching thresholds for all, short and weekly quota windows through exr, exrd and the dashboard. Prefer alternatives at or below the remaining-percentage threshold, with fallback to healthy capacity and safe context transfer before submission.
- Replace the dashboard priority toggle with numeric priority -255…255 (default 1), inheritance and operator locks. Preserve stored priorities and credentials through the explicit schema-8-to-9 migration.
- Keep switching thresholds in the account settings form, edit priority there, and hide completed weekly-activation notices from ordinary account views.
- Service upstream and client WebSocket ping/pong, detect silent pre-response peers after 90 seconds, and retire recoverable upstream sockets between requests after 30 idle seconds or five minutes of age. Preserve live slow generations and same-account context recovery.
- Correlate client and upstream WebSocket lifecycle, request timing and interruptions using content-free IDs, fixed reasons and numeric liveness counters.
- Leave interrupted inference retry and transport fallback policy to clients instead of overriding native client defaults or wrapping WebSocket interruptions as HTTP 400 errors.
- Publish schema-9 native gateway and container artifacts together. Existing schema-8 installations require the reviewed account-routing migration rather than an automatic packaging update.

## 0.3.0

- Export dedicated OpenCode V1/V2 providers with pool models, native metadata and connection settings; reuse the standalone or saved remote API URL. Matching authenticated model routes expose provider fragments.
- Forward backend request options without a static capability denylist and translate Chat output caps. Preserve backend HTTP statuses with redacted HTTP/Chat errors, resource bounds and adapter checks; enforce user ownership and account pinning for saved conversation references.
- Activate apparently inactive weekly windows with one durably guarded minimal gpt-5.6-sol request; retain nullable counters in user/model/total usage and expose the attempt status. Requires the explicit schema-7-to-8 migration plan.
- Support Ctrl-C cancellation throughout connection setup without saving edits.
- Add a visible cursor and editing within connection fields, including Unicode and long paths.
- Check remote SSH settings before saving and allow verified first-time host-key confirmation in the same terminal.
- Add source-pinned Nix flake installation and development support.
- Simplify documentation, separate client configuration from launch and provide a dedicated Docker/native server installation guide.

## 0.2.2

- Select individual models, users or API tokens with recorded usage in the dashboard; user totals include all of their tokens, while token IDs remain scoped to the authenticated user.
- Default Usage charts to reported tokens and draw clearer lines with readable upper axis limits rounded upward.
- Keep the selected item in the chart legend, including full token IDs on small terminals; reserve the combined view for total grouping.
- Show keyboard help for the current dashboard tab.
- Simplify OpenCode V1/V2 configuration to the built-in OpenAI provider, removing the optional custom plugins.

## 0.2.1

- Simplify OpenCode V1/V2 setup to the built-in OpenAI provider with a router endpoint and token; remove the custom client plugins and retain standard OpenCode retries.

- Put Linux binary installation first in the README, followed by macOS Homebrew and source builds; give shared-server deployment its own section.

## 0.2.0

- Add a binary-only macOS Homebrew tap for exr, update its checksums from release artifacts, and preserve Homebrew ownership during client updates.

- Publish versioned Linux AMD64/ARM64 container images alongside native releases.
- Make Docker Compose the primary installation, administration and update interface; bootstrap directly with the container and document the separate native SSH gateway.
- Keep the host launcher optional and change its updater to pull images, pin digests, compare the live backup schema and validate binary versions before switching.
- Preserve legacy host-network overrides and health rollback without building Rust on the operator host.

## 0.1.3

- Fix Docker updates incorrectly refusing the existing seven-migration schema; future schema changes still require a planned operator upgrade.

## 0.1.2

- Exclude generated Python bytecode from Cargo packages.

## 0.1.1

- Add usage grouping by API token in the CLI and dashboard, scoped to the authenticated user and preserving revoked-token history and unknown usage.

## 0.1.0

- Initialize the consolidated ExetRouter source history.
- Include standalone and shared routing, OAuth account pools, Responses and limited text Chat Completions.
- Include account preferences, operator policy, contextual dashboard actions and bounded 16 MiB inference requests.
- Add bounded automatic quota account failover with full-context recovery, preserved tool results and user-scoped portability for concurrent forks.
