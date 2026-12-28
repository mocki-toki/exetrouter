const ui = require("@opencode/ui");
const { createChart, chartHeader, colors } = require("./chart");
const {
    grow,
    panel,
    heading,
    caption,
    figure,
    dot,
    toneBorder,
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

// Draw the eX / TR lettering in face coordinates so it scales without a system font.
const routerLogo = `<svg xmlns="http://www.w3.org/2000/svg" width="165" height="200" viewBox="-6 -6 417 505">
  <title>ExetRouter</title>
  <path fill="#fff" stroke="#fff" stroke-width="8" stroke-linejoin="round"
        d="M23 129 272 0 405 242 401 251 356 373 122 493 117 486 0 273 22 140Z"/>
  <path fill="#000" d="M23 129 272 0 405 242 155.5 370.5ZM22 140 151 376 117 486 0 273ZM158 377 401 251 356 373 122 493Z"/>
  <g transform="matrix(.8886 -.4593 .4804 .8757 23 129)">
    <path fill="#f14729" fill-rule="evenodd" d="M27 73.5H135C135 38.5 108 10.5 73 10.5C38 10.5 11 38 11 72.5C11 107 38 134.5 73.5 134.5C100 134.5 121 119 131 96L116.5 89C110 106 94 119.5 73.5 119.5C47 119.5 27 99 27 73.5ZM28.5 59.5C34 39 51 24.5 73 24.5C95 24.5 112 39 117.5 59.5Z"/>
    <path fill="#fde012" d="M142.5 22 153.5 12 268.5 121 257.5 132ZM253 12 264 22 155 132 144 122Z"/>
    <path fill="#17ae65" d="M14.5 146.5H132V161H81V262.5H65.5V161H14.5Z"/>
    <path fill="#e1038c" fill-rule="evenodd" d="M154 262.5V146.5H211C235 146.5 250 161 250 181C250 199 237 212 218 214L262 262.5H241L199 215H170V262.5ZM170 161V200.5H211C225 200.5 234 193 234 181C234 169 225 161 211 161Z"/>
  </g>
</svg>`;

function windowOrder(minutes) {
    return minutes === 10080 ? 0 : minutes;
}
function windows(account) {
    return account.windows
        .filter((w) => w.window_minutes > 0)
        .sort((a, b) => windowOrder(a.window_minutes) - windowOrder(b.window_minutes));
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
        const note = amount != null && account.budget?.stale ? " · historical costs" : "";
        return { label: `Platform API ${percent(amount, 0)}`, icon: "server", title: `${title} via Platform API${note}` };
    }
    const all = windows(account);
    const parts = [all.find((w) => w.window_minutes === 10080), all.find((w) => w.window_minutes < 10080)]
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

function meterTone(amount, historical = false) {
    if (amount == null || historical) return "text-muted";
    return amount <= 20 ? "status-danger" : amount <= 50 ? "status-warning" : "status-success";
}
function meter(data, detail, dim) {
    const { label, amount, historical, description, help, eta } = data;
    const tone = meterTone(amount, historical);
    const text = percent(amount, data.percentDigits);
    const size = detail ? 42 : 36;
    const accessible = `${label} quota remaining: ${text}${historical ? " · historical" : ""}`;
    const inner = ui.row({ w: "full", gap: 8, align: "center", opacity: dim ? 0.45 : 1, help }, [
        ui.box({ w: size, h: size, center: true }, [
            amount == null
                ? caption("—", { label: accessible })
                : ui.progressCircle({
                      appearance: "compact",
                      percentage: amount,
                      size,
                      strokeWidth: 1,
                      track: "surface-4",
                      progress: tone,
                      role: "img",
                      label: accessible,
                  }),
            amount != null &&
                ui.box({ pin: { top: 0, right: 0, bottom: 0, left: 0 }, center: true }, [
                    figure(text, {
                        size: (detail ? 12 : 10) - Math.max(0, text.length - 3),
                        weight: 700,
                        color: tone,
                        wrap: false,
                        noWrap: true,
                    }),
                ]),
        ]),
        ui.col({ ...grow, gap: 2 }, [
            caption(label, { color: "text-chrome", weight: 530 }),
            ui.row({ w: "full", gap: 4, wrap: true, justify: "between" }, [
                caption(description),
                eta && caption(eta, { tabular: true, weight: 500 }),
            ]),
        ]),
    ]);
    return detail ? ui.col({ ...panel, pad: 12 }, [inner]) : inner;
}
function estimateDuration(seconds, days = false) {
    if (seconds < 60) return "<1m";
    const minutes = seconds / 60;
    if (minutes >= 360) {
        const hours = Math.round(minutes / 60);
        if (days && hours >= 24) return `~${Math.floor(hours / 24)}d${hours % 24 ? ` ${hours % 24}h` : ""}`;
        return `~${hours}h`;
    }
    const rounded = minutes < 60 ? Math.round(minutes) : Math.round(minutes / 5) * 5;
    if (rounded < 60) return `~${rounded}m`;
    const rest = rounded % 60;
    return `~${Math.floor(rounded / 60)}h${rest ? ` ${rest}m` : ""}`;
}
function quota(env, account, w, state, detail, creditsOnly = false) {
    const at = w.estimated_limit_at;
    const historical = state.stale || account.refreshFailed || !current(w, env.now);
    const eta =
        !historical && at > env.now && w.estimate_valid_until > env.now
            ? `${estimateDuration(at - env.now)} left`
            : null;
    const reset = `Resets ${env.date(w.reset_at)}`;
    return meter(
        {
            label: duration(w.window_minutes),
            amount: remaining(w),
            historical,
            description: reset,
            help:
                `${reset} · observed ${env.date(w.observed_at)}${historical ? " · historical" : ""}` +
                (eta ? ` · estimated limit at current pace: ${env.date(at)}${w.estimate_note ?? ""}` : ""),
            eta,
        },
        detail,
        creditsOnly && !historical && remaining(w) === 0,
    );
}
function funds(env, account, state, detail, creditsOnly = false) {
    const b = account.budget;
    const historical = state.stale || account.platformRefreshFailed;
    return meter(
        {
            ...platform(account),
            percentDigits: 0,
            historical,
            help: b
                ? `${historical ? "Historical estimate" : "Estimated balance"} · costs through ${b.through_utc ? env.date(b.through_utc) : "Unknown"} · resets ${b.reset_at ? env.date(b.reset_at) : "Unknown"}`
                : "Platform budget unavailable",
        },
        detail,
        creditsOnly && !historical && b?.remaining_usd_nanos === 0,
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
function accountHeading(name, account, state, now) {
    const enabled = account.preference?.enabled !== false;
    const routing = account.routing ?? {};
    const valid = (at) => fresh(routing.observed_at, at) && (routing.valid_until == null || at < routing.valid_until);
    const items = [heading(name, { help: name, minW: 0, shrink: true, truncate: true, wrap: false })];
    if (!enabled) items.push(badge("Deactivated"));
    if (enabled && routing.best && valid(state.report.checked)) {
        const help = state.stale || !valid(now)
            ? "Last reported Best recommendation · cached snapshot"
            : "Best candidate for new dialogs";
        items.push(badge("Best", "success", help));
    }
    const guard = guardModels(account, now)[0];
    if (guard)
        items.push(badge(guard.label, guard.tone, `Model guard · ${guard.name}${state.stale ? " · cached snapshot" : ""}`));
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
    return ui.col({ ...grow, gap: 6 }, [
        ui.row({ key: "account-heading", w: "full", align: "center", gap: 6 }, items),
        price && caption(price),
    ]);
}
function hasCredits(c) {
    return c && (c.unlimited || (c.has_credits && (c.balance == null || c.balance > 0)));
}
function creditDollars(balance) {
    if (!Number.isFinite(balance)) return "available";
    // Display estimate only: 250 ChatGPT credits = $10.
    return balance < 25 ? "<$1" : `$${Math.floor(balance / 25)}`;
}
function chatgptBalance(env, account, state, creditsOnly, opacity = 1) {
    const c = account.chatgptCredits;
    if (!hasCredits(c)) return null;
    const amount = c.unlimited ? "unlimited" : creditDollars(c.balance);
    const note =
        state.stale || account.refreshFailed || !fresh(c.observed_at, env.now)
            ? " · historical"
            : c.spend_blocked
              ? " · spending limit reached"
              : "";
    return caption(`ChatGPT Credits: ${amount}${note}`, {
        ...(creditsOnly ? { color: "status-danger", weight: 700 } : {}),
        opacity,
        tabular: true,
        help: `${creditsOnly ? "Only ChatGPT Credits remain" : "Shared promotional and purchased credits"} · estimated USD · observed ${env.date(c.observed_at)}`,
    });
}
function footer(env, account, state, creditsOnly, opacity) {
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
    const recent = !state.stale && fresh(state.report.checked, env.now) && fresh(clients?.observed_at, env.now);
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
        chatgptBalance(env, account, state, creditsOnly, opacity),
        clients?.count != null &&
            ui.row(
                {
                    gap: 4,
                    align: "center",
                    opacity,
                    help: recent ? "Recently active API tokens" : "Historical client activity",
                },
                [
                    clients.count > 0 && dot(recent ? "status-success" : "text-faint"),
                    caption(`${env.count(clients.count)} ${clients.count === 1 ? "client" : "clients"}`),
                ],
            ),
    ]);
}

function meterColumns(width) {
    // Inside the card padding, allow 168 points per meter and 8 between meters.
    return Math.max(1, Math.floor((width - 32 + 8) / (168 + 8)));
}
function currentBudget(account, now) {
    const b = account.budget;
    if (account.platformRefreshFailed || (b?.reset_at != null && b.reset_at <= now)) return null;
    return Number.isFinite(b?.remaining_usd_nanos) ? b.remaining_usd_nanos : null;
}

// This describes reported capacity only. The Platform estimate is not a routing cap.
function capacity(account, state, now) {
    if (state.stale || !fresh(state.report.checked, now) || account.refreshFailed || account.preference?.enabled === false)
        return {};
    const exhausted = account.windows.filter((w) => w.window_minutes > 0 && current(w, now) && remaining(w) === 0);
    if (!exhausted.length) return {};
    // A connected Platform account with unknown or delayed costs may still have funds.
    if (account.platform && account.platformEnabled && currentBudget(account, now) !== 0) return {};
    const c = account.chatgptCredits;
    if (c && !fresh(c.observed_at, now)) return {};
    if (hasCredits(c) && !c.spend_blocked) return { creditsOnly: !(account.cooldown > now) };
    let until = account.cooldown > now ? account.cooldown : 0;
    for (const w of exhausted) {
        if (!Number.isFinite(w.reset_at)) return { vacation: true };
        until = Math.max(until, w.reset_at);
    }
    return { vacation: true, until };
}

function vacationBadge(env, until) {
    const text = until ? `On vacation until ${env.date(until)}` : "On vacation · reset time unknown";
    return ui.box({ pin: { top: 48, bottom: 32, left: 12, right: 12 }, center: true }, [
        ui.box({ role: "status", key: "vacation", rotate: -7, radius: 16, fill: "surface-1" }, [
            ui.row({ px: 14, py: 6, radius: 16, align: "center", gap: 7, fill: "status-warning-bg" }, [
                toneBorder("warning", 16),
                dot("status-warning"),
                figure(text, { weight: 650, textAlign: "center", shrink: true }),
            ]),
        ]),
    ]);
}
function accountCard(env, account, state, open) {
    const name = value(account.label);
    const limits = windows(account);
    const { vacation, until, creditsOnly } = capacity(account, state, env.now);
    // Apply opacity to content individually: the reset inventory stays readable.
    const opacity = vacation ? 0.42 : 1;
    const paused = !vacation && account.cooldown > env.now;
    const meters = limits.length
        ? limits.map((w) => quota(env, account, w, state, false, creditsOnly))
        : [caption(`Limits not reported · ${value(account.quotaStatus)}`)];
    // Keep an independent Platform estimate outside the Codex pause overlay.
    if (account.platform && !paused) meters.push(funds(env, account, state, false, creditsOnly));
    const columns = Math.min(meters.length, meterColumns(env.width));
    const contents = [
        ui.row({ w: "full", gap: 16, align: "start", opacity }, [
            accountHeading(name, account, state, env.now),
            iconButton(env.view, "chevron-right", `View ${name} details`, () => open(account.id), {
                key: `account-${account.id}`,
                disabled: state.profileChanged,
                help: "Account details",
            }),
        ]),
        ui.col({ w: "full", opacity }, [
            ui.col({ w: "full", gap: 8, opacity: paused ? 0.12 : 1, cols: columns }, meters),
            paused &&
                ui.box({ pin: { top: 0, bottom: 0, left: 0, right: 0 }, center: true }, [
                    figure(`Paused until ${env.date(account.cooldown)}`, {
                        textAlign: "center",
                        weight: 530,
                        help: `Cooldown source: ${account.cooldownSource || "Not reported"}`,
                    }),
                ]),
        ]),
        account.platform && paused && funds(env, account, state, false),
        footer(env, account, state, creditsOnly, opacity),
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
    if (events.length) contents.push(ui.col({ w: "full", gap: 8, mt: -8, opacity }, events));
    const card = ui.col({ ...panel, pad: 16, gap: 12 }, contents);
    return vacation ? ui.box({ w: "full" }, [card, vacationBadge(env, until)]) : card;
}

function summaryBar(label, amount, description, help) {
    const tone = meterTone(amount);
    const text = percent(amount);
    return ui.col({ ...panel, minW: 0, pad: 16, gap: 6, help }, [
        ui.row({ w: "full", align: "center", justify: "between", gap: 4, wrap: true }, [
            figure(label),
            figure(text, { color: tone, weight: 700, size: 13 }),
        ]),
        // ui.progressBar requires contract 1.22. Percentage widths work on 1.19.
        ui.row({ w: "full", h: 6, radius: 3, fill: "surface-4", role: "img", label: `${label} remaining: ${text}` }, [
            amount > 0 && ui.box({ w: `${amount}%`, h: 6, radius: 3, fill: tone }),
        ]),
        caption(description, { tabular: true }),
    ]);
}

function poolSummary(env, accounts) {
    // Older routers do not send capacity. Keep their existing price-weighted view.
    const reportsCapacity = accounts.some((account) => account.weeklyCapacity !== undefined);
    let weekly = 0,
        weeklyCapacity = 0,
        weeklyAccounts = 0,
        pace = 0,
        consuming = 0,
        nextReset = Infinity,
        budget = 0,
        initial = 0,
        platforms = 0;
    for (const account of accounts) {
        if (account.preference?.enabled === false) continue;
        const funds = currentBudget(account, env.now);
        const allowance = account.budget?.initial_usd_nanos;
        if (account.platform && account.platformEnabled && funds != null && Number.isFinite(allowance) && allowance > 0) {
            budget += funds;
            initial += allowance;
            platforms++;
        }
        if (account.refreshFailed) continue;
        const week = account.windows.find((w) => w.window_minutes === 10080 && current(w, env.now));
        const amount = week && remaining(week);
        const price = account.subscription?.plan_usd;
        const weight = reportsCapacity ? account.weeklyCapacity : (Number.isFinite(price) && price > 0 ? price : 20);
        if (amount == null || !Number.isFinite(weight) || weight <= 0) continue;
        weekly += amount * weight;
        weeklyCapacity += weight;
        weeklyAccounts++;
        if (Number.isFinite(week.reset_at)) nextReset = Math.min(nextReset, week.reset_at);
        if (week.estimate_valid_until > env.now && week.pace_per_hour > 0) {
            pace += week.pace_per_hour * weight;
            consuming++;
        }
    }
    const items = [];
    const count = (n) => `${env.count(n)} ${n === 1 ? "account" : "accounts"}`;
    if (weeklyAccounts) {
        // Idle accounts contribute their reserve without an ETA.
        let description = weekly === 0 ? "Depleted" : "Pace unavailable";
        let help = reportsCapacity
            ? `Weekly quota remaining across ${count(weeklyAccounts)} with known capacity, weighted by weekly allowance`
            : `Weekly quota remaining across ${count(weeklyAccounts)}, weighted by plan price`;
        if (weekly > 0 && pace > 0) {
            const seconds = (weekly / pace) * 3600;
            const resetFirst = env.now + seconds >= nextReset;
            description = `${estimateDuration(seconds, true)} ${resetFirst ? "of usage" : "left"}`;
            help += ` · at the current pace measured on ${count(consuming)}, excluding future resets`;
            if (resetFirst) help += ` · next weekly reset ${env.date(nextReset)}`;
        }
        items.push(summaryBar("Weekly", weekly / weeklyCapacity, description, help));
    }
    if (platforms) {
        const total = platform({ budget: { remaining_usd_nanos: budget, initial_usd_nanos: initial } });
        items.push(
            summaryBar(
                total.label,
                total.amount,
                total.description,
                `Estimated Platform balance across ${count(platforms)}`,
            ),
        );
    }
    if (!items.length) return null;
    const cols = env.width < 320 ? 1 : items.length;
    return ui.col({ key: "pool-summary", w: "full", gap: 12, cols }, items);
}

function routerHeader(env, state, recent) {
    const report = state.report;
    const suffix = state.stale ? " · cached snapshot" : report.status === "Ready" ? "" : ` · ${report.status}`;
    const count = (limit) => `${env.count(limit?.active_for_user)}/${env.count(limit?.per_user_limit)}`;
    return ui.row({ key: "router-header", w: "full", align: "center", gap: 12 }, [
        env.logo != null && ui.image({ image: env.logo, w: 33, h: 40, fit: "contain" }),
        ui.col({ ...grow, gap: 2 }, [
            ui.row({ w: "full", align: "center", justify: "between", wrap: true, gap: 6 }, [
                heading(`ExetRouter v${value(report.version).replace(/^v/, "")}${suffix}`, {
                    weight: 600,
                    lineHeight: 20,
                    color: recent && report.status !== "Ready" ? "status-warning" : "text-chrome",
                }),
                caption(recent ? "Updated just now" : "Cached snapshot", {
                    size: 11,
                    wrap: false,
                    noWrap: true,
                    help: `Snapshot ${env.date(report.checked)}. Public API readiness and inference are not checked.`,
                }),
            ]),
            caption(`Generations ${count(report.limits.generations)} · WebSockets ${count(report.limits.websockets)}`, {
                lineHeight: 18,
                help: "Per-user limits",
            }),
        ]),
    ]);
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
    return ui.col({ w: "full", gap: 12 }, [
        warning,
        routerHeader(env, state, recent),
        recent && poolSummary(env, report.accounts),
        report.accounts.length
            ? ui.virtualList({
                  count: report.accounts.length,
                  gap: 8,
                  w: "full",
                  estimatedRowHeight: meterColumns(env.width) === 1 ? 190 : 146,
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
    let shortColor = 0;
    const series = [...kinds.values()]
        .filter((line) => line.minutes > 0 && line.samples.size)
        .sort((a, b) => windowOrder(a.minutes) - windowOrder(b.minutes))
        .map((line) => ({
            name: duration(line.minutes),
            color: colors[line.minutes >= 10080 ? 1 : shortColor++ % 2],
            points: [...line.samples.values()].sort((a, b) => a.at - b.at),
            samples: line.samples,
            stepped: false,
            percentDigits: 1,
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
        if (samples.size)
            series.push({ name: "Platform API", color: "#d2b47d", samples, points, stepped: true, percentDigits: 0 });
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
                const { creditsOnly } = capacity(a, state, env.now);
                const meters = windows(a).map((w) => quota(env, a, w, state, true, creditsOnly));
                if (a.platform) meters.push(funds(env, a, state, true, creditsOnly));
                if (meters.length) items.push(ui.col({ w: "full", gap: 8, cols: Math.min(2, meters.length) }, meters));
                const balance = chatgptBalance(env, a, state, creditsOnly);
                if (balance) items.push(balance);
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

module.exports = { overview, indicator, accountDialog, routerLogo };
