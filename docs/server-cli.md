# Server commands

See [Model guard](model-guard.md) for per-token verification, server mappings, offline detector data and schema 24 rollback.

`exrd` hosts the model API. `exr` is its user-facing client and also has an independent standalone mode. Use `exrd --help` or subcommand `--help` for the installed version.

## Inference traffic

```sh
exr traffic --since 24h --by transport
exr traffic --since 7d --by reason --json
exrd traffic --since 1h --by user --json
```

`exr` shows your attempts. The local operator command `exrd` reads all users directly from the database. Choose `1h`, `24h` (default), `7d` or `30d`. Group by `transport` (client → upstream), `mode`, `reason`, `compression`, `status`, `application`, `user`, `token`, `account`, `session` or `model`. Reports return at most 500 groups, largest estimated outbound first, and flag truncation. Session groups use the session, thread or cache header, falling back to the WebSocket connection or unknown. Applications are inferred from known user-agent prefixes.

Directions are relative to the router. `client_in` and `client_encoded` count decoded and encoded HTTP bodies or WebSocket text. `client_out` counts HTTP body bytes consumed by the server transport and successful WebSocket text writes. `upstream_out` is serialized request payload offered for submission; `http_encoded` is the HTTP body after optional Zstandard encoding. A failed submission may have transmitted less. `upstream_in` counts HTTP body chunks or decoded WebSocket text. `ws_tcp_out` and `ws_tcp_in` count upstream socket writes and reads during active turns, including framing and TLS where enabled. They exclude handshakes and idle time. `deflate` indicates negotiation. Read-ahead can shift bytes between adjacent turns.

`estimated_out` adds `client_out`, `http_encoded` and `ws_tcp_out` across measured attempts. Compare with host counters over the same window. HTTP headers, proxy compression, network overhead, idle traffic and other services can make totals differ. Do not treat this estimate as billed egress. JSON `efficiency` includes decimal MB per million known input tokens, client bytes per known output token, delta, replay and socket reuse fractions, and the ratio of upstream request payload to encoded HTTP plus WebSocket TCP bytes. Missing token observations can inflate per-token estimates. A missing or zero denominator yields null.

`full` includes first turns and client-provided full histories, which cannot reliably be distinguished. `delta` uses an upstream previous response ID. `replay` covers expanded deltas and quota resubmissions. `retry_payload` and `failed_payload` are overlapping subsets of upstream payload. The original client upload is counted once. `reused` counts turns using an already used upstream socket; `sockets` counts socket attempts. Token totals include known usage on measured rows only.

The report covers client inference usage rows. Background jobs, OAuth refreshes and model catalog reads are excluded, including during quota failover. If local admission blocks a replacement, the original attempt retains the bytes of its refusal sent to the client. A measured response still contributes client bytes to `estimated_out` when no upstream submission started.

Compare `measured` with `attempts`: pre-upgrade rows, local refusals, active responses, abrupt shutdown and a full database queue can leave attempts unmeasured. Traffic snapshots are best effort and independent of billing and usage finalization. They are retained with the usage rows.

### Schema 25 and rollback

Stop writers, verify a private snapshot and rehearse on a copy before upgrading all writers together. Migration 025 adds `inference_traffic` without rewriting usage. Check `PRAGMA user_version`, `integrity_check`, `foreign_key_check` and usage totals before reopening. For rollback before new writes restore the snapshot with the matching binaries. After writes, stop writers, back up schema 25 and review offline: for a database with exactly this migration over schema 24, retain the additive table, set `PRAGMA user_version=24` in a transaction, verify integrity and foreign keys, then use the matching schema 24 binaries. Re-upgrade preserves snapshots. Follow earlier rollback steps separately.

## Configure paths once

Save `/etc/exetrouter/config.json` (or `~/.config/exrd/config.json` for a user-owned installation):

```json
{
  "db": "/var/lib/exetrouter/exetrouter.sqlite",
  "key": "/run/exetrouter/hmac.key",
  "oauth_key": "/run/exetrouter/oauth.key",
  "control_socket": "/run/exetrouter/control.sock",
  "gateway_uid": 10003,
  "listen": "127.0.0.1:8787"
}
```

Replace paths and gateway UID with your installation. Only paths/settings belong here; private key material stays in protected files. Saved paths must be absolute. Config must be a regular file, not writable by group or others. CLI path flags override saved settings. `--config PATH` or `EXRD_CONFIG` selects another profile; explicit profiles must exist.

Then commands are short:

```sh
exrd admin user-list
exrd admin oauth list
exrd serve
```

The command still needs permission to its private state. In native deployment, execute as the service UID (`sudo -u exetrouter exrd admin user-list`). Config cannot grant filesystem access. In Docker deployment use `docker compose exec -T exrd exrd admin user-list`. An optional host launcher provides the shorter `exrd admin user-list` form and uses `sudo` for Docker access if needed. The SSH gateway never gets Docker privileges.

Without saved config, local development defaults to files in the working directory. `init` refuses to overwrite existing state. In deployed services, runtime keys are delivered privately by systemd or the Compose credentials helper.

## Commands and purpose

| Command | Purpose |
| --- | --- |
| `init` | Initialize fresh private database and independent bearer/OAuth keys |
| `serve` | Run loopback model API and authenticated Unix management socket |
| `admin user-create NAME` | Create a user scope for API tokens and public SSH keys |
| `admin user-list` | List local users/IDs |
| `admin ssh-key-add --user-id ID --public-key-file PATH` | Register an Ed25519 public key for one user |
| `admin ssh-key-list` | Inspect public key bindings |
| `admin ssh-key-revoke ID` | Immediately deny this management identity |
| `admin ssh-authorized-keys --gateway-bin PATH` | Export restricted forced-command lines for dedicated sshd |
| `admin oauth add --device` | Browser sign-in; save encrypted upstream credentials |
| `admin oauth reauth ID --device` | Reauthorize the same upstream account |
| `admin oauth list` | Show account email and state without tokens (`email` is null when unavailable in the saved credentials) |
| `admin oauth reset ACCOUNT` | Inspect and confirm one reset credit by local account ID or exact email (interactive only) |
| `admin oauth policy ID --enabled false` | Reversibly deactivate routing for all users |
| `admin oauth policy ID --enabled true` | Activate routing (OAuth must remain healthy) |
| `admin oauth policy ID --locked true` | Preserve the operator lock marker for older clients and rollback; personal availability changes are no longer supported |
| `admin oauth disable ID` | Reversibly deactivate routing for everyone; retain OAuth state and set the legacy lock marker |
| `admin oauth enable ID` | Reactivate routing while preserving the operator lock |
| `admin oauth platform resources [codex] [platform]` | Show or immediately set which upstream resources may serve new requests; choose either or both |
| `admin backup create --to PATH` | Snapshot live SQLite state and both keys |
| `admin backup verify --from PATH` | Verify private snapshot integrity/decryptability offline |
| `admin backup restore --from PATH --to PATH` | Restore into a fresh private directory |
| `gateway --identity ID` | Internal restricted SSH bridge; not an interactive admin command |

Reports use readable text by default and `--json` for scripts. Secrets and OAuth login are excluded from JSON. Exporting `authorized_keys` is intentionally machine-readable text. User API-token creation belongs to interactive `exr`; secrets go directly to the clipboard.

`serve --gateway-uid` is required unless saved in config. Service/gateway UIDs must differ; same-UID mode is only for local tests. Wildcard listening is rejected unless `--allow-container-listen` is explicitly selected for an isolated container with loopback-published ingress. Never expose it directly to the Internet.

Set `exrd serve --generations-per-user 100` to allow up to 100 simultaneous generations per user, shared by that user's tokens. The default is 12. The server-wide generation limit is 64 unless the configured per-user value is higher, in which case both limits match. Apply the flag in the service's launch command and restart. `--websockets-per-user` remains independent; neither flag changes upstream subscription quotas. Use `exr doctor --json` to check the effective limits.

Use `exrd serve --websockets-global 1000 --websockets-per-user 100` to allow 1,000 simultaneous downstream WebSockets in total and 100 per user. Defaults are 64 and 12. Both limits must be positive, and the per-user limit cannot exceed the global limit. If you lower the global limit below 12, set the per-user limit too. These limits count open sockets, including idle ones.

Account policy controls availability and activation locks only. Priorities, switching thresholds and routine expiring-reset redemption are automatic; old manual routing/redemption mutations through management still fail explicitly. Read [automatic selection](account-pool.md#ranking-and-switching) and the explicit [schema 11 to 12 migration](automatic-routing-migration.md) before deployment. Historical routing overrides remain stored only for rollback.

For an [interactive local reset](cli.md#interactive-local-reset), run `sudo -u exetrouter exrd admin oauth reset ACCOUNT` with access to the configured state in a native deployment, or `sudo docker compose exec exrd exrd admin oauth reset ACCOUNT` from the deployment directory. Do not pass `-T` to Compose: confirmation requires terminal stdin and stdout. The optional Docker host launcher supports `exrd admin oauth reset ACCOUNT` from an interactive terminal. This action is not available through the restricted SSH gateway.

The separate [routing resources policy](platform-api.md#select-routing-resources)
applies server-wide and leaves account availability and credentials intact. With
both resources enabled, Codex still takes precedence for shared models.

Fast requests are disabled by default, even when clients select Fast. Set `"fast_mode": true` in the saved server config, or use `exrd serve --fast-mode true` (and `--fast-mode false` to override a saved setting). A token owner can override either global value with `exr token fast-mode TOKEN_ID on|off|inherit`; `inherit` clears the override. `exr token show TOKEN_ID --json` exposes the nullable `fast_mode` preference, not a credential. Rotation preserves the preference. Changes take effect on the next request, including subsequent generations on an open WebSocket. Standalone defaults off and supports per-token overrides. Deploying this change upgrades schema 14 to 15; see [migration notes](fast-mode-migration.md).

`exr token disable TOKEN_ID` temporarily suspends a token; `exr token enable TOKEN_ID` restores the same secret. OpenCode Desktop Tokens actions offer the same toggle and per-token Fast overrides. Existing HTTP requests may finish, but new requests and further generations on open WebSockets must authenticate again and fail while disabled (a rejected WebSocket closes; reconnect after enabling). Revocation remains permanent. Token-list/show JSON includes `disabled`; rotation preserves it. A disabled token cannot issue new requests even if its Fast override is on.

## Update the software

`exrd update --check [--json]` reads the public release version without opening state or contacting OpenAI. `exrd update` replaces a standard native binary or delegates through the optional Docker host launcher. Native services need a restart; Docker uses snapshot/schema/gateway checks and health rollback. Updates are local operator actions, unavailable through the restricted gateway. See [update methods](installation.md#updates) and [Compose procedure](../deploy/docker/README.md#updates-with-compose).
