const ui = require("@opencode/ui");
const { createChart, chartHeader, colors } = require("./chart");
const {
    grow,
    panel,
    heading,
    caption,
    figure,
    dot,
    badge,
    notice,
    empty,
    loading,
    readState,
    section,
    fields,
    row,
    button,
    iconButton,
    ranges,
} = require("./components");
const { value, fresh, current, percent, duration, plan, requestAge, dollars, platform } = require("./format");

function windows(account) {
    return account.windows.filter((w) => w.window_minutes > 0).sort((a, b) => a.window_minutes - b.window_minutes);
}
function remaining(w) {
    return Number.isFinite(w.remaining_percent) && w.remaining_percent >= 0 && w.remaining_percent <= 100
        ? w.remaining_percent
        : null;
}
function indicator(state, observation, now) {
    if (!observation || state?.profileChanged) return null;
    const account = state?.report?.accounts.find((a) => a.key && a.key === observation.key);
    if (!account) return null;
    const cached = state.stale || !fresh(state.report.checked, now);
    const title = `ExetRouter · ${account.label} · last confirmed account used by this chat`;
    if (observation.resource === "platform") {
        const amount = cached || (account.platformRefreshFailed && !account.budget?.stale) ? null : platform(account).amount;
        const delay = amount != null && account.budget?.stale ? " · delayed" : "";
        return { label: `Platform API ${percent(amount, 0)}${delay}`, icon: "server", title: `${title} via Platform API` };
    }
    const all = windows(account);
    const parts = [all.find((w) => w.window_minutes < 10080), all.find((w) => w.window_minutes === 10080)]
        .filter(Boolean)
        .map(
            (w) =>
                `${duration(w.window_minutes)} ${percent(current(w, state.report.checked) ? remaining(w) : null, 0)}`,
        );
    return {
        label: parts.join(" · ") || "ExetRouter",
        icon: "server",
        title: title + (cached ? "; cached quota snapshot" : ""),
    };
}

function meter(data, detail) {
    const { label, amount, historical, description, help, eta } = data;
    const tone =
        amount == null || historical
            ? "text-muted"
            : amount <= 20
              ? "status-danger"
              : amount <= 50
                ? "status-warning"
                : "status-success";
    const text = percent(amount);
    const inner = ui.col({ w: "full", gap: 8, help }, [
        (detail ? ui.col : ui.row)(
            { w: "full", align: detail ? "start" : "center", gap: detail ? 12 : 8, justify: "between" },
            [
                caption(label, { color: "text-chrome" }),
                ui.row({ gap: 3, align: "center" }, [
                    figure(text, { size: detail ? 20 : 12, lineHeight: detail ? 24 : 16, weight: 530, color: tone }),
                    amount != null && caption("left"),
                ]),
            ],
        ),
        ui.row(
            {
                w: "full",
                h: 4,
                radius: 2,
                clip: true,
                fill: "surface-3",
                role: "img",
                label: `${label} quota remaining: ${text}${historical ? " · historical" : ""}`,
            },
            [amount > 0 && ui.box({ h: 4, w: `${amount}%`, radius: 2, fill: tone })],
        ),
        ui.row({ w: "full", gap: 4, wrap: true, justify: "between" }, [
            caption(description),
            eta && caption(eta, { tabular: true, label: `Estimated time to limit: ${eta.slice(1)}` }),
        ]),
    ]);
    return detail ? ui.col({ ...panel, pad: 16 }, [inner]) : inner;
}
function quota(env, account, w, state, detail) {
    const at = w.estimated_limit_at;
    const historical = state.stale || account.refreshFailed || !current(w, env.now);
    const minutes = Math.ceil((at - state.report.checked) / 60);
    const reset = `Resets ${env.date(w.reset_at)}`;
    return meter(
        {
            label: duration(w.window_minutes),
            amount: remaining(w),
            historical,
            description: reset,
            help: `${reset} · observed ${env.date(w.observed_at)}${historical ? " · historical" : ""}`,
            eta:
                !historical && at > env.now && minutes > 0
                    ? `-${minutes >= 60 ? Math.floor(minutes / 60) + "h " : ""}${minutes % 60}m`
                    : null,
        },
        detail,
    );
}
function funds(env, account, state, detail) {
    const b = account.budget;
    return meter(
        {
            ...platform(account),
            historical: state.stale || account.platformRefreshFailed,
            help: b
                ? `Organization costs through ${b.through_utc ? env.date(b.through_utc) : "Unknown"} · resets ${b.reset_at ? env.date(b.reset_at) : "Unknown"}`
                : "Platform budget unavailable",
        },
        detail,
    );
}
// The server orders current observations by severity. A cooldown ending
// permits another check; only a verified recovery clears the warning.
function guardModels(account, now) {
    const models = [];
    for (const m of account.guard?.models ?? []) {
        const left = m.expires_at - now;
        const incident = m.status === "downgraded" || m.status === "recovering";
        if (!incident && !(left > 0)) continue;
        let label, tone;
        if (m.status === "downgraded") {
            label = left > 0 ? `Downgraded · ${Math.ceil(left / 60)}m` : "Downgraded · recheck due";
            tone = "danger";
        } else if (m.status === "recovering") {
            label = left > 0 ? "Recovering" : "Downgraded · refresh";
            tone = left > 0 ? "info" : "danger";
        } else if (m.status === "checking") {
            label = "Checking";
            tone = "info";
        } else if (m.status === "verified") {
            label = "Verified";
            tone = "success";
        } else if (m.status === "inconclusive") {
            label = "Inconclusive";
            tone = "warning";
        } else continue;
        models.push({ m, label, tone, incident, name: `${m.model} · ${m.platform ? "Platform" : "Codex"}` });
    }
    return models;
}
function guardDetails(env, account, state, models) {
    const items = models.map(({ m, label, tone, incident, name }) => {
        const rows = [[m.status === "checking" ? "Started" : "Observed", env.date(m.observed_at)]];
        if (m.predicted_model) rows.push(["Detected model", m.predicted_model]);
        if (Number.isFinite(m.confidence)) rows.push(["Confidence", `${(100 * m.confidence).toFixed(2)}%`]);
        if (incident) {
            rows.push(
                ["Sessions investigated", env.count(m.investigated)],
                ["Verified", env.count(m.verified)],
                ["Terminated", env.count(m.terminated)],
                ["Inconclusive", env.count(m.inconclusive)],
            );
        }
        return ui.col({ ...panel, pad: 16, gap: 12 }, [
            ui.row({ w: "full", align: "center", wrap: true, gap: 8 }, [figure(name), badge(label, tone)]),
            fields(rows),
        ]);
    });
    const g = account.guard;
    if (Number.isFinite(g.spent_percent) && Number.isFinite(g.budget_percent))
        items.push(caption(`Estimated weekly probes: ${g.spent_percent.toFixed(2)}% / ${g.budget_percent.toFixed(2)}%`));
    return section("Model guard", items, null, state.stale ? "Cached snapshot" : null);
}
function tags(account, state, now) {
    const enabled = account.preference?.enabled !== false;
    const routing = account.routing ?? {};
    const valid = (at) => fresh(routing.observed_at, at) && (routing.valid_until == null || at < routing.valid_until);
    const items = [];
    const guard = guardModels(account, now)[0];
    if (guard)
        items.push(badge(guard.label, guard.tone, `Model guard · ${guard.name}${state.stale ? " · cached snapshot" : ""}`));
    if (!enabled) items.push(badge("Deactivated"));
    if (enabled && routing.best && valid(state.report.checked)) {
        items.push(
            figure("Best", {
                weight: 530,
                lineHeight: 20,
                color: "status-success",
                help:
                    state.stale || !valid(now)
                        ? "Last reported Best recommendation · cached snapshot"
                        : "Best candidate for new dialogs",
            }),
        );
    }
    const priority =
        routing.reason === "reset_expiring"
            ? "Expiring reset credit"
            : routing.reason === "weekly_reset_soon"
              ? "Weekly quota resets within 24 hours"
              : null;
    if (enabled && priority) items.push(badge("Priority", "danger", priority + (valid(now) ? "" : " · historical")));
    if (account.preference?.locked)
        items.push(ui.icon("lock", { size: 16, label: "Locked", color: "icon-weak", help: "Operator locked" }));
    const price = plan(account.subscription?.plan_usd);
    if (price) items.push(caption(price));
    return items.length ? ui.row({ w: "full", align: "center", wrap: true, gap: 8 }, items) : null;
}
function footer(env, account, state) {
    const credits = account.credits ?? {};
    const count = credits.available_count;
    const historical = state.stale || account.refreshFailed || !fresh(credits.observed_at, env.now);
    let next = null;
    for (const credit of credits.credits || []) {
        if (Number.isFinite(credit.expires_at) && (next == null || credit.expires_at < next)) next = credit.expires_at;
    }
    const color = count > 0 && next != null && next <= env.now + 604800 ? "status-warning" : "text-muted";
    const label = count == null ? "Resets unavailable" : `${env.count(count)} ${count === 1 ? "reset" : "resets"}`;
    const expires = next == null ? "" : ` · expires ${env.date(next)}`;
    const age = historical ? " · historical" : "";
    const clients = account.clients;
    const active = fresh(clients?.observed_at, env.now);
    return ui.row({ w: "full", gap: 8, align: "center", justify: "between", wrap: true }, [
        ui.row(
            {
                align: "center",
                gap: 4,
                shrink: true,
                minW: 0,
                help: `Reset credits: ${env.count(count)} available${next == null ? "" : ` · next expires ${env.date(next)}`}${age}`,
            },
            [
                ui.icon("outline-reset", { size: 16, color }),
                caption(label + expires + age, { color, shrink: true, minW: 0 }),
            ],
        ),
        clients?.count != null &&
            ui.row(
                { gap: 4, align: "center", help: active ? "Recently active API tokens" : "Historical client activity" },
                [
                    dot(active ? "status-success" : "text-faint"),
                    caption(`${env.count(clients.count)} ${clients.count === 1 ? "client" : "clients"}`),
                ],
            ),
    ]);
}

function accountCard(env, account, state, open) {
    const name = value(account.label);
    const limits = windows(account);
    const paused = Number.isFinite(account.cooldown);
    const contents = [
        ui.row({ w: "full", gap: 16, align: "start" }, [
            ui.col({ ...grow, gap: 6 }, [heading(name, { help: name, w: "full" }), tags(account, state, env.now)]),
            iconButton(env.view, "chevron-right", `View ${name} details`, () => open(account.id), {
                key: `account-${account.id}`,
                disabled: state.profileChanged,
                help: "Account details",
            }),
        ]),
        ui.col({ w: "full" }, [
            ui.col(
                {
                    w: "full",
                    gap: 16,
                    opacity: paused ? 0.12 : 1,
                    cols: Math.max(1, Math.min(limits.length, Math.floor((env.width - 16) / 240))),
                },
                limits.length
                    ? limits.map((w) => quota(env, account, w, state, false))
                    : [caption(`Limits not reported · ${value(account.quotaStatus)}`)],
            ),
            paused &&
                ui.box({ pin: { top: 0, bottom: 0, left: 0, right: 0 }, center: true }, [
                    figure(`Paused until ${env.date(account.cooldown)}`, {
                        textAlign: "center",
                        weight: 530,
                        help: `Cooldown source: ${account.cooldownSource || "Not reported"}`,
                    }),
                ]),
        ]),
        account.platform && funds(env, account, state, false),
        footer(env, account, state),
    ];
    if (account.refreshFailed)
        contents.push(
            ui.col({ w: "full", mt: -4 }, [
                notice("Live subscription limits unavailable; showing stored observations."),
            ]),
        );
    const events = [];
    if (account.reset && !["idle", "reset"].includes(account.reset))
        events.push(caption(`Auto reset: ${account.reset}`));
    if (account.activation && account.activation !== "completed")
        events.push(caption(`Weekly activation: ${account.activation} · gpt-5.6-sol`));
    if (events.length) contents.push(ui.col({ w: "full", gap: 8, mt: -8 }, events));
    return ui.col({ ...panel, pad: 16, gap: 16 }, contents);
}

function overview(env, state, open) {
    const report = state?.report;
    const warning = state?.stale && notice("Connection unavailable. The last snapshot, if shown, is historical.");
    if (!report) {
        return ui.col({ w: "full", gap: 12 }, [
            warning,
            !state || state.loading
                ? loading("Loading your router…")
                : empty("No router snapshot", "Check your saved exr profile, then refresh to load accounts.", "server"),
        ]);
    }
    const recent = !state.stale && fresh(report.checked, env.now);
    const suffix = state.stale ? " · cached snapshot" : report.status === "Ready" ? " ready" : ` · ${report.status}`;
    const count = (limit) => `${env.count(limit?.active_for_user)} / ${env.count(limit?.per_user_limit)}`;
    return ui.col({ w: "full", gap: 12 }, [
        warning,
        ui.row({ w: "full", gap: 8, align: "center" }, [
            dot(!recent ? "text-faint" : report.status === "Ready" ? "status-success" : "status-warning"),
            figure(`ExetRouter v${value(report.version).replace(/^v/, "")}${suffix}`, {
                ...grow,
                truncate: true,
                wrap: false,
                help: report.status,
                weight: 530,
                lineHeight: 20,
            }),
            caption(recent ? "Updated just now" : "Cached snapshot", {
                size: 11,
                wrap: false,
                noWrap: true,
                help: `Snapshot ${env.date(report.checked)}. Public API readiness and inference are not checked.`,
            }),
        ]),
        caption(
            `Per-user limit: Generations ${count(report.limits.generations)} • WebSockets ${count(report.limits.websockets)}`,
            {
                lineHeight: 20,
                mb: 12,
            },
        ),
        report.accounts.length
            ? ui.virtualList({
                  count: report.accounts.length,
                  gap: 8,
                  w: "full",
                  estimatedRowHeight: 242,
                  version: env.version,
                  scrollY: false,
                  renderRow: (index) => accountCard(env, report.accounts[index], state, open),
              })
            : empty("No accounts reported", "Your router has not returned any account observations yet."),
    ]);
}

function clientList(env, data) {
    const parts = [];
    if (!fresh(data.observed_at, env.now)) parts.push(notice("This activity snapshot is historical."));
    if (data.count == null) parts.push(caption("Client activity is not available on this server."));
    if (data.count === 0) parts.push(caption("No recent inference requests."));
    if (data.rows?.length) {
        const rows = [];
        for (const client of data.rows.slice(0, 128)) {
            const name =
                typeof client.name === "string" && !client.name.startsWith("exrp1:")
                    ? client.name
                    : "Label unavailable";
            const running = client.in_flight ?? 0;
            if (rows.length) rows.push(ui.box({ w: "full", h: 0.5, fill: "border-base" }));
            rows.push(
                row(
                    name,
                    [
                        caption(value(client.id)),
                        caption(
                            `Last request ${requestAge(client.last_request_at, env.now)} · ${env.date(client.last_request_at)}`,
                        ),
                    ],
                    [running > 0 ? badge(`${env.count(running)} running`, "success") : badge("Idle")],
                ),
            );
        }
        parts.push(ui.col({ ...panel, px: 16 }, rows));
    }
    if (data.truncated) parts.push(caption("Showing up to 128 tokens, running requests first."));
    return section(
        `Clients · ${env.count(data.count)}`,
        parts,
        null,
        data.scope === "server" ? "Recently active tokens across all users" : "Your recently active tokens",
    );
}

function newest(history) {
    let at = 0;
    for (const point of history.points || []) at = Math.max(at, point.observed_at || 0);
    return at;
}
function interval(history) {
    return (
        history.interval_seconds ??
        (history.from_utc % 3600 || history.to_utc % 3600 || history.points?.some((p) => p.hour % 3600) ? 600 : 3600)
    );
}
function bestHistory(saved, fetched) {
    if (!saved) return fetched;
    if (!fetched) return saved;
    if (saved.to_utc < fetched.to_utc || newest(saved) < newest(fetched)) return fetched;
    if (
        fetched.platform_budget &&
        interval(saved) === interval(fetched) &&
        saved.from_utc === fetched.from_utc &&
        saved.to_utc === fetched.to_utc
    ) {
        return { ...saved, platform_budget: fetched.platform_budget };
    }
    return saved;
}
function timeline(account, history, period) {
    if (!history) return null;
    const step = interval(history);
    const first = history.from_utc,
        last = history.to_utc - step;
    if (!(step >= 600 && first <= last && last - first <= 90 * 86400)) return null;
    const kinds = new Map();
    for (const p of history.points || []) {
        if (!kinds.has(p.kind)) kinds.set(p.kind, { samples: new Map() });
        const line = kinds.get(p.kind);
        line.minutes = p.window_minutes ?? account.windows.find((w) => w.kind === p.kind)?.window_minutes;
        if (!Number.isFinite(p.used_percent) || p.hour < first || p.hour > last) continue;
        line.samples.set(p.hour, {
            at: p.hour,
            n: Math.min(100, Math.max(0, 100 - p.used_percent)),
            minutes: line.minutes,
        });
    }
    const series = [...kinds.values()]
        .filter((line) => line.minutes > 0 && line.samples.size)
        .sort((a, b) => a.minutes - b.minutes)
        .map((line, i) => ({
            name: duration(line.minutes),
            color: colors[line.minutes >= 10080 ? 1 : i % 2],
            points: [...line.samples.values()].sort((a, b) => a.at - b.at),
            samples: line.samples,
            stepped: false,
        }));
    const balance = account.budget,
        h = history.platform_budget;
    if (
        h?.points?.length &&
        balance &&
        h.cycle_start === balance.cycle_start &&
        h.initial_usd_nanos === balance.initial_usd_nanos
    ) {
        const changes = new Map(h.points.map((p) => [p.hour, p.remaining_percent]));
        const samples = new Map(),
            points = [];
        let n = null;
        const through = Math.min(last, h.through_bucket);
        for (let at = first; at <= through; at += step) {
            if (changes.has(at)) n = changes.get(at);
            if (!Number.isFinite(n)) continue;
            const sample = { at, n };
            samples.set(at, sample);
            if (changes.has(at) || at === through) points.push(sample);
        }
        if (samples.size) series.push({ name: "Platform API", color: "#d2b47d", samples, points, stepped: true });
    }
    return {
        title: "Limit history in percent remaining",
        history: true,
        first,
        last,
        step,
        series,
        peak: 100,
        key: `history:${account.id}:${period}`,
        timeStyle: period === "24h" ? "time" : "monthDay",
        formatScale: percent,
    };
}

// The dialog is owned by the window, not a row or a tab. Its own range and
// request generation keep an open Usage view independent of the composer pill.
function accountDialog(ctx, client, snapshot, revision, environment, redraw) {
    const dialog = ctx.GetService("Dialog");
    const graph = createChart(ctx, redraw);
    let selected = null,
        range,
        history,
        chart,
        fetched,
        failed,
        reading = false,
        generation = 0;
    function account() {
        const state = snapshot.Get();
        if (!selected || selected.revision !== revision() || state?.profileChanged) return null;
        return state?.report?.accounts.find((a) => a.id === selected.id);
    }
    function project(a) {
        const saved = range.period === "7d" && range.before == null ? a.history : null;
        history = bestHistory(saved, fetched);
        chart = timeline(a, history, range.period);
    }
    function refresh(next) {
        generation++;
        if (next) {
            range = next;
            fetched = null;
        }
        const selectedAccount = account();
        if (!selectedAccount) {
            history = chart = null;
            return;
        }
        project(selectedAccount);
        failed = false;
        redraw();
        if (reading || !selectedAccount.id) return;
        reading = true;
        task.spawn(async () => {
            while (account()) {
                const ticket = generation;
                const args = ["quota-history", String(selected.id), "--period", range.period];
                if (range.before != null) args.push("--before", String(range.before));
                const result = await client.read([...args, "--json"]);
                if (ticket !== generation) continue;
                const a = account();
                if (a) {
                    failed = !result;
                    if (result) fetched = result;
                    project(a);
                }
                break;
            }
            reading = false;
            redraw();
        });
    }
    function dismiss() {
        selected = history = chart = fetched = null;
        generation++;
        graph.clear();
        redraw();
    }
    function open(id, expected) {
        if (expected !== revision() || snapshot.Get()?.profileChanged) return;
        selected = { id, revision: expected };
        if (!account()) {
            dismiss();
            return;
        }
        dialog.Open("account-details");
        refresh({ period: "7d" });
    }
    snapshot.Changed.Connect(() => {
        if (selected) refresh();
    });
    ctx.AddDialog({
        id: "account-details",
        title: "Account details",
        size: "large",
        onDismiss: dismiss,
        render: (view) => {
            const env = environment(view, 648);
            const state = snapshot.Get();
            const a = account();
            const items = [];
            if (!a) {
                items.push(notice("This account is no longer in the current snapshot.", null, null));
            } else {
                const meters = windows(a).map((w) => quota(env, a, w, state, true));
                if (a.platform) meters.push(funds(env, a, state, true));
                if (meters.length) items.push(ui.col({ w: "full", gap: 12, cols: Math.min(2, meters.length) }, meters));
                const models = guardModels(a, env.now);
                if (models.length) items.push(guardDetails(env, a, state, models));
                const end = history?.to_utc ?? a.history?.to_utc ?? Math.floor(env.now / 600) * 600 + 600;
                items.push(
                    ui.col({ w: "full", gap: 8 }, [
                        chartHeader("Limit history", chart?.series ?? []),
                        ranges(env, "Limit history", range, end, reading, refresh),
                        readState("limit history", reading, failed, history),
                        chart?.series.length
                            ? graph.render(env, chart)
                            : (!reading || history) &&
                              caption(
                                  a.history
                                      ? "No recorded observations yet."
                                      : "Limit history requires an updated router and native exr client.",
                              ),
                    ]),
                );
                const sub = a.subscription;
                if (sub)
                    items.push(
                        section("Subscription & billing", [
                            fields([
                                [
                                    "Subscription price",
                                    sub.plan_usd == null ? "Unknown" : `${dollars(sub.plan_usd)}/month`,
                                ],
                                [
                                    "Billing day",
                                    sub.billing_day == null ? "Unknown" : `${sub.billing_day} of every month`,
                                ],
                                [
                                    "Configured API allowance",
                                    sub.effective_api_budget_cents == null
                                        ? "Unknown"
                                        : dollars(sub.effective_api_budget_cents / 100),
                                ],
                            ]),
                        ]),
                    );
                items.push(clientList(env, a.clients ?? {}));
            }
            return ui.col({ w: "full", h: "full" }, [
                ui.dialogHeader({ title: a?.label ?? "Account details", closeLabel: "Close" }),
                ui.col(
                    { key: "account-body", w: "full", grow: 1, minH: 0, scrollY: true, px: 16, pb: 16, gap: 24 },
                    items,
                ),
                ui.row({ w: "full", justify: "end", pad: 16 }, [
                    button(
                        view,
                        "Done",
                        () => {
                            dismiss();
                            dialog.Close();
                        },
                        { size: "normal" },
                    ),
                ]),
            ]);
        },
    });
    return { open };
}

module.exports = { overview, indicator, accountDialog };
