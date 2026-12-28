# ExetRouter server plugin for OpenCode V2

This source-only package registers the **ExetRouter** provider, keeps the model
picker in sync with the authenticated router catalog, and supplies session
account observations and optional recovery for legacy encrypted checkpoints.
It uses OpenCode's native Responses client; inference goes directly to
ExetRouter over HTTP or WebSocket. The native dashboard is the separate
[Rune plugin](../../docs/opencode-desktop.md#rune-desktop).

For [model guard](../../docs/model-guard.md), each model request carries an
`x-exetrouter-session` digest stable across compaction, restart and model changes.
Forks get distinct digests even when OpenCode shares the parent's cache key
and session headers, so terminating one conversation does not block the others.
Use Tokens in Rune or `exr` to select Default, On or Off. The server owns policy;
client headers cannot turn verification off.

Use OpenCode 2.6.7 or later and the plugin and router from the same release
for GPT-6.3 Astra **Persistent** on Codex subscriptions. Direct Platform
routes use the hosted clock available in 2.6. Persistent stays on its original
backend. The catalog omits Ultra; update saved variant selections as needed.

## Install or update

Requires Node.js 22.12+ and npm. In this directory:

```sh
npm ci --ignore-scripts --no-audit --no-fund
npm run typecheck
npm test
```

The package is not published to npm. On Nix, use
`.#exetrouter-opencode-plugin`, or the Home Manager
[`programs.opencode.exr`](../../docs/nix.md#opencode-plugin-integration) module.

Merge the local package entry into global `opencode.json(c)` on the machine
running the OpenCode server:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "plugins": [
    {
      "package": "/absolute/path/to/exetrouter/clients/opencode-desktop",
      "options": {
        "baseURL": "https://api.example.com/v1"
      }
    }
  ]
}
```

The existing package path and `exetrouter` provider ID also work when upgrading
an Electron-era installation. Keep your saved OpenCode account connection and
other global settings. `exrBinary` and `exrConfig` are accepted in older
configurations for compatibility; configure the Rune dashboard independently.
If switching from a static export, review and remove only the redundant explicit
`providers.exetrouter` configuration so old model overrides do not mask discovery.

Save a router bearer through OpenCode's **Accounts** UI, or supply
`EXETROUTER_TOKEN` to the OpenCode server's environment. Keep the bearer out
of plugin options, config files, command arguments and logs.

| Option | Default | Purpose |
| --- | --- | --- |
| `baseURL` | `http://127.0.0.1:8787/v1` | Router HTTPS `/v1` endpoint; HTTP is allowed on loopback. |
| `transport` | `websocket` | Native `websocket` or `http` transport. |
| `refreshSeconds` | `60` | Catalog refresh interval, 30–3600 seconds. |

## Behavior and verification

Select `exetrouter/<model>` in the normal model picker. The plugin does not
change the default model. Catalog refresh refuses redirects and imports only
reviewed metadata. A temporary failure can retain the previous inventory as
stale while the same endpoint and credential remain active.

Inference uses `store=false` and portable summary compaction. With the native
history hooks introduced in OpenCode 2.4.2 and a router that supports replay
tickets, a legacy encrypted checkpoint can be recovered on an eligible linked
resource. Only requests rebuilding that checkpoint send replay headers. Once
a portable summary replaces it, ordinary subscription failover applies again,
including after a restart. The session, selected model, tool settings and
prompt cache key are preserved. The plugin does not edit prompts or retry
inference. The account indicator uses a bounded, user-scoped observation of the primary response;
no inference is submitted to discover the account.

To load the packed server plugin in a stock OpenCode binary against a synthetic
loopback router, run:

```sh
EXETROUTER_OPENCODE_PLUGIN_BIN=/absolute/path/to/opencode npm test
```

This uses an isolated OpenCode profile and no real accounts. See the
[compatibility matrix](../../docs/compatibility.md) for the scope of live
inference validation.
