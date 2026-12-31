updateCheckFailure = startupFailure;
modules.app(ctx);
await flush();
modules.init(windowContext(registrations));
await flush();
if (startupFailure) {
    await click("Settings");
    let message =
        startupFailure === "disabled" ? "Update check disabled by EXR_NO_UPDATE_CHECK." : "Update check unavailable.";
    assert(find(render(), message), "Missing startup notice: " + message);
    assert(!find(render(), "Install update"));
    let checks = 0;
    for (const args of requests) {
        if (args[3] === "update") {
            checks += 1;
        }
    }
    assert(checks === 1, "Opening Settings must reuse the startup check");
    console.log("PASS Rune startup: " + (message + " Settings shows notice without manual check or Install update."));
    return;
}
assert(registrations.Command && registrations.MenuItem);
{
    const header = () => assert(findKey(render(), "router-header"));
    const [mark, copy] = header().children;
    assert(mark.kind === "image" && mark.props.image === "fixture-logo" && mark.props.fit === "contain");
    assert(copy.kind === "col" && find(copy.children[0], "Updated just now"));
    assert(find(copy.children[1], "Generations 1/12 · WebSockets 2/8"));
    for (const status of ["loading", "failed"]) {
        logoStatus = status;
        assert(header().children.length === 1 && find(header(), "Generations 1/12 · WebSockets 2/8"));
    }
    logoStatus = "loaded";
    assert(header().children[0].kind === "image" && logoLoads === 1);
}
console.log("PASS Rune Overview: one logo per window, status and limits share a header even if the image fails");
for (const label of [
    "Pro $100",
    "2 resets",
    "Weekly quota remaining: 34%",
    "5-hour quota remaining: 13%",
    "Platform API quota remaining: 98%",
]) {
    assert(find(render(), label), label);
}
function meterGrid(node) {
    if (node.props?.cols && find(node, "5-hour")) return node;
    for (const child of node.children || []) {
        const grid = meterGrid(child);
        if (grid) return grid;
    }
}
function textOpacity(node, text, opacity = 1) {
    const current = opacity * (node.props?.opacity ?? 1);
    if (node.text === text) return current;
    for (const child of node.children || []) {
        const found = textOpacity(child, text, current);
        if (found != null) return found;
    }
}
function checkCenteredPercent(node, text, size) {
    const [ring, overlay] = node.children;
    assert(node.props.w === size && node.props.h === size && ring.props.size === size && ring.kind === "progressCircle");
    assert(overlay.props.center && ["top", "bottom", "left", "right"].every((side) => overlay.props.pin[side] === 0));
    const value = assert(find(overlay, text));
    assert(value.props.noWrap && value.props.tabular && value.props.color === ring.props.progress);
    assert(value.props.weight >= 700);
}
for (const [width, columns] of [[330, 1], [407, 1], [408, 2], [480, 2], [600, 3], [720, 3]]) {
    registrations.width = width;
    const grid = assert(meterGrid(render()));
    assert(grid.props.cols === columns && grid.children.length === 3);
    const expected = [
        ["Weekly", 34, "status-warning"],
        ["5-hour", 13, "status-danger"],
        ["Platform API", 98, "status-success"],
    ];
    for (const [index, [label, remaining, tone]] of expected.entries()) {
        const meter = grid.children[index];
        const ring = assert(find(meter, `${label} quota remaining: ${remaining}%`), `${label} at position ${index}`);
        assert(ring.kind === "progressCircle" && ring.props.percentage === remaining);
        assert(ring.props.appearance === "compact" && ring.props.progress === tone);
        assert(find(meter, label));
        checkCenteredPercent(meter.children[0], `${remaining}%`, 36);
        assert(!find(meter.children[1], `${remaining}%`) && !find(meter, "left"));
    }
}
registrations.width = 520;
console.log("PASS Rune Overview: Weekly leads the quota rings across one to three columns");
assert(
    registrations.ComposerPill.show({ sessionId: session.id, directory: session.directory }).label ===
        "Weekly 34%",
);
assert(!registrations.ComposerPill.show({ sessionId: "unrelated", directory: session.directory }));
let originalSession = session;
function pill(forSession) {
    return registrations.ComposerPill.show({ sessionId: forSession.id, directory: forSession.directory });
}
session = { id: "second-session", directory: "/other-workspace", serverId: "local", messagesVersion: 1 };
accountReadDelay = 1;
services.Sessions.RoutedChanged.Fire();
await flush();
assert(!pill(originalSession) && !pill(session));
function platformEvent(serverId, directory, sessionId) {
    accountEvents.Fire({
        serverId,
        data: {
            location: { directory },
            data: { sessionID: sessionId, account: { key: "synthetic-key", resource: "platform" } },
        },
    });
}
platformEvent("other-server", session.directory, session.id);
platformEvent(session.serverId, originalSession.directory, session.id);
platformEvent(session.serverId, session.directory, originalSession.id);
assert(!pill(session));
platformEvent(session.serverId, session.directory, session.id);
assert(pill(session).label === "Platform API 98%" && !pill(originalSession));
await advance(1);
assert(pill(session).label === "Platform API 98%", "Late RPC replaced a newer routed-session event");
accountReadDelay = null;
accountEvents.Fire({
    serverId: session.serverId,
    data: { sessionID: session.id, account: { key: "wrong-scope" } },
});
await flush();
assert(pill(session).label === "Weekly 34%", "Unscoped event must re-read the routed workspace");
platformEvent(session.serverId, session.directory, session.id);
let doctor = fixtures.doctor;
let platform = doctor.server.quota_accounts[0].platform;
doctorUnavailable = true;
await click("Refresh router snapshot");
assert(find(render(), "Connection unavailable. The last snapshot, if shown, is historical."));
assert(find(render(), "Synthetic account") && !find(render(), "No accounts reported"));
assert(pill(session).label === "Platform API Unknown");
doctorUnavailable = false;
platform.refresh_error = "synthetic refresh failure";
await click("Refresh router snapshot");
assert(pill(session).label === "Platform API Unknown");
platform.refresh_error = null;
doctor.server.checked_at = NOW - 60;
await click("Refresh router snapshot");
assert(pill(session).label === "Platform API Unknown");
doctor.server.checked_at = NOW;
fixtures.doctor = doctor.server;
await click("Refresh router snapshot");
assert(pill(session).label === "Platform API 98%", "A valid standalone report must restore the pill");
fixtures.doctor = doctor;
const firstWindow = doctor.server.quota_accounts[0].quota.windows[0];
const originalRemaining = firstWindow.remaining_percent;
const originalBudget = platform.budget;
const quotaFixture = doctor.server.quota_accounts[0].quota;
quotaFixture.chatgpt_credits = { balance: 19.85679575, has_credits: true, unlimited: false, observed_at: NOW };
firstWindow.remaining_percent = 100;
await click("Refresh router snapshot");
assert(find(render(), "ChatGPT Credits: <$1") && find(render(), "2 resets"));
assert(!find(render(), "ChatGPT Credits: 19.85679575"));
assert(find(render(), "5-hour quota remaining: 100%").props.percentage === 100);
checkCenteredPercent(meterGrid(render()).children[1].children[0], "100%", 36);
await click("View Synthetic account details");
assert(find(registrations.Dialog.render(view), "ChatGPT Credits: <$1"));
await click("Done");
quotaFixture.chatgpt_credits.observed_at -= 60;
firstWindow.remaining_percent = 16.2;
await click("Refresh router snapshot");
assert(find(render(), "ChatGPT Credits: <$1 · historical"));
assert(!find(findKey(render(), "pool-summary"), "Credits"));
assert(find(render(), "5-hour quota remaining: 16.2%").props.percentage === 16.2);
checkCenteredPercent(meterGrid(render()).children[1].children[0], "16.2%", 36);
quotaFixture.chatgpt_credits.observed_at = NOW;
for (const [balance, label] of [[0.75, "<$1"], [25, "$1"], [49.99, "$1"], [250, "$10"], [null, "available"]]) {
    quotaFixture.chatgpt_credits.balance = balance;
    await click("Refresh router snapshot");
    assert(find(render(), `ChatGPT Credits: ${label}`));
}
quotaFixture.chatgpt_credits.balance = 0;
await click("Refresh router snapshot");
await click("View Synthetic account details");
assert(!JSON.stringify(render()).includes("ChatGPT Credits"));
await click("Done");
delete quotaFixture.chatgpt_credits;
firstWindow.remaining_percent = originalRemaining;
console.log("PASS Rune Overview: ChatGPT Credits use whole USD in cards and details; empty balances stay hidden");
platform.budget = { initial_usd_nanos: 200e9, remaining_usd_nanos: 32.46e9, stale: false, through_utc: NOW, reset_at: NOW + 86400 };
await click("Refresh router snapshot");
assert(pill(session).label === "Platform API 16%" && find(render(), "$32.46 / $200"));
assert(find(render(), "Platform API quota remaining: 16%").props.percentage === 16.23);
checkCenteredPercent(meterGrid(render()).children[2].children[0], "16%", 36);
console.log("PASS Rune Overview: Platform rounds the displayed percentage only, preserving the arc and dollar amounts");
platform.budget.remaining_usd_nanos = 90e9;
await click("Refresh router snapshot");
assert(pill(session).label === "Platform API 45%" && find(render(), "$90 / $200"));
platform.budget.stale = true;
await click("Refresh router snapshot");
assert(pill(session).label === "Platform API Unknown", "Historical funds stay out of pool capacity");
assert(find(render(), "$90 / $200"));
platform.budget.remaining_usd_nanos = null;
await click("Refresh router snapshot");
assert(pill(session).label === "Platform API Unknown");
platform.budget = originalBudget;
const platformRemaining = platform.budget.remaining_usd_nanos;
firstWindow.remaining_percent = 0;
platform.budget.remaining_usd_nanos = 0;
await click("Refresh router snapshot");
assert(find(render(), "5-hour quota remaining: 0%") && find(render(), "Platform API quota remaining: 0%"));
assert(find(render(), "Platform API quota remaining: 0%").props.percentage === 0);
checkCenteredPercent(meterGrid(render()).children[2].children[0], "0%", 36);
assert(pill(session).label === "Platform API 0%");
{
    const account = doctor.server.quota_accounts[0];
    const weekly = quotaFixture.windows[1];
    const shortReset = NOW + 600, weeklyReset = NOW + 7200;
    const vacation = () => findKey(render(), "vacation");
    assert(find(vacation(), "On vacation · reset time unknown"));
    firstWindow.reset_at = shortReset;
    weekly.reset_at = weeklyReset;
    await click("Refresh router snapshot");
    assert(vacation().props.rotate < 0 && find(vacation(), `On vacation until ${shortReset * 1000}`));
    assert(vacation().props.role === "status");
    assert(textOpacity(render(), "Synthetic account") < 1 && textOpacity(render(), "5-hour") < 1);
    assert(textOpacity(render(), "2 resets") === 1, "Vacation must leave the reset count at full opacity");
    assert(textOpacity(render(), `On vacation until ${shortReset * 1000}`) === 1);
    quotaFixture.cooldown_until = NOW + 900;
    await click("Refresh router snapshot");
    assert(find(vacation(), `On vacation until ${(NOW + 900) * 1000}`));
    delete quotaFixture.cooldown_until;
    await click("View Synthetic account details");
    assert(registrations.dialogOpen === "account-details");
    await click("Done");
    weekly.remaining_percent = 0;
    await click("Refresh router snapshot");
    assert(find(vacation(), `On vacation until ${weeklyReset * 1000}`));
    firstWindow.remaining_percent = 63;
    delete account.platform;
    await click("Refresh router snapshot");
    assert(find(vacation(), `On vacation until ${weeklyReset * 1000}`));
    const c = { balance: 19.85679575, has_credits: true, observed_at: NOW };
    quotaFixture.chatgpt_credits = c;
    await click("Refresh router snapshot");
    const creditLabel = () => find(render(), "ChatGPT Credits: <$1");
    const meters = meterGrid(render()).children;
    assert(!vacation() && creditLabel().props.color === "status-danger" && creditLabel().props.weight === 700);
    assert(find(meters[0], "Weekly") && meters[0].props.opacity < 1);
    assert(find(meters[1], "5-hour") && meters[1].props.opacity === 1);
    assert(textOpacity(render(), "2 resets") === 1);
    c.spend_blocked = true;
    await click("Refresh router snapshot");
    assert(vacation() && find(render(), "ChatGPT Credits: <$1 · spending limit reached"));
    c.spend_blocked = false;
    c.observed_at = NOW - 60;
    await click("Refresh router snapshot");
    assert(!vacation() && find(render(), "ChatGPT Credits: <$1 · historical").props.color !== "status-danger");
    c.observed_at = NOW;
    account.platform = platform;
    platform.budget.remaining_usd_nanos = 1;
    await click("Refresh router snapshot");
    assert(!vacation() && creditLabel().props.color !== "status-danger", "A rounded 0% still has Platform funds");
    platform.inference_enabled = false;
    await click("Refresh router snapshot");
    assert(creditLabel().props.color === "status-danger");
    delete platform.inference_enabled;
    delete quotaFixture.chatgpt_credits;
    platform.budget.remaining_usd_nanos = null;
    await click("Refresh router snapshot");
    assert(!vacation());
    platform.budget.remaining_usd_nanos = 0;
    platform.budget.stale = true;
    await click("Refresh router snapshot");
    assert(!vacation());
    delete platform.budget.stale;
    weekly.reset_at = NOW;
    await click("Refresh router snapshot");
    assert(!vacation());
    weekly.reset_at = weeklyReset;
    weekly.observed_at = NOW - 60;
    await click("Refresh router snapshot");
    assert(!vacation());
    weekly.observed_at = NOW;
    weekly.remaining_percent = 34;
    delete weekly.reset_at;
    delete firstWindow.reset_at;
}
console.log("PASS Rune availability: latest exhausted reset, credits-only emphasis, unknown and stale capacity");
firstWindow.remaining_percent = originalRemaining;
platform.budget.remaining_usd_nanos = platformRemaining;
await click("Refresh router snapshot");
{
    const accounts = doctor.server.quota_accounts;
    const copy = JSON.parse(JSON.stringify(accounts[0]));
    copy.id = 2;
    copy.quota.windows = [{ ...quotaFixture.windows[1], remaining_percent: 66 }];
    copy.platform.budget.initial_usd_nanos = 4e9;
    copy.platform.budget.remaining_usd_nanos = 1.02e9;
    copy.quota.chatgpt_credits = quotaFixture.chatgpt_credits = { balance: 14, has_credits: true, observed_at: NOW };
    accounts.push(copy, { ...copy, id: 3, preference: { enabled: false } });
    await click("Refresh router snapshot");
    const summary = assert(findKey(render(), "pool-summary"));
    assert(summary.props.cols === 2 && summary.children.length === 2);
    assert(!summary.props.fill && !summary.props.border && summary.props.gap > 0);
    for (const card of summary.children) {
        assert(card.props.fill === "surface-1" && card.props.border === "border-weak" && card.props.pad > 0);
    }
    assert(!find(summary, "5-hour avg") && !find(summary, "Credits") && !find(summary, "Resets"));
    assert(find(render(), "5-hour quota remaining: 13%"));
    const [left, right] = summary.children;
    assert(!find(left, "2 accounts") && !find(left, "Weekly avg") && find(left, "Weekly"));
    assert(find(left, "Pace unavailable") && find(left, "50%").props.weight === 700);
    assert(find(left, "Weekly remaining: 50%").children[0].props.w === "50%");
    assert(find(right, "$2 / $5") && find(right, "40%").props.weight === 700);
    assert(find(right, "Platform API remaining: 40%").children[0].props.w === "40%");
    assert(pill(session).label === "Platform API 40%");
    services.Sessions.RoutedChanged.Fire();
    await flush();
    assert(pill(session).label === "Weekly 50%");
    registrations.width = 300;
    assert(findKey(render(), "pool-summary").props.cols === 1);
    registrations.width = 520;
    const originalWeek = quotaFixture.windows[1];
    const first = { ...originalWeek, kind: "secondary", reset_at: NOW + 6 * 86400, used_percent: 66 };
    const second = { ...first, used_percent: 34, remaining_percent: 66 };
    quotaFixture.windows[1] = first;
    copy.quota.windows = [second];
    accounts[0].quota_forecast = [{ ...first, current: { percent_per_hour: 2, limit_at: NOW + 17 * 3600 } }];
    copy.quota_forecast = [{ ...second, current: { percent_per_hour: 3, limit_at: NOW + 22 * 3600 } }];
    const weeklyBar = () => findKey(render(), "pool-summary").children[0];
    await click("Refresh router snapshot");
    assert(find(weeklyBar(), "~20h left"), "Combined pace must use both rates, not the mean of account deadlines");
    assert(find(render(), "~17h left") && find(render(), "~22h left"));
    await click("View Synthetic account details");
    assert(find(registrations.Dialog.render(view), "~17h left"));
    await click("Done");
    accounts[0].weekly_capacity_multiplier = 20;
    await click("Refresh router snapshot");
    // Both remaining quota and burn rate use the same reported capacity.
    assert(find(weeklyBar(), "35.5%") && find(weeklyBar(), "~17h left"));
    assert(pill(session).label === "Weekly 36%");
    copy.weekly_capacity_multiplier = null;
    await click("Refresh router snapshot");
    assert(find(weeklyBar(), "34%") && find(render(), "~22h left"));
    accounts[0].weekly_capacity_multiplier = null;
    accounts[2].weekly_capacity_multiplier = null;
    await click("Refresh router snapshot");
    assert(pill(session).label === "Weekly Unknown");
    assert(!find(findKey(render(), "pool-summary"), "Weekly"));
    const subscription = accounts[0].subscription;
    const copySubscription = copy.subscription;
    accounts[0].subscription = { plan_usd: 200 };
    copy.subscription = { plan_usd: 20 };
    // A current exr re-encodes an older server's missing multipliers as null.
    delete doctor.server.capabilities.weekly_capacity;
    await click("Refresh router snapshot");
    assert(weeklyBar().props.help.includes("weighted by plan price"));
    assert(find(weeklyBar(), "36.9%") && find(weeklyBar(), "~18h left"));
    // An older exr forwards the capability but drops every multiplier field.
    doctor.server.capabilities.weekly_capacity = 1;
    for (const account of accounts) delete account.weekly_capacity_multiplier;
    delete copy.subscription;
    await click("Refresh router snapshot");
    assert(weeklyBar().props.help.includes("weighted by plan price"));
    assert(find(weeklyBar(), "36.9%") && find(weeklyBar(), "~18h left"));
    accounts[0].subscription = subscription;
    copy.subscription = copySubscription;
    accounts[0].weekly_capacity_multiplier = copy.weekly_capacity_multiplier = 1;
    accounts[2].weekly_capacity_multiplier = 1;
    copy.quota_forecast[0].current_status = "quota_unchanged";
    await click("Refresh router snapshot");
    assert(find(weeklyBar(), "~2d 2h left"), "Idle weekly capacity remains in the pool");
    first.reset_at = NOW + 3600;
    accounts[0].quota_forecast = [{ ...first, current: { percent_per_hour: 2, limit_at: null } }];
    await click("Refresh router snapshot");
    assert(find(weeklyBar(), "~2d 2h of usage") && !find(render(), "~17h left"));
    accounts[0].quota_forecast[0].current_valid_until = NOW;
    await click("Refresh router snapshot");
    assert(find(weeklyBar(), "Pace unavailable"));
    quotaFixture.windows[1] = originalWeek;
    delete accounts[0].quota_forecast;
    console.log("PASS Rune Weekly: aggregate time uses active rates and idle reserves, with expiry and reset-first handling");
    doctorUnavailable = true;
    await click("Refresh router snapshot");
    assert(!findKey(render(), "pool-summary"));
    doctorUnavailable = false;
    accounts.length = 1;
    delete quotaFixture.chatgpt_credits;
    await click("Refresh router snapshot");
}
console.log("PASS Rune pool: capacity-weighted Weekly percentage and pace, legacy client/server fallback and separate Platform balance");
console.log("PASS Rune Overview: exhausted quota and Platform balance display 0%, not Unknown");
console.log(
    "PASS Rune Doctor: nonzero remote server:null retains the snapshot; stale or failed Platform quota is Unknown",
);
session = originalSession;
accountReadDelay = null;
services.Sessions.RoutedChanged.Fire();
await flush();
assert(pill(session).label === "Weekly 34%");
console.log(
    "PASS Rune session indicator: route switch clears old quota; only matching event applies; late RPC cannot overwrite it",
);
await click("View Synthetic account details");
assert(registrations.dialogOpen === "account-details");
assert(find(render(), "Limit history"));
{
    const [weekly, short, api] = meterGrid(registrations.Dialog.render(view)).children;
    assert(find(weekly, "Weekly") && find(short, "5-hour") && find(api, "Platform API"));
}
let historyEnd = NOW + 600;
fixtures["quota-history"].from_utc = NOW - 3600;
fixtures["quota-history"].to_utc = historyEnd;
fixtures["quota-history"].interval_seconds = 600;
fixtures["quota-history"].points.unshift({ kind: "primary", window_minutes: 300, hour: NOW, used_percent: 28 });
await click("Done");
await click("View Synthetic account details");
function inspectHistory(key = "End") {
    const inspector = assert(findKey(render(), "chart-inspector"), "Missing history plot");
    inspector.props.onKey({ keyName: key });
    return assert(findKey(render(), "chart-tooltip"), "No inspection tooltip");
}
assert(find(inspectHistory(), "88%"));
{
    const tooltip = findKey(render(), "chart-tooltip").children[1];
    assert(find(tooltip.children[1], "Weekly") && find(tooltip.children[1], "88%"));
    assert(find(tooltip.children[2], "5-hour") && find(tooltip.children[2], "72%"));
    assert(lastSvg.includes("#aaa3e6") && lastSvg.includes("#84becb"), "History lines keep distinct colors");
    fixtures["quota-history"].points.shift();
}
console.log("PASS Rune account details and limit history: Weekly precedes 5-hour regardless of report order");
assert(requests[requests.length - 1].includes("7d"), "Limit history must default to seven days");
let historyWarning = "Could not load limit history. Check your exr profile and connection.";
function checkHistoryCursor(expected) {
    let args = requests[requests.length - 1];
    let position = args.indexOf("--before") + 1;
    assert(args[3] === "quota-history" && args[4] === "1" && args.includes("7d"));
    assert((position ? Number(args[position]) : null) === expected);
}
historyUnavailable = true;
await click("Previous limit history interval");
checkHistoryCursor(historyEnd - 7 * 86400);
assert(find(render(), historyWarning) && !find(render(), "88%"));
await click("Previous limit history interval");
checkHistoryCursor(historyEnd - 14 * 86400);
await click("Next limit history interval");
checkHistoryCursor(historyEnd - 7 * 86400);
historyUnavailable = false;
await click("Next limit history interval");
checkHistoryCursor(null);
assert(find(render(), "Next limit history interval").props.disabled && !find(render(), historyWarning));
assert(find(inspectHistory(), "88%"));
console.log(
    "PASS Rune Overview: failed quota-history pages advance by seven days; Next returns to latest and clears the warning",
);
let fetchedHistory = fixtures["quota-history"];
fetchedHistory.points[0].observed_at = NOW + 20;
let accountFixture = fixtures.doctor.server.quota_accounts[0];
let savedHistory = {
    from_utc: fetchedHistory.from_utc,
    to_utc: fetchedHistory.to_utc,
    points: [{ kind: "weekly", window_minutes: 10080, hour: NOW, observed_at: NOW + 40, used_percent: 77 }],
};
accountFixture.quota_history = savedHistory;
async function reloadHistory() {
    await click("Done");
    await click("Refresh router snapshot");
    await click("View Synthetic account details");
}
let originalSubscription = accountFixture.subscription;
accountFixture.model_guard = {
    spent_percent: 0.7,
    budget_percent: 2,
    models: [
        { model: "target", status: "downgraded", expires_at: NOW + 720, observed_at: NOW - 180,
          predicted_model: "fallback", confidence: 0.9999, investigated: 2, terminated: 1, verified: 1, inconclusive: 0 },
        { model: "expired", status: "verified", expires_at: NOW - 1 },
    ],
};
await click("Done");
await click("Refresh router snapshot");
assert(find(render(), "Downgraded · 12m"));
await click("View Synthetic account details");
assert(find(render(), "Model guard") && find(render(), "fallback") && find(render(), "99.99%"));
assert(find(render(), "Terminated") && find(render(), "Estimated weekly probes: 0.70% / 2.00%"));
assert(!find(render(), "expired · Codex"));
accountFixture.model_guard.models[0].expires_at = NOW - 1;
await reloadHistory();
assert(find(render(), "Downgraded · recheck due"));
delete accountFixture.model_guard;
accountFixture.subscription = { plan_usd: 100, billing_day: 31 };
await reloadHistory();
assert(find(render(), "Subscription & billing"));
assert(find(render(), "Subscription price") && find(render(), "$100/month"));
assert(find(render(), "Billing day") && find(render(), "31 of every month"));
accountFixture.subscription = {};
await reloadHistory();
assert(find(render(), "Subscription price"));
assert(find(render(), "Billing day"));
accountFixture.subscription = null;
await reloadHistory();
assert(!find(render(), "Subscription & billing"));
assert(!find(render(), "Subscription price") && !find(render(), "Billing day"));
accountFixture.subscription = originalSubscription;
console.log("PASS Rune Overview: subscription price, billing day, unknown fields, and absent section match Electron");
let originalPlatform = accountFixture.platform;
accountFixture.platform = {
    refresh_error: "fixture refresh detail",
    budget: { initial_usd_nanos: 10e9, remaining_usd_nanos: 7.47e9, stale: true },
    costs: { spent_usd_nanos: 9000000000 },
    key: { state: "expired" },
};
await reloadHistory();
const platformHelp = "Historical estimate · costs through Unknown · resets Unknown";
const historicalMeter = assert(find(registrations.Dialog.render(view), platformHelp));
assert(historicalMeter.props.help === platformHelp && find(historicalMeter, "$7.47 / $10"));
const delayedRing = assert(find(historicalMeter, "Platform API quota remaining: 75% · historical"));
assert(delayedRing.props.progress === "text-muted");
checkCenteredPercent(historicalMeter.children[0], "75%", 42);
assert(!find(render(), "Platform refresh failed"));
assert(!find(render(), "fixture refresh detail"));
assert(!find(render(), "Organization costs: $9 · Through Unknown"));
assert(!find(render(), "Key: expired · Expires Unknown"));
accountFixture.platform.budget.remaining_usd_nanos = null;
await reloadHistory();
assert(find(render(), "Platform API quota remaining: Unknown · historical") && find(render(), "— / $10"));
assert(find(render(), "Platform API quota remaining: Unknown · historical").kind !== "progressCircle");
accountFixture.platform = originalPlatform;
await click("Refresh router snapshot");
const refreshedMeter = registrations.Dialog.render(view);
assert(find(refreshedMeter, "Platform API quota remaining: 98%") && !find(render(), platformHelp));
console.log("PASS Rune Overview: Platform marks stale estimates on the meter and recovers in the open dialog");
await click("Done");
accountFixture.clients = {
    count: 2,
    scope: "server",
    observed_at: NOW - 60,
    truncated: true,
    rows: [
        { name: "exrp1:fixture", id: "client-a", in_flight: 2, last_request_at: NOW - 65 },
        { name: "Fixture client", id: "client-b", in_flight: 0 },
    ],
};
await click("Refresh router snapshot");
await click("View Synthetic account details");
assert(find(render(), "Clients · 2"));
assert(find(render(), "Recently active tokens across all users"));
assert(find(render(), "This activity snapshot is historical."));
for (const label of [
    "Label unavailable",
    "client-a",
    `Last request 1m ago · ${(NOW - 65) * 1000}`,
    "2 running",
    "Fixture client",
    "client-b",
    "Last request Unknown · Unknown",
    "Idle",
])
    assert(find(render(), label), label);
assert(!find(render(), "exrp1:fixture"));
assert(find(render(), "Showing up to 128 tokens, running requests first."));
accountFixture.clients = { count: 0, observed_at: NOW };
await reloadHistory();
assert(find(render(), "Your recently active tokens") && find(render(), "No recent inference requests."));
assert(!find(render(), "This activity snapshot is historical."));
{
    const empty = assert(find(render(), "Recently active API tokens"));
    assert(empty.children.length === 1 && find(empty, "0 clients"), "No activity dot with zero clients");
    accountFixture.clients.count = 1;
    await click("Refresh router snapshot");
    const active = assert(find(render(), "Recently active API tokens"));
    assert(find(active, "1 client") && active.children[0].props.fill === "status-success");
    doctorUnavailable = true;
    await click("Refresh router snapshot");
    assert(find(render(), "Historical client activity").children[0].props.fill === "text-faint");
    doctorUnavailable = false;
}
console.log("PASS Rune activity: only fresh nonzero client counts have a green dot");
accountFixture.clients = null;
await reloadHistory();
assert(find(render(), "Client activity is not available on this server."));
await click("Done");
console.log(
    "PASS Rune Overview: client activity shows scope, freshness, age, running state, and empty or unavailable data",
);
let routing = { reason: "reset_expiring", observed_at: NOW - 1, valid_until: NOW + 30 };
accountFixture.routing = routing;
accountFixture.quota.cooldown_until = NOW + 90;
accountFixture.quota.cooldown_source = "upstream";
async function checkRoutingHelp(expected) {
    await click("Refresh router snapshot");
    assert(find(render(), "Priority"));
    let priority = assert(find(render(), expected));
    assert(priority.props && priority.props.help === expected, "Incorrect routing freshness tooltip");
}
await checkRoutingHelp("Expiring reset credit");
let pause = assert(find(render(), "Paused until " + String((NOW + 90) * 1000)));
assert(pause.props.help === "Cooldown source: upstream");
routing.valid_until = NOW;
await checkRoutingHelp("Expiring reset credit · historical");
routing.valid_until = null;
routing.observed_at = NOW - 60;
await checkRoutingHelp("Expiring reset credit · historical");
accountFixture.preference = { enabled: false };
await click("Refresh router snapshot");
assert(!find(render(), "Priority"));
let reportFixture = fixtures.doctor.server;
reportFixture.version = "v0.12.2";
reportFixture.checked_at = NOW;
reportFixture.configuration_status = "configured";
await click("Refresh router snapshot");
const configuredHeader = assert(findKey(render(), "router-header"));
assert(find(configuredHeader, "ExetRouter v0.12.2") && !find(configuredHeader, "Ready"));
let freshSnapshot = assert(find(render(), "Updated just now"));
assert(
    freshSnapshot.props.help ===
        "Snapshot " + (String(NOW * 1000) + ". Public API readiness and inference are not checked."),
);
reportFixture.configuration_status = null;
for (const stateFixture of [
    [0, { cooldown_accounts: 2 }, "stale", "No active OAuth accounts"],
    [2, { cooldown_accounts: 2, backoff_accounts: 2 }, "stale", "All accounts are paused"],
    [2, { backoff_accounts: 2 }, "stale", "Upstream retry delay"],
    [2, [], "stale", "Catalog refresh on next request"],
    [2, [], "current", "Setup required; check OAuth and models"],
]) {
    reportFixture.oauth = { active_accounts: stateFixture[0] };
    reportFixture.pool = stateFixture[1];
    reportFixture.catalog = { status: stateFixture[2] };
    await click("Refresh router snapshot");
    assert(find(render(), "ExetRouter v0.12.2 · " + stateFixture[3]));
}
for (const timestamp of [NOW - 60, NOW + 1]) {
    reportFixture.checked_at = timestamp;
    await click("Refresh router snapshot");
    assert(find(render(), "Cached snapshot") && !find(render(), "Updated just now"));
}
reportFixture.checked_at = NOW;
[reportFixture.oauth, reportFixture.pool, reportFixture.catalog] = [null, null, null];
[routing.best, routing.observed_at] = [true, NOW - 1];
async function checkBest(help) {
    await click("Refresh router snapshot");
    const title = assert(findKey(render(), "account-heading"));
    if (help) {
        assert(find(title.children[0], "Synthetic account"));
        const best = title.children[1];
        assert(find(best, "Best") && best.props.fill === "status-success-bg" && best.props.h === 16);
        assert(best.props.help === help, "Incorrect Best recommendation tooltip");
        assert(!find(title, "Pro $100") && find(render(), "Pro $100"), "Plan stays on its own line");
    } else {
        assert(!find(render(), "Best"), "Ineligible account shows Best");
    }
}
accountFixture.preference = null;
await checkBest("Best candidate for new dialogs");
reportFixture.schema_version = 0;
await checkBest("Last reported Best recommendation · cached snapshot");
assert(find(render(), "ExetRouter v0.12.2 · cached snapshot"));
assert(find(render(), "Connection unavailable. The last snapshot, if shown, is historical."));
console.log("PASS Rune Overview: routing status precedence, snapshot age and refresh-failure fallback match Electron");
reportFixture.schema_version = 1;
reportFixture.checked_at = NOW - 65;
routing.observed_at = NOW - 66;
await checkBest("Last reported Best recommendation · cached snapshot");
reportFixture.checked_at = NOW;
await checkBest(null);
routing.observed_at = NOW - 1;
accountFixture.preference = { enabled: false };
await checkBest(null);
console.log("PASS Rune Overview: Best matches fresh and cached recommendations and excludes ineligible accounts");
[accountFixture.preference, accountFixture.routing] = [null, null];
[accountFixture.quota.cooldown_until, accountFixture.quota.cooldown_source] = [null, null];
await click("Refresh router snapshot");
await click("View Synthetic account details");
console.log(
    "PASS Rune Overview: Priority distinguishes fresh, expired and aged routing; cooldown identifies its source",
);
await reloadHistory();
let snapshotRow = "23%",
    fetchedRow = "88%";
assert(
    find(inspectHistory(), snapshotRow) && !find(render(), fetchedRow),
    "Newer snapshot must win at equal interval end",
);
savedHistory.points[0].observed_at = NOW + 10;
await reloadHistory();
assert(find(inspectHistory(), fetchedRow) && !find(render(), snapshotRow));
savedHistory.to_utc += 3600;
await reloadHistory();
assert(find(inspectHistory(), fetchedRow) && !find(render(), snapshotRow), "Later end alone must not win");
assert(find(render(), fetchedRow) && !find(render(), snapshotRow), "Later end alone must not win");
console.log(
    "PASS Rune Overview: equal-end quota history prefers newer observation; later end cannot override older observation",
);
let historyStart = Math.floor(NOW / 3600) * 3600;
let historyStep = 3600;
fetchedHistory.from_utc = historyStart;
fetchedHistory.to_utc = historyStart + 2 * historyStep;
fetchedHistory.interval_seconds = historyStep;
fetchedHistory.points[0].hour = historyStart;
savedHistory.points[0].hour = historyStart;
savedHistory.points[0].observed_at = NOW + 40;
let cycleBudget = accountFixture.platform.budget;
cycleBudget.cycle_start = historyStart;
fetchedHistory.platform_budget = {
    cycle_start: historyStart,
    initial_usd_nanos: cycleBudget.initial_usd_nanos,
    through_bucket: historyStart,
    points: [{ hour: historyStart, remaining_percent: 59.7 }],
};
async function checkPlatformHistory(from, to, step, expectBalance) {
    [savedHistory.from_utc, savedHistory.to_utc, savedHistory.interval_seconds] = [from, to, step];
    await reloadHistory();
    const inspector = assert(findKey(render(), "chart-inspector"));
    inspector.props.onKey({ keyName: "Home" });
    if (from < historyStart) findKey(render(), "chart-inspector").props.onKey({ keyName: "ArrowRight" });
    const tooltip = assert(findKey(render(), "chart-tooltip"));
    assert(find(tooltip, "23%"), "Snapshot must win before testing Platform history");
    assert(!!find(tooltip, "60%") === expectBalance, `Unexpected Platform history at ${from}..${to} step ${step}`);
    assert(lastSvg.includes("#d2b47d") === expectBalance);
}
let historyTo = fetchedHistory.to_utc;
await checkPlatformHistory(historyStart, historyTo, historyStep, true);
await checkPlatformHistory(historyStart - historyStep, historyTo, historyStep, false);
await checkPlatformHistory(historyStart, historyTo + historyStep, historyStep, false);
await checkPlatformHistory(historyStart, historyTo, 600, false);
console.log(
    "PASS Rune Overview: selected snapshot plots fetched Platform balance only when start, end and interval all match",
);
accountFixture.quota_history = null;
await click("Done");
await click("Usage");
function findKey(node, key) {
    if (node.props && node.props.key === key) {
        return node;
    }
    for (const child of node.children || []) {
        let found = findKey(child, key);
        if (found) {
            return found;
        }
    }
}
{
    let dashboard = render();
    let navigation = assert(findKey(dashboard, "dashboard-navigation"));
    assert(find(navigation, "Usage").props.selected);
    assert(findKey(dashboard, "dashboard-Usage").props.scrollY);
    assert(find(navigation, "Refresh router snapshot").kind === "iconButton");
    assert(find(navigation, "Update available"));
    assert(!findKey(dashboard, "dashboard-footer"));
    assert(findKey(dashboard, "dashboard-Usage").props.px === 24);
    registrations.width = 330;
    const narrow = render();
    assert(findKey(narrow, "dashboard-Usage").props.px === 16 && findKey(narrow, "dashboard-tabs").props.scrollX);
    find(narrow, "Usage").props.onKey({ keyName: "Home" });
    await flush();
    assert(focusedControl === "dashboard-tabs-Overview" && find(render(), "Overview").props.selected);
    find(render(), "Overview").props.onKey({ keyName: "ArrowRight" });
    await flush();
    assert(focusedControl === "dashboard-tabs-Usage" && find(render(), "Usage").props.selected);
    registrations.width = 520;
    console.log("PASS Rune layout: responsive scrollable tabs, keyboard selection, update dot and toolbar refresh");
}
function checkUsageStat(id, title, description, value) {
    const stat = assert(findKey(render(), id));
    assert(find(stat, title) && find(stat, description) && find(stat, value), title + " " + value);
}
async function pickOption(key, value) {
    const group = assert(findKey(render(), key), key);
    if (group.props.menuTrigger) {
        await group.props.onPress();
        const option = assert(
            registrations.lastMenu.items.find((item) => item.title.toLowerCase() === value.toLowerCase()),
            value,
        );
        registrations.menuPick = option.id;
        await group.props.onPress();
    } else {
        const option = assert(findKey(group, key + "-" + value), value);
        option.props.onPress();
    }
    await flush();
}
await pickOption("usage-metric", "requests");
assert(find(render(), "total") && find(render(), "7 requests"));
await click("Previous usage interval");
assert(requests[requests.length - 1].includes("--before"));
await click("Next usage interval");
let alpha = {
    name: "alpha",
    total_tokens: 9,
    input_tokens: 6,
    output_tokens: 3,
    requests: 4,
    estimated_usd: 0.3,
    unpriced_requests: 0,
};
let beta = { name: "beta", total_tokens: 4, output_tokens: 4, requests: 2, unpriced_requests: 2 };
fixtures.usage = { from_utc: NOW - 240, to_utc: NOW, rows: [beta, alpha], timeline: [] };
for (let i = 1; i <= 4; i++) {
    fixtures.usage.timeline.push({
        from_utc: NOW - 300 + i * 60,
        rows: [
            { name: "alpha", input_tokens: i, requests: i },
            { name: "beta", output_tokens: i === 2 ? null : i, requests: 0 },
        ],
    });
}
await pickOption("usage-group", "model");
await pickOption("usage-metric", "total_tokens");
checkUsageStat("usage-requests", "Requests", "All groups", "6");
checkUsageStat("usage-reported-tokens", "Reported tokens", "Input + output", "13");
checkUsageStat("usage-estimate", "API equivalent", "2 requests not priced", "$0.30");
await pickOption("usage-series", "beta");
checkUsageStat("usage-requests", "Requests", "Selected group", "2");
checkUsageStat("usage-reported-tokens", "Reported tokens", "Input + output", "4");
checkUsageStat("usage-estimate", "API equivalent", "2 requests not priced", "—");
await pickOption("usage-series", "All groups");
checkUsageStat("usage-requests", "Requests", "All groups", "6");
console.log("PASS Rune Usage: summary follows group selection and preserves unknown USD");
function paths() {
    render();
    let found = [];
    for (const [, d, color] of lastSvg.matchAll(/<path d="([^"]+)" fill="none" stroke="([^"]+)"/g)) {
        found.push({ d: d, color: color });
    }
    return found;
}
function moveCursor(nx) {
    findKey(render(), "chart-surface").props.onPointerMove({ nx });
}
function checkTooltip(time, ...labels) {
    const tooltip = assert(findKey(render(), "chart-tooltip"), "No activity tooltip");
    assert(find(tooltip, typeof time === "number" ? String(time * 1000) : time), `Missing time ${time}`);
    for (const label of labels) assert(find(tooltip, label), label);
}
let panel = render();
let surface = assert(findKey(panel, "chart-surface"));
assert(!surface.props.focusable, "The pointer surface should not add a Tab stop");
surface.props.onPointerDown({ nx: 0 });
assert(focusedControl === "chart-inspector");
checkTooltip(NOW - 240, "beta", "1 tokens", "alpha");
let inspector = assert(findKey(render(), "chart-inspector"));
assert(inspector.props.focusable && inspector.props.keys.includes("ArrowRight"));
inspector.props.onKey({ keyName: "ArrowRight" });
checkTooltip(NOW - 180, "beta", "Unknown tokens", "alpha", "2 tokens");
let usageFixture = fixtures.usage;
usageFixture.from_utc += 15;
usageFixture.to_utc += 15;
for (const bucket of usageFixture.timeline) {
    bucket.from_utc += 15;
}
await click("Refresh router snapshot");
checkTooltip(NOW - 165, "beta", "Unknown tokens", "alpha", "2 tokens");
for (const bucket of usageFixture.timeline) {
    bucket.from_utc -= 15;
}
usageFixture.from_utc -= 15;
usageFixture.to_utc -= 15;
await click("Refresh router snapshot");
console.log("PASS Rune Usage: rolling refresh retains bucket index and reads values at the shifted timestamp");
inspector.props.onKey({ keyName: "Escape" });
assert(!findKey(render(), "chart-tooltip"));
console.log("PASS Rune Usage: pointer and arrow callbacks update interval marker and values; Escape clears selection");
moveCursor(0);
moveCursor(0.33);
checkTooltip(NOW - 180, "beta", "Unknown tokens", "alpha", "2 tokens");
findKey(render(), "chart-inspector").props.onHover({ entered: false });
assert(!findKey(render(), "chart-tooltip"));
console.log("PASS Rune Usage: pointer leave clears the cursor and tooltip after moving between intervals");
inspector.props.onKey({ keyName: "Home" });
checkTooltip(NOW - 240, "alpha", "beta");
ctx.FocusChanged.Fire(false);
assert(!findKey(render(), "chart-tooltip"));
console.log("PASS Rune Usage: losing window focus clears keyboard-selected cursor and tooltip");
let both = paths();
assert(both.length === 2 && both[0].color !== both[1].color);
let commands = both[0].d.replace(/[^ML]/g, "");
assert(commands === "MML", "unknown bucket must restart the SVG path: " + commands);
console.log("PASS Rune Usage: unknown token count splits the rendered path (MML)");
await pickOption("usage-metric", "requests");
moveCursor(0);
checkTooltip(NOW - 240, "0 requests", "1 requests");
usageFixture.period = "24h";
usageFixture.timeline[0].to_utc = NOW - 195;
await click("Refresh router snapshot");
moveCursor(0);
checkTooltip(NOW - 195, "0 requests", "1 requests");
assert(find(render(), String((NOW - 240) * 1000)), "Time tick should still show the bucket start");
usageFixture.period = null;
usageFixture.timeline[0].to_utc = null;
await click("Refresh router snapshot");
console.log("PASS Rune Usage: hourly tooltip uses the reported bucket end while the tick and cursor stay at the start");
await pickOption("usage-metric", "total_tokens");
console.log("PASS Rune Usage: tooltips show requests and tokens, including unknown token counts");
await pickOption("usage-series", "alpha");
let single = paths();
assert(single.length === 1 && single[0].color === both[1].color, "selection changed Usage series color");
fixtures.usage.rows = [alpha, beta];
await click("Refresh router snapshot");
await pickOption("usage-series", "All groups");
let sorted = paths();
assert(sorted[0].color === both[1].color && sorted[1].color === both[0].color, "ranking changed Usage series colors");
console.log("PASS Rune Usage: distinct series colors survive selection and reordered report");
fixtures.usage = {
    from_utc: NOW - 3600,
    to_utc: NOW,
    period: "24h",
    rows: [{ name: "alpha", requests: 1, input_tokens: 3550, output_tokens: 200 }],
};
fixtures.usage.timeline = [{ from_utc: NOW - 3600, to_utc: NOW, rows: fixtures.usage.rows }];
await click("Refresh router snapshot");
checkUsageStat("usage-reported-tokens", "Reported tokens", "Input + output", "3.8K");
const scaleLabels = render();
for (const tick of ["0", "1.3K", "2.5K", "3.8K", "5K"]) assert(find(scaleLabels, tick), tick);
moveCursor(0);
checkTooltip(NOW, "3,750 tokens");
console.log("PASS Rune Usage: compact summary and axis retain tenths; inspection keeps the exact count");
// Electron's 0.20 USD ceiling puts 0, 0.10 and 0.20 at 0%, 50% and 100%.
// Rune's plot spans y=187 (baseline) to y=3 (top).
fixtures.usage = {
    from_utc: NOW - 180,
    to_utc: NOW,
    rows: [{ name: "alpha", estimated_usd: 0.3 }],
    timeline: [],
};
for (const [i, usd] of [0, 0.1, 0.2].entries()) {
    fixtures.usage.timeline.push({
        from_utc: NOW - 180 + i * 60,
        rows: [{ name: "alpha", estimated_usd: usd }],
    });
}
await click("Refresh router snapshot");
await pickOption("usage-metric", "estimated_usd");
let summary = fixtures.usage.rows[0];
summary.unpriced_requests = 2;
await click("Refresh router snapshot");
checkUsageStat("usage-estimate", "API equivalent", "2 requests not priced", "$0.30");
assert(find(findKey(render(), "usage-breakdown"), "$0.30 (partial)"));
summary.estimated_usd = null;
await click("Refresh router snapshot");
checkUsageStat("usage-estimate", "API equivalent", "2 requests not priced", "—");
assert(find(findKey(render(), "usage-breakdown"), "—"));
summary.estimated_usd = 0.3;
summary.unpriced_requests = null;
console.log("PASS Rune Usage: USD summary and breakdown preserve missing and partial estimates");
let pricedBucket = fixtures.usage.timeline[1];
pricedBucket.rows[0].unpriced_requests = 0;
pricedBucket.rows[0].requests = 2;
pricedBucket.rows.push({ name: "alpha", requests: 1, unpriced_requests: 1 });
await click("Refresh router snapshot");
moveCursor(0.5);
checkTooltip(NOW - 120, "alpha", "$0.10 (partial)");
moveCursor(0);
checkTooltip(NOW - 180, "alpha", "$0");
console.log("PASS Rune Usage: unpriced requests mark the USD interval partial without changing the estimate");
function checkDollarHeights(expected) {
    let series = paths();
    assert(series.length === 1);
    let ys = [];
    for (const [, y] of series[0].d.matchAll(/[ML][\d.]+ ([\d.]+)/g)) {
        ys.push(y);
    }
    let actual = ys.join(",");
    assert(actual === expected, "USD point heights: " + (actual + ("; expected " + expected)));
}
checkDollarHeights("187.00,95.00,3.00");
for (const label of ["$0.20", "$0.15", "$0.10", "$0.05", "$0"]) {
    assert(find(render(), label), "Missing USD scale tick " + label);
}
for (const at of [NOW - 180, NOW - 120, NOW - 60]) {
    assert(find(render(), String(at * 1000)), "Missing time-axis tick");
}
assert(findKey(render(), "chart-grid").children.length === 5);
console.log("PASS Rune Usage: five USD scale ticks and grid lines; each of three buckets gets one time tick");
console.log("PASS Rune Usage: $0.20 ceiling; $0/$0.10/$0.20 SVG y = 187/95/3 (baseline/midpoint/top)");
fixtures.usage.timeline[2].rows[0].estimated_usd = 0.19;
await click("Refresh router snapshot");
checkDollarHeights("187.00,95.00,12.20");
console.log("PASS Rune Usage: $0.19 maximum rounds up to $0.20, matching Electron");
fixtures.usage.timezone = "Europe/Moscow";
await click("Refresh router snapshot");
let usageCaption = String(fixtures.usage.from_utc * 1000) + (" – " + String(NOW * 1000));
assert(find(render(), usageCaption + " · Europe/Moscow"), "Missing report timezone in Usage range caption");
fixtures.usage.timezone = null;
await click("Refresh router snapshot");
assert(find(render(), usageCaption));
console.log("PASS Rune Usage: range caption shows the report timezone; older reports keep the date range");
let usageWarning = "Could not load usage. Check your exr profile and connection.";
let cachedWarning = usageWarning + " Previous data is shown below.";
assert(find(render(), "$0.30"));
usageUnavailable = true;
await click("Refresh router snapshot");
assert(find(render(), cachedWarning), "Missing Usage refresh warning");
assert(find(render(), "$0.30"));
assert(requests[requests.length - 1].includes("model") && requests[requests.length - 1].includes("24h"));
usageUnavailable = false;
fixtures.usage.rows[0].estimated_usd = 0.4;
await click("Refresh router snapshot");
assert(find(render(), "$0.40") && !find(render(), "$0.30"));
assert(!find(render(), cachedWarning) && !find(render(), usageWarning));
async function checkUsageNavigation(button, flag, argument) {
    usageUnavailable = true;
    await click(button);
    let args = requests[requests.length - 1];
    let position = assert(args.indexOf(flag) + 1);
    if (argument) {
        assert(args[position] === argument);
    }
    assert(find(render(), cachedWarning), "Missing previous-data warning after " + button);
    assert(find(render(), "$0.40"));
    return Number(args[position]);
}
await checkUsageNavigation("7 days", "--period", "7d");
let firstBefore = await checkUsageNavigation("Previous usage interval", "--before");
let secondBefore = await checkUsageNavigation("Previous usage interval", "--before");
let week = 7 * 86400;
assert(secondBefore === firstBefore - week, "Second Previous did not move back one week");
assert(firstBefore === fixtures.usage.to_utc - week);
console.log(`PASS Rune Usage: failed Previous advances --before ${firstBefore} -> ${secondBefore} (one week)`);
console.log("PASS Rune Usage: failed period change and history navigation retain previous rows and show warning");
usageReadDelay = 1;
await click("Next usage interval");
let nextArgs = requests[requests.length - 1];
assert(nextArgs.includes("--before") && nextArgs[nextArgs.indexOf("--before") + 1] === String(firstBefore));
assert(find(render(), "Next usage interval").props.disabled, "Next is available while Usage is loading");
await advance(1);
assert(find(render(), cachedWarning) && !find(render(), "Next usage interval").props.disabled);
usageReadDelay = null;
await click("Next usage interval");
assert(!requests[requests.length - 1].includes("--before"));
assert(find(render(), "Next usage interval").props.disabled);
console.log(
    "PASS Rune Usage: Next advances one week, is disabled while loading, and drops --before at the latest interval",
);
usageUnavailable = false;
fixtures.usage.rows[0].estimated_usd = 0.5;
await click("Refresh router snapshot");
assert(find(render(), "$0.50") && !find(render(), cachedWarning) && !find(render(), usageWarning));
usageUnavailable = true;
await pickOption("usage-group", "user");
assert(find(render(), cachedWarning) && find(render(), "$0.50"));
usageUnavailable = false;
console.log(
    "PASS Rune Usage: successful retry replaces stale report and clears warning; failed grouping change retains previous rows",
);
let priceHelp =
    "Estimated with published OpenAI standard API prices per model, input/output and cached tokens; " +
    ("long-context rates apply above 272K input tokens. Not actual ChatGPT subscription spending. " +
        "Unpriced requests are excluded, not counted as $0.");
assert(find(render(), priceHelp));
await pickOption("usage-metric", "requests");
assert(!find(render(), priceHelp));
let populatedUsage = fixtures.usage;
fixtures.usage = { from_utc: NOW - 180, to_utc: NOW, rows: [], timeline: [] };
await pickOption("usage-group", "token");
assert(find(render(), "Only your API tokens are included."));
assert(
    find(render(), "No requests in this period") && find(render(), "Try a wider time period to see earlier activity."),
);
assert(find(render(), "No activity yet"));
assert(find(render(), "Activity will appear here when requests are recorded in this period."));
assert(!findKey(render(), "chart-inspector"));
fixtures.usage.rows = [{ name: "opaque-token-id", requests: 1 }];
fixtures.usage.from_utc = NOW - 3600;
fixtures.usage.timeline = [{ from_utc: NOW - 3600, rows: fixtures.usage.rows }];
await pickOption("usage-metric", "total_tokens");
await click("Refresh router snapshot");
assert(!find(render(), "No activity yet"));
assert(find(render(), "Label unavailable") && !find(render(), "opaque-token-id"));
assert(findKey(render(), "chart-inspector"), "Requests with unknown token counts should still show the chart");
console.log("PASS Rune Usage: empty activity matches Electron; unknown token counts retain the chart");
fixtures.usage.rows[0].display_name = "Fixture token";
let dailyStart = NOW - 86400;
fixtures.usage.period = "7d";
fixtures.usage.from_utc = dailyStart;
fixtures.usage.to_utc = NOW + 86400;
fixtures.usage.timeline = [
    { from_utc: dailyStart, to_utc: NOW, rows: fixtures.usage.rows },
    { from_utc: NOW, to_utc: NOW + 86400, rows: [] },
];
await click("Refresh router snapshot");
moveCursor(0);
checkTooltip("May 17", "Fixture token", "Unknown tokens");
console.log("PASS Rune Usage: daily tooltip shows only the month and day of the bucket start");
fixtures.usage.rows = [{ name: "System · Model guard", requests: 3, input_tokens: 10, output_tokens: 40 }];
fixtures.usage.timeline[0].rows = fixtures.usage.rows;
await pickOption("usage-group", "user");
moveCursor(0);
checkTooltip("May 17", "System · Model guard", "50 tokens");
fixtures.usage = populatedUsage;
await click("Refresh router snapshot");
assert(!find(render(), "Only your API tokens are included."));
await pickOption("usage-metric", "estimated_usd");
console.log("PASS Rune Usage: pricing help is limited to USD; token scope and empty interval guidance match Electron");
fixtures.models.data = [
    { id: "codex-old", capabilities: ["tools"] },
    { id: "platform-z", source: "platform", capabilities: ["image_input"] },
    {
        id: "codex-fallback",
        display_name: "Vision-Codex",
        exetrouter: { context_window: 128000 },
        platform_fallback: true,
        capabilities: ["image_input", "tools"],
    },
    { id: "platform-a", source: "platform", platform_fallback: true, capabilities: ["tools"] },
    { id: "codex-new", capabilities: ["image_input"] },
];
await click("Models");
function listRows(node) {
    if (node.kind === "virtualList") {
        return node.children;
    }
    for (const child of node.children || []) {
        let rows = listRows(child);
        if (rows) {
            return rows;
        }
    }
}
let badges = {
    ["codex-new"]: "Image input",
    ["codex-old"]: "Tools",
    ["codex-fallback"]: "Tools · Image input · Platform API fallback",
    ["platform-z"]: "Image input · Platform API",
    ["platform-a"]: "Tools · Platform API",
};
function checkModels(ids) {
    let rows = assert(listRows(render()));
    assert(rows.length === ids.length);
    for (const [i, id] of ids.entries()) {
        assert(find(rows[i], id), "unexpected model at position " + (i + (": expected " + id)));
        for (const label of badges[id].split(" · ")) assert(find(rows[i], label), "incorrect badge: " + label);
    }
}
checkModels(["codex-new", "codex-fallback", "codex-old", "platform-z", "platform-a"]);
let contextNode = find(listRows(render())[1], "128,000 token context window");
assert(find(contextNode, "128,000") && find(contextNode, "context"));
assert(
    contextNode && contextNode.props && contextNode.props.help === "128,000 token context window",
    "Missing Electron context tooltip on model context size",
);
console.log("PASS Rune Models: context size carries hover help: 128,000 token context window");
let secondModel = listRows(render())[1];
let copyModelId = assert(find(secondModel, "Copy codex-fallback ID"));
assert(copyModelId.props.help === "Copy codex-fallback ID", "Missing second model's Copy ID tooltip");
let beforeCopy = clipboardWrites.length;
copyModelId.props.onPress();
assert(clipboardWrites.length === beforeCopy + 1 && clipboardWrites[clipboardWrites.length - 1] === "codex-fallback");
console.log(
    "PASS Rune Models: second row tooltip is Copy codex-fallback ID; one System:CopyText call with codex-fallback",
);
function copyButtonAt(row) {
    let modelRow = listRows(render())[row - 1];
    return find(modelRow, "Copied") || find(modelRow, row === 1 ? "Copy codex-new ID" : "Copy codex-fallback ID");
}
let copied = copyButtonAt(2);
assert(copied.props.icon === "check" && copied.props.help === "Copied", "Missing Copied feedback");
assert(copyButtonAt(1).props.label === "Copy codex-new ID");
await advance(1);
assert(copyButtonAt(2).props.icon === "check");
copyButtonAt(2).props.onPress();
await advance(1);
assert(copyButtonAt(2).props.icon === "check", "Earlier timer cleared the latest copy");
await advance(1);
assert(copyButtonAt(2).props.icon === "copy" && copyButtonAt(2).props.help === "Copy codex-fallback ID");
console.log("PASS Rune Models: Copied feedback is row-specific and clears two seconds after the latest copy");
async function checkFailedRepeatCopy(row, label, help, id) {
    function button(text) {
        return assert(find(listRows(render())[row - 1], text), text);
    }
    let writes = clipboardWrites.length,
        errors = toastErrors.length;
    button(label).props.onPress();
    assert(clipboardWrites.length === writes + 1 && clipboardWrites[clipboardWrites.length - 1] === id);
    await advance(1);
    clipboardUnavailable = true;
    button("Copied").props.onPress();
    clipboardUnavailable = false;
    assert(clipboardWrites.length === writes + 1);
    assert(toastErrors.length === errors + 1 && toastErrors[toastErrors.length - 1] === "Could not copy to clipboard");
    assert(button("Copied").props.help === "Copied", "Failed copy cleared feedback from the successful copy");
    await advance(1);
    assert(button(label).props.help === help, "Failed copy extended the original timer");
    assert(!find(listRows(render())[row - 1], "Copied"));
}
await checkFailedRepeatCopy(2, "Copy codex-fallback ID", "Copy codex-fallback ID", "codex-fallback");
console.log("PASS Rune Models: failed repeat copy shows error and preserves the original Copied timeout");
async function checkCopyFailure(row, label, tab) {
    let beforeWrites = clipboardWrites.length,
        beforeErrors = toastErrors.length;
    clipboardUnavailable = true;
    find(listRows(render())[row - 1], label).props.onPress();
    clipboardUnavailable = false;
    assert(clipboardWrites.length === beforeWrites);
    let refreshedRow = listRows(render())[row - 1];
    assert(find(refreshedRow, label) && !find(refreshedRow, "Copied"));
    assert(
        toastErrors.length === beforeErrors + 1 &&
            toastErrors[toastErrors.length - 1] === "Could not copy to clipboard",
    );
    console.log("PASS Rune " + (tab + ": clipboard failure shows Could not copy to clipboard and no Copied feedback"));
}
await checkCopyFailure(2, "Copy codex-fallback ID", "Models");
await click("Image input");
checkModels(["codex-new", "codex-fallback", "platform-z"]);
await click("All");
let modelSearch = find(render(), "Search models").props.editor;
modelSearch.SetText("  Platform API fallback  ");
checkModels(["codex-fallback"]);
fixtures.models.data.push({ id: "search-fixture", capabilities: ["tools", "image_input"] });
badges["search-fixture"] = "Tools · Image input";
await click("Refresh router snapshot");
modelSearch.SetText("tools image input");
checkModels(["search-fixture"]);
modelSearch.SetText("image input tools");
checkModels(["codex-fallback"]);
console.log("PASS Rune Models: capability phrase follows catalog order; individual badges follow UI order");
modelSearch.SetText("");
console.log(
    "PASS Rune Models: reversed Codex then catalog-order Platform; row labels and order preserved by image-input and fallback filters",
);
let modelsWarning = "Could not load models. Check your exr profile and connection. Previous data is shown below.";
let originalModels = ["search-fixture", "codex-new", "codex-fallback", "codex-old", "platform-z", "platform-a"];
checkModels(originalModels);
assert(!find(render(), modelsWarning));
modelsUnavailable = true;
await click("Refresh router snapshot");
assert(find(render(), modelsWarning), "Missing Models refresh failure warning");
checkModels(originalModels);
modelsUnavailable = false;
fixtures.models.data = [{ id: "recovered-model", capabilities: ["tools"] }];
badges["recovered-model"] = "Tools";
await click("Refresh router snapshot");
checkModels(["recovered-model"]);
assert(!find(render(), modelsWarning));
console.log("PASS Rune Models: failed refresh warns and retains previous rows; retry replaces rows and clears warning");
async function checkEmptyList(title, description, otherTitle) {
    let panel = render();
    assert(!listRows(panel)?.length);
    assert(find(panel, title), "Missing empty-list heading: " + title);
    assert(find(panel, description) && !find(panel, otherTitle));
}
modelSearch.SetText("nonexistent-fixture-model");
await checkEmptyList(
    "No matching models",
    "Try another model name, ID or capability selection.",
    "No models available",
);
console.log("PASS Rune Models: unsuccessful search shows No matching models and search guidance");
modelSearch.KeyPressed.Fire("Escape");
assert(modelSearch.Text() === "" && focusedControl === modelSearch);
modelSearch.SetText("nonexistent-fixture-model");
await click("Clear search models");
assert(!modelSearch.Text() && focusedControl === modelSearch && listRows(render()).length);
assert(!find(render(), "Clear search models"));
console.log("PASS Rune Models: clearing a query restores the catalog and keeps search focused");
modelSearch.SetText("   ");
fixtures.models.data = [];
await click("Refresh router snapshot");
await checkEmptyList("No models available", "Refresh the catalog after connecting an account.", "No matching models");
modelSearch.SetText("");
console.log("PASS Rune Models: empty unfiltered catalog shows No models available and connection guidance");
await click("Tokens");
let beforeTokenCopy = clipboardWrites.length;
await click("Copy token ID");
assert(clipboardWrites.length === beforeTokenCopy + 1 && clipboardWrites[clipboardWrites.length - 1] === "test-token");
function hasTokenRow(node, label) {
    let [name, id, status] = label.match(/^(.*?) · (.*?) · (.+)$/)?.slice(1) ?? [];
    for (const row of listRows(node) || []) {
        if (find(row, name) && find(row, id) && find(row, status)) {
            return true;
        }
    }
    return false;
}
function tokenCopyFeedback(label, help) {
    let row = listRows(render())[0];
    assert(hasTokenRow(render(), "Synthetic token · test-token · Active"));
    let copy = assert(find(row, label), "Missing token copy feedback: " + label);
    assert(copy.props.help === help);
}
tokenCopyFeedback("Copied", "Copied");
await advance(1);
tokenCopyFeedback("Copied", "Copied");
await advance(1);
tokenCopyFeedback("Copy token ID", "Copy token ID");
assert(!find(listRows(render())[0], "Copied"));
console.log("PASS Rune Tokens: System:CopyText receives test-token once; Copied clears after two seconds");
await checkFailedRepeatCopy(1, "Copy token ID", "Copy token ID", "test-token");
console.log("PASS Rune Tokens: failed repeat copy shows error and preserves the original Copied timeout");
await checkCopyFailure(1, "Copy token ID", "Tokens");
let tokenRow = listRows(render())[0];
let created = assert(find(tokenRow, "Created Jan 22"), "Missing short Created date");
let expires = assert(find(tokenRow, "Expires Sep 10"), "Missing short Expires date");
assert(created.props.help === "Created Jan 22, 09:46 AM");
assert(expires.props.help === "Expires Sep 10, 09:20 PM");
console.log("PASS Rune Tokens: Created Jan 22 and Expires Sep 10 each carry their own full date/time tooltip");
async function checkUsed(at, label, tooltip) {
    fixtures.token[0].last_used_at = at;
    await click("Refresh router snapshot");
    let used = assert(find(listRows(render())[0], "Used " + label), "Missing Used " + label);
    assert(used.props.help === "Last used " + tooltip && used.props.focusable);
}
await checkUsed(NOW - 59, "now", "May 18, 03:32 AM");
await checkUsed(NOW - 300, "5m ago", "May 18, 03:28 AM");
await checkUsed(NOW - 3600, "1h ago", "May 18, 02:33 AM");
await checkUsed(NOW - 86400, "May 17", "May 17, 03:33 AM");
await checkUsed(NOW + 60, "May 18", "May 18, 03:34 AM");
console.log("PASS Rune Tokens: Used shows now/minutes/hours or a short date; Last used tooltip shows the timestamp");
await checkUsed(null, "Never", "Unknown");
console.log("PASS Rune Tokens: absent timestamp shows Used Never with Last used Unknown tooltip");
// Exercise the host menu boundary: the trigger publishes entries, and the host returns a picked ID.
async function tokenMenu(id, window, opener) {
    let active = window || registrations;
    let trigger = find(render(window), "Token actions");
    active.menuPick = id;
    active.lastMenu = null;
    if (opener || trigger) {
        await (opener || trigger.props.onPress)();
    }
    active.menuPick = null;
    return active.lastMenu ? active.lastMenu.items : [];
}
async function tokenActionEnabled(id, window) {
    for (const entry of await tokenMenu(null, window)) {
        if (entry.id === id) {
            return entry.enabled;
        }
    }
    return false;
}
await tokenMenu("rotate");
assert(mutations.length === 0);
await click("Cancel");
assert(mutations.length === 0);
await tokenMenu("rotate");
await click("Rotate and copy");
assert(mutations.length === 1 && mutations[0].action === "token_rotate" && mutations[0].confirmed);
assert(hasTokenRow(render(), "Synthetic token · rotated-token · Active"));
assert(!find(render(), "test-token"));
console.log("PASS Rune Tokens: rotation replaces the old token ID before further actions");
await click("Settings");
assert(mutations[1].action === "profile");
for (const failure of ["unavailable", "disabled"]) {
    updateCheckFailure = null;
    await click("Check updates");
    assert(find(render(), "Install update"));
    updateCheckFailure = failure;
    await click("Check updates");
    let message =
        failure === "disabled" ? "Update check disabled by EXR_NO_UPDATE_CHECK." : "Update check unavailable.";
    assert(find(render(), message), message);
    assert(!find(render(), "Install update") && !find(render(), "exr 0.0.1 → 0.0.2"));
    console.log("PASS Rune Settings: " + (message + " Stale release and install action hidden."));
}
updateCheckFailure = null;
await click("Check updates");
assert(find(render(), "Install update") && !find(render(), "Update check disabled by EXR_NO_UPDATE_CHECK."));
let beforeInstall = mutations.length;
await click("Install update");
await click("Cancel");
assert(mutations.length === beforeInstall && find(render(), "exr 0.0.1 → 0.0.2"));
await click("Install update");
assert(mutations.length === beforeInstall);
await click("Install update");
const installs = mutations.slice(beforeInstall).filter((input) => input.action === "update_install");
assert(installs.length === 1 && installs[0].confirmed);
assert(find(render(), "You're up to date") && find(render(), "exr 0.0.2"));
assert(!find(render(), "Update available"));
assert(!find(render(), "Install update"));
console.log(
    "PASS Rune Settings: cancel sends nothing; confirm sends one update_install(confirmed=true); updated status and installed version displayed",
);
function findSetting(node, title, description) {
    if (node.kind === "settingsRow" && node.props.title === title && node.props.description === description) {
        return node;
    }
    for (const child of node.children || []) {
        let setting = findSetting(child, title, description);
        if (setting) {
            return setting;
        }
    }
}
let originalDestination = "operator@old.example.test:2222";
let standaloneLifetime =
    "The standalone API runs while this desktop bridge is open. " +
    "An attached exr serve remains running when it closes.";
assert(findSetting(render(), "Remote Server", originalDestination));
assert(!find(render(), "No accounts yet") && !find(render(), "Add an account to get started."));
assert(!find(render(), standaloneLifetime));
for (const action of ["Add account", "Check login", "Cancel login"]) {
    assert(!find(render(), action), "Remote profile exposes " + action);
}
function findEditor(node, label) {
    if (node.kind === "field" && node.props.label === label) return node.props.editor;
    for (const child of node.children || []) {
        const editor = findEditor(child, label);
        if (editor) return editor;
    }
}
async function editConnection() {
    await click("Configure");
    let host = findEditor(render(), "SSH host");
    let port = findEditor(render(), "SSH port");
    assert(host.Text() === "old.example.test" && port.Text() === "2222");
    host.SetText("new.example.test");
    port.SetText("2203");
}
let beforeEdit = mutations.length;
await click("Configure");
assert(findEditor(render(), "SSH host") && !findEditor(render(), "Private state directory"));
await pickOption("connection-mode", "standalone");
assert(findEditor(render(), "Loopback listen address") && findEditor(render(), "Private state directory"));
assert(!findEditor(render(), "SSH host") && !findEditor(render(), "Private key path"));
await pickOption("connection-mode", "remote");
assert(findEditor(render(), "SSH host").Text() === "old.example.test");
await click("Cancel");
assert(mutations.length === beforeEdit);
console.log("PASS Rune layout: native connection selector reveals only relevant fields and preserves the draft");
await editConnection();
assert(registrations.dialogOpen === "dashboard-action" && find(render(), "Configure connection"));
findEditor(render(), "SSH port").SetText("65536");
assert(find(render(), "Save connection").props.disabled);
await click("Cancel");
assert(!registrations.dialogOpen);
assert(mutations.length === beforeEdit && findSetting(render(), "Remote Server", originalDestination));
await editConnection();
await click("Save connection");
assert(mutations.length === beforeEdit + 1);
let configure = mutations[beforeEdit];
assert(configure.action === "configure" && configure.confirmed === true);
let connection = configure.connection;
assert(connection.host === "new.example.test" && connection.port === 2203);
assert(connection.mode === "remote" && connection.ssh_user === "operator" && connection.identity === "fixture-key");
assert(
    connection.listen === "127.0.0.1:8888" && connection.state_dir === "fixture-state" && connection.api_url == null,
);
assert(
    successes.includes("Changes applied") && findSetting(render(), "Remote Server", "operator@new.example.test:2203"),
);
assert(findSetting(render(), "SSH host", "new.example.test") && findSetting(render(), "Port", "2203"));
console.log(
    "PASS Rune Settings: cancel sends nothing; confirm sends one configure with host and numeric port; saved profile displayed",
);
localWindow = false;
await click("Tokens");
assert(!find(render(), "Token actions"));
const remoteWarning = "Local exr profile. This is not the remote OpenCode server's router configuration.";
assert(find(render(), remoteWarning) && !find(findKey(render(), "dashboard-Tokens"), remoteWarning));
await click("Settings");
assert(mutations.length === beforeEdit + 1);
console.log(
    "PASS five tabs, account quotas, matching session, history, usage paging, model filters, token confirmation, local-only native actions",
);
localWindow = true;
await click("Tokens");
savedConnection.mode = "standalone";
await click("Settings");
assert(find(render(), "Profile changed. Refresh to manage the current profile."));
await click("Refresh router snapshot");
assert(findSetting(render(), "Standalone", "127.0.0.1:8888"));
assert(!find(render(), "No accounts yet") && !find(render(), "Add an account to get started."));
let populatedAccounts = loginAccounts;
loginAccounts = [];
await click("Refresh router snapshot");
assert(find(render(), "No accounts yet") && find(render(), "Add an account to get started."));
assert(find(render(), "Add account"));
loginAccounts = populatedAccounts;
await click("Refresh router snapshot");
assert(!find(render(), "No accounts yet") && !find(render(), "Add an account to get started."));
console.log("PASS Rune Settings: empty-account guidance appears only for an empty Standalone profile");
assert(find(render(), standaloneLifetime));
console.log("PASS Rune Settings: API lifetime guidance appears only on Standalone profiles");
assert(find(render(), "Add account") && !find(render(), "Cancel login"));
console.log("PASS Rune Settings: login controls are scoped to standalone profiles and pending sign-in");
function accountRow(node, label) {
    const [email, state] = label.split(" · ");
    const row = findSetting(node, email, undefined);
    return row && find(row, state) ? row : null;
}
function accountAction(label) {
    const button = assert(find(assert(accountRow(render(), label), label), `Actions for ${label.split(" · ")[0]}`));
    return async (id) => {
        registrations.menuPick = id;
        await button.props.onPress();
        await flush();
        return registrations.lastMenu.items;
    };
}
const inactiveActions = await accountAction("inactive@example.test · disabled")(null);
assert(!inactiveActions.find((item) => item.id === "disable").enabled, "Disable available for disabled account");
let beforeDisable = mutations.length;
await accountAction("active@example.test · active")("disable");
assert(mutations.length === beforeDisable && find(render(), "Disable account?"));
await click("Disable account");
assert(mutations.length === beforeDisable + 2 && mutations[beforeDisable + 1].action === "profile");
const command = mutations[beforeDisable];
assert(command.action === "account_disable" && command.account === 42 && command.confirmed === true);
const disabledActions = await accountAction("active@example.test · disabled")(null);
assert(!disabledActions.find((item) => item.id === "disable").enabled);
console.log(
    "PASS Rune Settings: disabled account unavailable; confirmed account_disable(42) once; refreshed profile prevents repeat",
);
let loginPrompt = "TEST-CODE";
let beforeReauthorize = mutations.length;
await accountAction("active@example.test · disabled")("reauthorize");
assert(mutations.length === beforeReauthorize + 1);
const reauthorization = mutations[beforeReauthorize];
assert(reauthorization.action === "login_start" && reauthorization.account === 42);
assert(find(render(), loginPrompt) && find(render(), "Open sign-in page"));
await click("Open sign-in page");
registrations.dialogOpen = null;
registrations.Dialog.onDismiss();
await flush();
assert(mutations[beforeReauthorize + 1].action === "login_cancel" && !loginPending);
console.log("PASS Rune Settings: Reauthorize opens a scoped device login; dismissing the modal cancels it");
async function startLogin() {
    let before = mutations.length;
    await click("Add account");
    assert(mutations.length === before + 1 && mutations[before].action === "login_start");
    assert(mutations[before].account == null);
    assert(find(render(), loginPrompt) && find(render(), "Open sign-in page"));
    return before;
}
let beforeLogin = await startLogin();
await advance(2);
assert(mutations.length === beforeLogin + 2 && mutations[beforeLogin + 1].action === "login_status");
assert(find(render(), loginPrompt));
loginComplete = true;
await advance(2);
assert(mutations[beforeLogin + 2].action === "login_status" && mutations[beforeLogin + 3].action === "profile");
assert(!find(render(), loginPrompt) && accountRow(render(), "fixture@example.test · active"));
await advance(4);
assert(mutations.length === beforeLogin + 4);
console.log(
    "PASS Rune login UI: code and sign-in button displayed; automatic status pending -> complete; profile refreshed; one login_start",
);
beforeLogin = await startLogin();
await click("Cancel sign-in");
assert(mutations[beforeLogin + 1].action === "login_cancel");
assert(!registrations.dialogOpen && !find(render(), loginPrompt) && !find(render(), "Open sign-in page"));
await advance(4);
assert(mutations.length === beforeLogin + 2);
console.log("PASS Rune login UI: login_start -> login_cancel; no later poll or repeated start");
await click("Tokens");
const beforeInvalidLabel = mutations.length;
await click("Create token");
const tokenLabel = assert(findEditor(render(), "Token name"));
assert(focusedControl === tokenLabel);
tokenLabel.SetText("é".repeat(41));
assert(find(render(), "Create and copy").props.disabled);
tokenLabel.SetText("test");
let expiryEditor = findEditor(render(), "Expires in days");
for (const value of ["", "0", "366", "1.5", "2e1"]) {
    expiryEditor.SetText(value);
    assert(find(render(), "Create and copy").props.disabled);
}
assert(mutations.length === beforeInvalidLabel);
await click("Cancel");
console.log("PASS Rune Tokens: form validates UTF-8 bytes and integer expiry before issuing a mutation");
async function createToken(name, window) {
    await click("Create token", window);
    const label = assert(findEditor(render(window), "Token name"));
    const days = assert(findEditor(render(window), "Expires in days"));
    assert(label.Text() === "" && days.Text() === "90");
    label.SetText(name);
    await click("Create and copy", window);
}
async function checkIssuanceButtons(blocked) {
    assert((find(render(), "Create token").props.disabled === true) === blocked);
    assert((await tokenActionEnabled("rotate")) !== blocked, "Unexpected clipboard-pending rotation availability");
}
async function checkCopyRecovery(button, expectedAction, expectedStatus) {
    let start = mutations.length;
    await createToken("Synthetic recovery test");
    assert(mutations.length === start + 1 && mutations[start].action === "token_create");
    assert(find(render(), "A token was issued, but its secret has not been copied. Do not issue it again."));
    await checkIssuanceButtons(true);
    await click(button);
    if (expectedAction === "copy_discard") {
        assert(find(render(), "This secret cannot be retrieved afterward. You can rotate the token to replace it."));
        await click("Cancel");
        assert(mutations.length === start + 1);
        await checkIssuanceButtons(true);
        await click(button);
        await click("Discard secret");
    } else {
        assert(!find(render(), "Confirm"), "Retry copying should not open a confirmation");
    }
    assert(mutations.length === start + 2 && mutations[start + 1].action === expectedAction);
    assert(successes[successes.length - 1] === expectedStatus);
    assert(!find(render(), "Retry copying") && !find(render(), "Discard secret"));
    await advance(0.2);
    await checkIssuanceButtons(false);
    console.log(
        "PASS Rune Tokens: Create token and Rotate blocked pending copy, restored after " +
            (expectedAction + "; exactly two native actions"),
    );
}
{
    let row = "Synthetic token · rotated-token · Active";
    assert(hasTokenRow(render(), row));
    let staleRename = assert(find(render(), "Token actions")).props.onPress;
    await tokenMenu("enable");
    let staleConfirm = assert(find(render(), "Disable")).props.onPress;
    await click("Cancel");
    let reads = tokenReads,
        kills = bridgeKills,
        before = mutations.length;
    stallTokenReads = true;
    await createToken("Scheduled refresh recovery");
    let retained = assert(issuedSecret);
    let clipboardState = live("exetrouter-dashboard.clipboard").Get();
    let sharedBridge = live("exetrouter-dashboard.actions").Get();
    let profileRevision = sharedBridge.revision();
    for (const action of ["token_list", "profile", "login_status", "update_install", "token_revoke"]) {
        assert(!sharedBridge.start({ action: action }, profileRevision)[0], action);
    }
    assert(!sharedBridge.start({ action: "copy_retry" }, clipboardState.revision - 1)[0]);
    assert(sharedBridge.revision() === profileRevision);
    let beforeScheduledRefresh = requests.length;
    await advance(90);
    assert(requests.length > beforeScheduledRefresh && requests[requests.length - 1][3] === "doctor");
    assert(tokenReads === reads && bridgeKills === kills);
    await click("Refresh router snapshot");
    assert(tokenReads === reads && bridgeKills === kills && mutations.length === before + 1);
    assert(live("exetrouter-dashboard.clipboard").Get().revision === clipboardState.revision);
    assert(hasTokenRow(render(), row) && find(render(), "Previous token data is shown below."));
    assert(
        !find(render(), "Could not load tokens. Check your exr profile and connection. Previous data is shown below."),
    );
    assert(find(render(), "Create token").props.disabled);
    for (const entry of await tokenMenu()) {
        if (entry.id) {
            assert(!entry.enabled, entry.id);
        }
    }
    stallTokenReads = false;
    fixtures.token[0].revoked_at = NOW;
    await click("Retry copying");
    assert(recoveredSecret === retained && bridgeKills === kills && mutations.length === before + 2);
    await tokenMenu("rename", null, staleRename);
    assert(mutations.length === before + 2);
    await advance(0.2);
    assert(tokenReads === reads + 1 && !find(render(), "Previous token data is shown below."));
    assert(!hasTokenRow(render(), row) && sharedBridge.revision() === profileRevision);
    await tokenMenu("rename", null, staleRename);
    assert(toastErrors[toastErrors.length - 1] === "Token list changed; review the action again.");
    staleConfirm();
    assert(
        mutations.length === before + 2 && fixtures.token[0].name === "Synthetic token" && !fixtures.token[0].disabled,
    );
    assert(!find(render(), "Confirm"));
    fixtures.token[0].revoked_at = null;
    await click("Refresh router snapshot");
    await checkIssuanceButtons(false);
    console.log(
        "PASS Rune clipboard: scheduled and manual refresh preserve the native child and recover its original secret",
    );
}
await checkCopyRecovery("Retry copying", "copy_retry", "Secret copied to clipboard");
await checkCopyRecovery("Discard secret", "copy_discard", "Changes applied");
function assertFastBadge(expected) {
    let row = listRows(render())[0];
    for (const label of ["Fast: Default", "Fast: Allow", "Fast: Block"]) {
        assert((find(row, label) != null) === (label === expected), "Unexpected Fast badge: " + label);
    }
}
async function checkFastMode(previous, choice, enabled, current) {
    assertFastBadge(previous);
    let start = mutations.length;
    await tokenMenu(choice);
    assertFastBadge(previous);
    assert(mutations.length === start);
    let reads = tokenReads;
    assert(find(render(), "Change Fast mode?"));
    await click("Save");
    assert(mutations.length === start + 1);
    let input = mutations[start];
    assert(input.action === "token_fast_mode" && input.id === "rotated-token" && input.confirmed === true);
    assert(enabled == null ? !Object.hasOwn(input, "enabled") : input.enabled === enabled);
    assert(tokenReads === reads + 1);
    assertFastBadge(current);
    console.log(
        "PASS Rune Tokens: " +
            (choice +
                (" -> enabled=" +
                    ((enabled == null ? "omitted" : String(enabled)) +
                        ("; refreshed row: " + (current || "no Fast badge"))))),
    );
}
await checkFastMode(null, "fast-allow", true, "Fast: Allow");
await checkFastMode("Fast: Allow", "fast-block", false, "Fast: Block");
await checkFastMode("Fast: Block", "fast-default", null, null);
fixtures.token[0].model_guard = null;
await click("Refresh router snapshot");
for (const [choice, enabled] of [["guard-on", true], ["guard-off", false], ["guard-default", undefined]]) {
    await tokenMenu(choice);
    await click("Save");
    const change = mutations[mutations.length - 1];
    assert(change.action === "token_model_guard" && change.enabled === enabled);
    assert(!!find(listRows(render())[0], "Model guard: On") === (enabled === true));
    assert(!!find(listRows(render())[0], "Model guard: Off") === (enabled === false));
}
async function checkTokenChange(actionId, expected, oldRow, newRow) {
    let start = mutations.length;
    assert(hasTokenRow(render(), oldRow));
    if (expected.confirmed) {
        await tokenMenu(actionId);
        await click("Cancel");
        assert(mutations.length === start && hasTokenRow(render(), oldRow));
        await tokenMenu(actionId);
        assert(mutations.length === start);
    }
    let reads = tokenReads;
    if (expected.confirmed) {
        await click(actionId === "revoke" ? "Revoke" : expected.enabled ? "Enable" : "Disable");
    } else {
        await tokenMenu(actionId);
        let rename = findEditor(render(), "Token name");
        assert(rename && rename.Text() === "Synthetic token");
        rename.SetText("  Renamed fixture  ");
        const field = findKey(render(), "edit-name");
        await field.props.onSubmit();
        await flush();
    }
    assert(mutations.length === start + 1);
    let actual = mutations[start];
    for (const [key, v] of Object.entries(expected)) {
        assert(actual[key] === v, actionId + (": " + key));
    }
    for (const key of Object.keys(actual)) {
        assert(expected[key] != null, actionId + (": unexpected " + key));
    }
    assert(tokenReads === reads + 1);
    assert((newRow == null || hasTokenRow(render(), newRow)) && !hasTokenRow(render(), oldRow));
    console.log(
        "PASS Rune Tokens: " +
            (actionId +
                ((expected.confirmed ? " cancelled without mutation, then confirmed once" : " sent once") +
                    ("; refreshed row: " + (newRow || "removed")))),
    );
}
let activeRow = "Renamed fixture · rotated-token · Active";
let disabledRow = "Renamed fixture · rotated-token · Disabled";
await checkTokenChange(
    "rename",
    { action: "token_rename", id: "rotated-token", name: "Renamed fixture" },
    "Synthetic token · rotated-token · Active",
    activeRow,
);
await checkTokenChange(
    "enable",
    { action: "token_set_enabled", id: "rotated-token", enabled: false, confirmed: true },
    activeRow,
    disabledRow,
);
await checkTokenChange(
    "enable",
    { action: "token_set_enabled", id: "rotated-token", enabled: true, confirmed: true },
    disabledRow,
    activeRow,
);
await checkTokenChange("revoke", { action: "token_revoke", id: "rotated-token", confirmed: true }, activeRow);
assert(!find(render(), "Token actions"));
let expired = { id: "expired-token", name: "Expired fixture", expires_at: NOW };
fixtures.token = [expired];
for (const disabled of [false, true]) {
    expired.disabled = disabled;
    await click("Refresh router snapshot");
    assert(!(await tokenActionEnabled("rotate")), "Expired token can be rotated");
    let panel = render();
    assert(hasTokenRow(panel, "Expired fixture · expired-token · Expired"));
    for (const entry of await tokenMenu()) {
        if (entry.id) {
            assert(entry.enabled === (entry.id === "rename" || entry.id === "revoke"), entry.id);
        }
    }
}
let beforeRevoke = mutations.length;
await tokenMenu("revoke");
await click("Revoke");
assert(
    mutations.length === beforeRevoke + 1 &&
        mutations[mutations.length - 1].id === expired.id &&
        mutations[mutations.length - 1].action === "token_revoke",
);
assert(!hasTokenRow(render(), "Expired fixture · expired-token · Expired") && !find(render(), "Token actions"));
console.log("PASS Rune Tokens: Expired blocks Enable/Disable and all Fast modes; Revoke removes the row");
let tokensWarning = "Could not load tokens. Check your exr profile and connection. Previous data is shown below.";
let oldTokenRow = "Cached fixture · cached-token · Active";
fixtures.token = [{ id: "cached-token", name: "Cached fixture" }];
await click("Refresh router snapshot");
assert(hasTokenRow(render(), oldTokenRow) && !find(render(), tokensWarning));
tokensUnavailable = true;
await click("Refresh router snapshot");
assert(find(render(), tokensWarning), "Missing Tokens refresh failure warning");
assert(listRows(render()).length === 1 && hasTokenRow(render(), oldTokenRow));
tokensUnavailable = false;
fixtures.token = [{ id: "recovered-token", name: "Recovered fixture", source: "metadata-only" }];
await click("Refresh router snapshot");
assert(listRows(render()).length === 1 && hasTokenRow(render(), "Recovered fixture · recovered-token · Active"));
assert(!hasTokenRow(render(), oldTokenRow) && !find(render(), tokensWarning));
console.log("PASS Rune Tokens: failed refresh warns and retains previous rows; retry replaces rows and clears warning");
let tokenSearch = find(render(), "Search tokens").props.editor;
for (const query of ["  ReCoVeReD Fixture  ", "  RECOVERED-TOKEN  ", "   "]) {
    tokenSearch.SetText(query);
    assert(hasTokenRow(render(), "Recovered fixture · recovered-token · Active"));
}
tokenSearch.SetText("metadata-only");
await checkEmptyList("No matching tokens", "Try another name or token ID.", "No API tokens yet");
console.log("PASS Rune Tokens: search trims and folds names and IDs and ignores unrelated metadata");
tokenSearch.SetText("nonexistent-fixture-token");
await checkEmptyList("No matching tokens", "Try another name or token ID.", "No API tokens yet");
console.log("PASS Rune Tokens: unsuccessful search shows No matching tokens and search guidance");
await click("Clear search tokens");
assert(listRows(render()).length === 1 && !tokenSearch.Text() && focusedControl === tokenSearch);
assert(!find(render(), "Clear search tokens"));
console.log("PASS Rune Tokens: clearing a query restores rows and keeps search focused");
fixtures.token = [];
await click("Refresh router snapshot");
await checkEmptyList("No API tokens yet", "Create your first token to connect an app.", "No matching tokens");
console.log("PASS Rune Tokens: empty unfiltered list shows No API tokens yet and creation guidance");
const secondWindow = {};
modules.init(windowContext(secondWindow));
await flush();
await click("Settings", secondWindow);
await click("Settings");
let oldState = savedConnection.state_dir;
let newState = "other-fixture-state";
let oldAccount = loginAccounts[loginAccounts.length - 1];
let replacement = { id: oldAccount.id, email: "replacement@example.test", state: "active" };
accountsByState[newState] = [replacement];
async function switchProfile(window, stateDir) {
    await click("Configure", window);
    findEditor(render(window), "Private state directory").SetText(stateDir);
    await click("Save connection", window);
    assert(savedConnection.state_dir === stateDir);
}
function requestDisable(accountLabel) {
    const pick = accountAction(accountLabel);
    return () => pick("disable");
}
async function checkStaleDialog(submit, message) {
    await click(submit);
    assert(find(render(), message), message);
    assert(find(render(), submit).props.disabled);
    await click("Close");
}
// Reuse the same account ID in both standalone profiles.
const changedProfile = "Profile changed; refresh and review the action again.";
let oldButton = requestDisable("fixture@example.test · active");
await oldButton();
await switchProfile(secondWindow, newState);
assert(accountRow(render(secondWindow), "replacement@example.test · active"));
let beforeStale = mutations.length;
await checkStaleDialog("Disable account", changedProfile);
assert(mutations.length === beforeStale && replacement.state === "active");
await click("Refresh router snapshot");
assert(accountRow(render(), "replacement@example.test · active"));
await oldButton();
beforeStale = mutations.length;
await checkStaleDialog("Disable account", changedProfile);
assert(mutations.length === beforeStale && replacement.state === "active");
console.log(
    "PASS Rune two windows: old Disable confirmation and retained row handler cannot act on a reused account ID",
);
fixtures.token = [{ id: "profile-token", name: "Token before switch" }];
await click("Tokens");
await tokenMenu("revoke");
await switchProfile(secondWindow, oldState);
await switchProfile(secondWindow, newState);
beforeStale = mutations.length;
assert(find(render(), "Create token").props.disabled);
await checkStaleDialog("Revoke", changedProfile);
assert(mutations.length === beforeStale && !fixtures.token[0].revoked_at);
await click("Refresh router snapshot");
assert(!find(render(), "Create token").props.disabled);
console.log("PASS Rune two windows: switching away and back invalidates existing token confirmations and rows");
await click("Settings");
await requestDisable("replacement@example.test · active")();
savedConnection.state_dir = oldState;
await checkStaleDialog("Disable account", changedProfile);
assert(replacement.state === "active" && oldAccount.state === "active");
await click("Refresh router snapshot");
assert(accountRow(render(), "fixture@example.test · active"));
console.log("PASS Rune external profile change: guarded action is rejected and refresh loads the saved profile");
{
    await click("Tokens");
    await click("Tokens", secondWindow);
    assert(await tokenActionEnabled("rename"));
    let staleRename = find(render(), "Token actions").props.onPress;
    let before = mutations.length;
    await click("Refresh router snapshot");
    await tokenMenu("rename", null, staleRename);
    assert(mutations.length === before && (await tokenActionEnabled("rename", secondWindow)));
    staleRename = find(render(), "Token actions").props.onPress;
    await tokenMenu("enable");
    fixtures.token[0].revoked_at = NOW;
    await click("Refresh router snapshot", secondWindow);
    assert(!(await tokenActionEnabled("rename")) && !find(render(secondWindow), "Token actions"));
    await tokenMenu("rename", null, staleRename);
    await checkStaleDialog("Disable", "Token list changed; review the action again.");
    assert(
        mutations.length === before && !fixtures.token[0].disabled && fixtures.token[0].name === "Token before switch",
    );
    fixtures.token[0].revoked_at = null;
    await click("Refresh router snapshot");
    await click("Settings", secondWindow);
    await click("Settings");
    console.log(
        "PASS Rune two windows: changed token rows invalidate retained actions and confirmations in the other window",
    );
}
await click("Tokens");
await createToken("Cross-window copy");
await click("Discard secret");
savedConnection.state_dir = newState;
let beforeProfileRefresh = mutations.length;
await click("Overview", secondWindow);
await click("Settings", secondWindow);
await click("Refresh router snapshot", secondWindow);
assert(mutations.length === beforeProfileRefresh);
assert(find(render(secondWindow), "A token was issued, but its secret has not been copied. Do not issue it again."));
assert(find(render(), "Retry copying"));
beforeCopy = mutations.length;
await click("Retry copying", secondWindow);
assert(mutations.length === beforeCopy + 1 && mutations[mutations.length - 1].action === "copy_retry");
assert(!find(render(), "Retry copying") && !find(render(secondWindow), "Retry copying"));
await advance(0.2);
await click("Refresh router snapshot", secondWindow);
await click("Refresh router snapshot", secondWindow);
assert(accountRow(render(secondWindow), "replacement@example.test · active"));
console.log("PASS Rune clipboard: another window can retry the same secret while a saved profile change is pending");
// Keep one window on the old confirmation while the other recovers the first
// secret and issues a new one. The second secret needs its own confirmation.
await click("Tokens", secondWindow);
await createToken("New pending copy", secondWindow);
beforeCopy = mutations.length;
await checkStaleDialog("Discard secret", "The pending clipboard copy changed; review it again.");
assert(mutations.length === beforeCopy && find(render(), "Retry copying"));
await click("Discard secret");
await click("Discard secret");
assert(mutations.length === beforeCopy + 1 && mutations[mutations.length - 1].action === "copy_discard");
console.log("PASS Rune clipboard: an old discard confirmation cannot discard a later pending secret");
let writes = 0;
let handle = {
    Output: signal(),
    Exited: signal(),
    Write: () => {
        writes += 1;
        return true;
    },
};
let bridgeNow = 0;
let bridge = modules.bridge(
    {
        desktop: (frame) => {
            assert(JSON.parse(frame).guard_profile);
            writes += 1;
            return handle;
        },
    },
    () => {},
    () => {
        return bridgeNow;
    },
    () => {},
    () => {},
);
let initialRevision = bridge.revision();
let ticket = assert(bridge.start({ action: "token_create" }, initialRevision)[0]);
assert(!bridge.start({ action: "token_create" }, bridge.revision())[0] && writes === 1);
handle.Output.Fire("stdout", '{"id":');
assert(bridge.collect(ticket) == null);
handle.Exited.Fire({ code: 1 });
assert(bridge.collect(ticket).status.includes("Interrupted") && writes === 1);
bridge.acknowledge(ticket);
assert(!bridge.start({ action: "token_create" }, initialRevision)[0] && writes === 1);
console.log("PASS concurrent mutation rejected; interrupted issuance never replayed");
handle.Output = signal();
handle.Exited = signal();
let first = assert(bridge.start({ action: "profile" })[0]);
handle.Output.Fire("stdout", JSON.stringify({ id: first, value: { status: "ready" } }) + "\n");
assert(!bridge.start({ action: "login_status" })[0], "another window replaced an unread reply");
assert(bridge.collect(first).status === "ready");
assert(bridge.collect(first).status === "ready", "Reading a ticket must not consume the reply before acknowledgement");
assert(!bridge.start({ action: "profile" })[0]);
bridge.acknowledge(first);
let abandoned = assert(bridge.start({ action: "profile" })[0]);
handle.Output.Fire("stdout", JSON.stringify({ id: abandoned, value: { status: "ready" } }) + "\n");
bridgeNow += 30000;
let nextTicket = assert(bridge.start({ action: "login_status" }, bridge.revision())[0]);
assert(nextTicket !== abandoned && bridge.collect(abandoned).status !== "ready");
console.log("PASS unread reply survives competing window; abandoned ticket releases bridge");
let observe = modules.forecast();
let w = {
    kind: "primary",
    status: "current",
    window_minutes: 300,
    used_percent: 20,
    observed_at: NOW,
    reset_at: NOW + 10000,
};
let rows = [{ id: 1, key: "fixture", windows: [w] }];
observe(rows, NOW);
w.used_percent = 30;
w.observed_at += 60;
observe(rows, NOW + 60);
assert(w.estimated_limit_at == null, "A single spike must not establish a pace");
w.used_percent = 40;
w.observed_at += 60;
observe(rows, NOW + 120);
assert(w.estimated_limit_at === NOW + 480);
w.reset_at += 1000;
w.observed_at += 30;
w.used_percent = 5;
observe(rows, NOW + 150);
assert(w.estimated_limit_at == null);
console.log("PASS live quota forecast scoped to reset cycle");
{
    const at = NOW - NOW % 600;
    const week = { kind: "secondary", status: "current", used_percent: 40, observed_at: at, window_minutes: 10080, reset_at: at + 86400 };
    const short = { ...week, kind: "primary", window_minutes: 300, reset_at: at + 3600 };
    const pace = { ...week, current: { limit_at: at + 3600 }, usual: { limit_at: at + 43200 }, current_valid_until: at + 45 };
    const row = { id: 2, windows: [week, short], forecasts: [pace] };
    const check = (expected, offset = 0) => {
        observe([row], at + offset);
        assert(week.estimated_limit_at === expected, `Unexpected deadline ${week.estimated_limit_at}, wanted ${expected}`);
    };
    check(at + 3600);
    check(at + 3600, 20);
    check(null, 45);
    pace.calendar = { short: { ...short }, current: { limit_at: at + 7200 }, valid_until: at + 30, pauses: 1 };
    check(at + 7200);
    assert(week.estimate_valid_until === at + 30 && week.estimate_note.includes("includes"));
    pace.calendar.current.limit_at = null;
    check(null);
    short.reset_at++;
    check(at + 3600);
    short.used_percent = 100;
    check(null);
    row.windows = [week];
    row.forecasts = [];
    row.history = { interval_seconds: 600, points: [3, 2, 1, 0].map((n) => ({
        ...week, hour: at - n * 600, observed_at: at - n * 600, used_percent: n ? 40 - n * 2 : 99,
    })) };
    check(at + 18000);
    const run = row.history.points;
    row.forecasts = [{ ...pace, recent_seconds: 1800 }];
    check(at + 3600);
    run[0].used_percent = run[1].used_percent = run[2].used_percent;
    check(null);
    assert(week.pace_per_hour == null, "A single spike cannot establish the pool pace either");
    run[0].used_percent = 34;
    run[1].used_percent = 36;
    row.forecasts = [];
    row.history.points[1].reset_at++;
    check(null);
    row.history.points.splice(1, 1);
    check(null);
    row.forecasts = [{ ...pace, current_status: "quota_unchanged" }];
    check(null);
}
console.log("PASS Rune forecast: current pace, verified calendar pauses, expiry, closed buckets and discontinuities");

// Rune can restore the tab strip without calling our palette action.
const restored = { preferences: { tab: "Usage", period: "7d", group: "token", metric: "requests" } };
modules.init(windowContext(restored));
await flush();
const readsBeforeRestore = requests.length;
restored.Panel.onFocus({ restored: true });
await flush();
const restoredArgs = requests[readsBeforeRestore];
assert(restoredArgs.includes("usage") && restoredArgs.includes("7d") && restoredArgs.includes("token"));
assert(find(render(restored), "Breakdown") && findKey(render(restored), "usage-metric-requests").props.selected);
restored.Panel.onFocus({ restored: false });
await flush();
assert(requests.length === readsBeforeRestore + 1);
console.log("PASS Rune restoration: load the saved Usage filters on reveal without repeating a read on refocus");
