const ui = require("@opencode/ui");
const {
    caption,
    figure,
    heading,
    grow,
    badge,
    section,
    fields,
    empty,
    readState,
    list,
    segments,
    menuSelect,
    ranges,
} = require("./components");
const { createChart, chartPanel, colors, ceiling } = require("./chart");
const { value, compact, dollars } = require("./format");

const groups = [
    { value: "total", label: "Total" },
    { value: "user", label: "User" },
    { value: "model", label: "Model" },
    { value: "token", label: "Token" },
];
const metrics = [
    { value: "total_tokens", label: "Tokens" },
    { value: "requests", label: "Requests" },
    { value: "estimated_usd", label: "USD estimate" },
];
function unpriced(row) {
    return row.unpriced_requests ?? (row.estimated_usd == null ? (row.requests ?? 0) : 0);
}
function stat(key, label, amount, description, help) {
    return ui.row({ key, w: "full", gap: 8, wrap: true, align: "center" }, [
        caption(label),
        figure(amount, { help }),
        caption("·"),
        caption(description),
    ]);
}
function groupName(row, group) {
    return value(row.display_name ?? (group === "token" ? "Label unavailable" : row.name));
}
function activity(env, report, rows, group, metric) {
    const usd = metric === "estimated_usd";
    const tokens = metric === "total_tokens";
    const buckets = (report.timeline || []).filter((b) => b.from_utc <= env.now);
    if (!rows.length || !buckets.length) return null;
    const keys = (report.rows || []).map((r) => r.name).sort();
    const series = rows.map((r) => ({
        name: groupName(r, group),
        key: r.name,
        color: colors[(keys.indexOf(r.name) + (tokens ? 1 : 0)) % colors.length],
        points: [],
        samples: new Map(),
    }));
    const byName = new Map(series.map((line) => [line.key, line]));
    const first = buckets[0].from_utc;
    const step = buckets.length > 1 ? buckets[1].from_utc - first : buckets[0].to_utc - first || 3600;
    const hourly = report.period === "day" || report.period === "24h" || (report.period == null && step === 3600);
    const tooltipEnds = {};
    for (const bucket of buckets) {
        const at = bucket.from_utc;
        if (hourly) tooltipEnds[at] = bucket.to_utc ?? at + step;
        for (const row of bucket.rows || []) {
            const line = byName.get(row.name);
            if (!line) continue;
            const sample = line.samples.get(at) ?? { at };
            const n = tokens
                ? row.input_tokens == null && row.output_tokens == null
                    ? null
                    : (row.input_tokens ?? 0) + (row.output_tokens ?? 0)
                : row[metric];
            if (Number.isFinite(n)) sample.n = (sample.n ?? 0) + n;
            if (usd && unpriced(row)) sample.partial = true;
            line.samples.set(at, sample);
        }
        // A missing series had no requests. A present entry without usage
        // is unknown and breaks the plotted line.
        for (const line of series) {
            if (!line.samples.has(at)) line.samples.set(at, { at, n: 0 });
            line.points.push(line.samples.get(at));
        }
    }
    return {
        key: `usage:${metric}`,
        first,
        last: buckets[buckets.length - 1].from_utc,
        step,
        series,
        peak: ceiling(series, usd ? 0 : 1),
        timeStyle: hourly ? "time" : "monthDay",
        tooltipEnds,
        title: tokens ? "Reported tokens" : usd ? "Standard API equivalent (USD)" : "Requests",
        subtitle: hourly ? "Hourly activity" : "Daily activity",
        formatScale: usd ? dollars : compact,
        formatValue: usd ? dollars : (n) => `${env.count(n)} ${tokens ? "tokens" : "requests"}`,
    };
}

function breakdown(env, rows, group) {
    return section(
        "Breakdown",
        [
            list(
                "usage-breakdown",
                rows,
                env.version,
                220,
                (r) =>
                    ui.col({ w: "full", py: 16, gap: 16 }, [
                        ui.row({ w: "full", gap: 8, align: "center" }, [
                            heading(groupName(r, group), { ...grow, lineHeight: 20 }),
                            badge(`${env.count(r.requests)} requests`),
                        ]),
                        fields(
                            [
                                ["Input", env.count(r.input_tokens)],
                                ["Output", env.count(r.output_tokens)],
                                ["Cached input", env.count(r.cached_input_tokens)],
                                ["Total", env.count(r.total_tokens)],
                                [
                                    "API equivalent",
                                    dollars(r.estimated_usd) +
                                        (r.estimated_usd != null && unpriced(r) ? " (partial)" : ""),
                                ],
                            ],
                            env.wide ? 4 : 2,
                            20,
                        ),
                    ]),
                empty("No requests in this period", "Try a wider time period to see earlier activity."),
            ),
        ],
        null,
        group === "token" ? "Only your API tokens are included." : null,
    );
}

module.exports = function usageView(ctx, redraw) {
    const graph = createChart(ctx, redraw);
    let series = "",
        previous = null;
    function select(key) {
        series = key;
        redraw();
    }
    function render(env, state) {
        const { report, group, metric, range, reading, failed, reportGroup, setRange, setGroup, setMetric } = state;
        const controls = ranges(
            env,
            "Usage",
            range,
            report?.to_utc ?? env.now,
            reading,
            setRange,
            menuSelect(env, "usage-group", "Group", groups, group, (next) => {
                series = "";
                setGroup(next);
            }),
        );
        const top = [controls, readState("usage", reading, failed, report)];
        if (!report) return ui.col({ w: "full", gap: 12 }, top);
        const all = report.rows ?? [];
        const selected = all.find((row) => row.name === series) ?? (all.length > 8 ? all[0] : null);
        const options = all.map((r) => ({ value: r.name, label: groupName(r, reportGroup) }));
        if (all.length <= 8) options.unshift({ value: "", label: "All groups" });
        top.push(
            ui.row({ w: "full", wrap: true, gap: 12, align: "center", justify: "between" }, [
                segments(env, "usage-metric", "Activity metric", metrics, metric, setMetric),
                all.length > 1 && menuSelect(env, "usage-series", "Series", options, selected?.name ?? "", select),
            ]),
        );

        if (previous?.report !== report || previous.metric !== metric || previous.selected !== selected) {
            const rows = selected ? [selected] : all;
            let requests = 0,
                tokens = 0,
                missing = 0,
                estimate = null;
            for (const row of rows) {
                requests += row.requests ?? 0;
                tokens += (row.input_tokens ?? 0) + (row.output_tokens ?? 0);
                missing += unpriced(row);
                if (row.estimated_usd != null) estimate = (estimate ?? 0) + row.estimated_usd;
            }
            previous = {
                report,
                metric,
                selected,
                requests,
                tokens,
                missing,
                estimate,
                data: activity(env, report, rows, reportGroup, metric),
            };
        }
        const { data, requests, tokens, missing, estimate } = previous;
        return ui.col({ w: "full", gap: 24 }, [
            ui.col({ w: "full", gap: 12 }, [
                ui.col({ w: "full", gap: 8 }, top),
                ui.col({ key: "usage-summary", w: "full", gap: 8 }, [
                    stat("usage-requests", "Requests", compact(requests), selected ? "Selected group" : "All groups"),
                    stat(
                        "usage-reported-tokens",
                        "Reported tokens",
                        compact(tokens),
                        "Input + output",
                        env.count(tokens),
                    ),
                    stat(
                        "usage-estimate",
                        "API equivalent",
                        dollars(estimate),
                        missing ? `${env.count(missing)} requests not priced` : "Standard USD estimate",
                    ),
                ]),
            ]),
            ui.col({ w: "full", gap: 16 }, [
                data
                    ? graph.render(env, data)
                    : ui.col(chartPanel, [
                          empty(
                              "No activity yet",
                              "Activity will appear here when requests are recorded in this period.",
                          ),
                      ]),
                ui.col({ w: "full" }, [
                    metric === "estimated_usd" &&
                        caption(
                            "Estimated with published OpenAI standard API prices per model, input/output and cached tokens; long-context rates apply above 272K input tokens. Not actual ChatGPT subscription spending. Unpriced requests are excluded, not counted as $0.",
                        ),
                    caption(
                        `${env.date(report.from_utc)} – ${env.date(report.to_utc)}${report.timezone ? " · " + report.timezone : ""}`,
                    ),
                ]),
            ]),
            breakdown(env, all, reportGroup),
        ]);
    }
    return render;
};
