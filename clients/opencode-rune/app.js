const plugin = require("@opencode/plugin");
const forecast = require("./forecast");
const bridge = require("./bridge");
const native = require("./native");
function routingStatus(report) {
    const active = (report.oauth ?? {}).active_accounts;
    const pool = report.pool ?? {};
    if (report.configuration_status === "configured") {
        return "Ready";
    } else if (active === 0) {
        return "No active OAuth accounts";
    } else if (typeof active === "number" && active > 0) {
        if ((pool.cooldown_accounts ?? 0) >= active) {
            return "All accounts are paused";
        } else if ((pool.backoff_accounts ?? 0) >= active) {
            return "Upstream retry delay";
        }
    }
    return (report.catalog ?? {}).status === "stale"
        ? "Catalog refresh on next request"
        : "Setup required; check OAuth and models";
}
module.exports = plugin.defineApp((ctx) => {
    const client = native.client(ctx);
    const system = ctx.GetService("System");
    const contracts = ctx.GetService("Contracts");
    let snapshot = null;
    let snapshotRevision = null;
    let observe = forecast();
    const actions = bridge(
        client,
        (pending, revision) => {
            contracts.Provide("exetrouter-dashboard.clipboard", { pending, revision });
        },
        () => {
            return system.Now();
        },
        (revision) => {
            // A new profile can reuse the previous profile's numeric account IDs.
            observe = forecast();
            contracts.Provide("exetrouter-dashboard.profile-revision", { revision });
            contracts.Provide("exetrouter-dashboard.snapshot", {
                report: snapshot,
                stale: true,
                profileChanged: true,
            });
        },
        (generation) => {
            contracts.Provide("exetrouter-dashboard.token-generation", { generation });
        },
    );
    contracts.Provide("exetrouter-dashboard.actions", actions);
    let firstUpdate = true;
    let refreshing = false;
    function refresh() {
        if (refreshing) {
            return;
        }
        refreshing = true;
        if (snapshot == null) {
            contracts.Provide("exetrouter-dashboard.snapshot", { loading: true });
        }
        task.spawn(async () => {
            const revision = actions.revision();
            const root = await client.read(["doctor", "--json"]);
            // A failed remote Doctor call returns an envelope with server: null.
            const report = root && Object.hasOwn(root, "server") ? root.server : root;
            const sameProfile = revision === actions.revision();
            const valid = sameProfile && report != null && typeof report === "object" && report.schema_version === 1;
            if (valid) {
                // Publish only dashboard fields, never the complete doctor payload.
                const accounts = [];
                for (const row of report.quota_accounts ||
                    (report.quota && [{ label: "Account 1", quota: report.quota }]) ||
                    []) {
                    const quota = row.quota ?? {};
                    accounts.push({
                        id: row.id,
                        label: row.label,
                        key: row.observation_key,
                        windows: quota.windows || [],
                        quotaStatus: quota.status,
                        chatgptCredits: quota.chatgpt_credits,
                        cooldown: quota.cooldown_until,
                        cooldownSource: quota.cooldown_source,
                        history: row.quota_history,
                        preference: row.preference,
                        refreshFailed: typeof row.refresh_error === "string",
                        subscription: row.subscription,
                        weeklyCapacity: row.weekly_capacity_multiplier,
                        guard: row.model_guard,
                        credits: row.reset_credits,
                        routing: row.routing,
                        clients: row.clients,
                        forecasts: row.quota_forecast,
                        budget: row.platform && row.platform.budget,
                        platform: row.platform != null,
                        platformEnabled: row.platform?.inference_enabled !== false,
                        platformRefreshFailed: row.platform != null && (!!row.platform.refresh_error || !!row.platform.budget?.stale),
                        reset: row.automatic_reset && row.automatic_reset.status,
                        activation: row.weekly_activation,
                    });
                }
                if (typeof report.checked_at === "number") {
                    observe(accounts, report.checked_at);
                }
                snapshot = {
                    accounts,
                    limits: report.limits ?? {},
                    checked: report.checked_at,
                    version: report.version,
                    // Older exr versions forward capabilities but omit unfamiliar fields.
                    // An explicit null means the server knows the field but not the plan.
                    weeklyCapacity:
                        report.capabilities?.weekly_capacity === 1 &&
                        accounts.some((account) => account.weeklyCapacity !== undefined),
                    status: routingStatus(report),
                };
                snapshotRevision = revision;
            }
            contracts.Provide("exetrouter-dashboard.snapshot", {
                report: snapshot,
                stale: !valid,
                profileChanged: snapshotRevision != null && snapshotRevision !== actions.revision(),
            });
            refreshing = false;
            if (firstUpdate) {
                firstUpdate = false;
                const [release, reason] = await client.update();
                contracts.Provide("exetrouter-dashboard.release", { report: release, error: reason });
            }
        });
    }
    contracts.Provide("exetrouter-dashboard.refresh", { run: refresh });
    task.spawn(async () => {
        while (true) {
            refresh();
            await task.wait(30);
        }
    });
});
