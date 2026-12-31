# ExetRouter for OpenCode Desktop

OpenCode 2.6.0 uses Rune for its native desktop interface. ExetRouter has two
optional components:

- The [server plugin](../clients/opencode-desktop/README.md) provides dynamic
  model discovery, portable compaction, legacy history recovery, and account
  observations. Install it where the OpenCode server runs, including for remote
  OpenCode sessions. [Static configuration export](compatibility.md#opencode-setup)
  is also supported for inference without a plugin.
- The **ExetRouter Dashboard** is a native Rune plugin for macOS and Linux,
  with Overview, Usage, Tokens, Models and Settings. Install it where the
  desktop app runs. It reads the saved local `exr` profile; the server plugin
  is only needed for dynamic model discovery and the per-chat quota indicator.

## Rune Desktop

Install `exr` and `exetrouter-rune.zip` from the same
[ExetRouter release](https://github.com/mocki-toki/exetrouter/releases).
Use v0.13.1 or later with OpenCode 2.6.0: the dashboard declares the `process`
permission so OpenCode can run `exr`. Verify the ZIP against `SHA256SUMS`, then
extract its `exetrouter-dashboard/` folder into `plugins/` in OpenCode Desktop's
data directory:

| Host | Data directory |
| --- | --- |
| macOS, stable | `~/Library/Application Support/rune-opencode.stable` |
| macOS, dev | `~/Library/Application Support/rune-opencode` |
| Linux, stable | `${XDG_DATA_HOME:-$HOME/.local/share}/rune-opencode.stable` |
| Linux, dev | `${XDG_DATA_HOME:-$HOME/.local/share}/rune-opencode` |

With Nix, [install the packaged dashboard](nix.md#rune-desktop-dashboard)
and matching `exr` instead of extracting the ZIP.

For a source installation, copy `plugin.toml` and the JavaScript files from
`clients/opencode-rune/` into `plugins/exetrouter-dashboard/`.

In **Settings → Extensions → Plugins**, reload **ExetRouter Dashboard** and
approve its permission to run local programs. Open it with **Open ExetRouter
Dashboard** in the command palette or **ExetRouter Dashboard** in the side
panel menu. OpenCode may ask for approval again after the plugin's files change.

### Upgrade from Electron

Keep the existing server plugin registration and OpenCode account connection.
Update the server plugin's source or Nix package; it no longer builds or
exports an Electron bundle. Install the Rune dashboard separately in the
target channel's data directory. Its selected tab and usage filters are saved
by Rune. The previous plugin's `exrBinary` and `exrConfig` options no longer
control the dashboard; map them to `EXR_RUNE_BINARY` and `EXR_CONFIG` in the
desktop app's environment if using a custom executable or profile.

The dashboard looks for `exr` in this order:

1. `EXR_RUNE_BINARY` in the desktop app's environment.
2. `plugin-data/exetrouter-dashboard/bin/exr` under the same desktop data directory.
3. `exr` on the desktop app's `PATH`.
4. `~/.local/bin/exr`.

A source installation can build `exr` with
`cargo build --release --locked --bin exr` and install the executable in that
private `plugin-data` directory. Keep the directory private and the file
executable. See [Nix integration](nix.md#opencode-plugin-integration) for using a
managed profile.

### Dashboard behavior

- **Overview:** compact rings show the remaining percentage in the center.
  Weekly comes first in cards, account details and history legends, followed
  by the shorter window when present.
  The reset time or estimated Platform balance and budget appear beside the ring.
  An empty ring means zero; unknown values have no ring. The dashboard shows
  up to two bars for enabled accounts with current readings. **Weekly** weights each
  account's remaining percentage and [current pace](quota-history.md#history-based-depletion-forecasts)
  by its [weekly capacity multiplier](account-pool.md#weekly-capacity). Accounts
  with unknown capacity keep their individual readings. If none have known
  capacity, the Weekly bar is hidden. With an older `exr` or server that cannot
  report multipliers, the dashboard uses monthly plan prices and assumes $20
  for an unknown price. The time below the bar estimates how long the combined
  reserve would last. **Platform API** shows
  estimated remaining funds divided by the combined budget.
  Five-hour limits, credits and resets stay on individual cards. ChatGPT Credits
  are estimated at $10 per 250 credits and rounded down to whole dollars. A
  positive balance below $1 reads `<$1`; empty balances are hidden. The same conversion applies
  in account details. These estimates have no effect on billing or routing.
  When an included window runs out and Platform is disabled, absent or estimated
  empty, the dashboard highlights the remaining usable credits in bold red.
  With no reported usable credits either, the card dims until the last exhausted
  window resets, keeping the reset count at full contrast. Unknown or delayed
  Platform funds do not count as zero.
  The account chevron opens limit history and
  subscription details. A failed remote report retains the previous observation
  marked stale. An unavailable Platform estimate is shown as unknown.
- **Usage:** filter by period and group, select a metric, and page through prior
  intervals. The USD metric is a [standard API estimate](usage-pricing.md).
  In charts, use the pointer or the arrow, Home and End keys to inspect intervals.
  Escape clears the cursor.
- **Tokens:** view and manage tokens for the authenticated native profile.
  Issuance and rotation use the native clipboard. One failed copy can be
  retried without issuing or rotating again. A remote OpenCode session cannot
  submit local profile mutations.
- **Models:** browse or search the profile's model catalog and copy model IDs.
- **Settings:** configure the local native profile, manage its standalone
  accounts, and check `exr` updates. The startup update check respects
  `EXR_NO_UPDATE_CHECK`.

Both plugin halves use the same local `exr` lookup. The app half reads passive
`exr doctor --json` reports and owns the shared `exr desktop` stdio bridge.
The bridge uses the native client for SSH identity and host verification,
profile storage and clipboard access. Account and token actions are bound to
the profile revision that supplied the displayed data. Reports stay in memory;
the GUI store contains only the selected tab and usage filters. No public
management endpoint or inference is used to load the dashboard.

The composer's quota indicator follows the chat's last confirmed route.
Regular requests show the pool's remaining **Weekly** quota. Platform API
requests show the pool's estimated **Platform API** funds remaining. Both use
the Overview calculation rounded to a whole percentage and show `Unknown`
when the snapshot is stale or no eligible readings are available.
It stays hidden until the chat's last confirmed account
matches the local profile. Hover to identify that account or click for its details.

For GPT-6.3 Astra, update the server plugin and router together, then choose
**persistent**. On Codex subscriptions (including shared models), OpenCode
2.6.7 or later supplies the instructions, deadline and time reminders when
the pool supports the mode. Direct Platform routes use the public Responses
deadline and hosted clock in OpenCode 2.6. Switching back to an ordinary
effort ends the client-managed budget. Refresh old static exports to remove
Ultra. See [Persistent reasoning and routing](openai-api.md#responses-input-and-compaction).

ExetRouter's [MCP image tools](mcp.md) remain available. The removed Electron
image renderer is not part of the Rune dashboard.

Run `python3 scripts/test-rune-plugin.py` with Node.js on `PATH` to exercise the
Rune entrypoints in a synthetic offline host.
