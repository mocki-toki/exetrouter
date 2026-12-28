// Only numeric geometry and the fixed series palette enter the SVG. Labels,
// ticks, the inspection cursor and its tooltip are native, theme-aware nodes.
const ui = require("@opencode/ui");
const { caption, dot, figure, grow, heading, panel } = require("./components");
const { percent } = require("./format");
const colors = ["#84becb", "#aaa3e6", "#8fc9a4", "#e4bd79", "#e39393", "#85a8e1", "#cf9dc6", "#c5c48d"];

// The plot and its empty state include the one-point rim in their inset.
const chartPanel = { ...panel, borderWidth: 1, pad: 17 };

function ceiling(series, minimum) {
    let peak = minimum;
    for (const line of series) {
        for (const point of line.points) {
            if (Number.isFinite(point.n)) peak = Math.max(peak, point.n);
        }
    }
    if (peak === 0) return 1;
    const magnitude = 10 ** Math.floor(Math.log10(peak));
    return [1, 2, 5, 10].find((n) => n * magnitude >= peak) * magnitude;
}

function drawing({ series, peak, first, last, step, history }) {
    const cap = history ? "butt" : "round";
    const radius = history ? 2.5 : 3;
    const svg = ['<svg xmlns="http://www.w3.org/2000/svg" width="1212" height="380" viewBox="0 0 606 190">'];
    const y = (n) => (187 - 184 * Math.min(1, Math.max(0, n / peak))).toFixed(2);
    for (const line of series) {
        const path = [];
        const isolated = [];
        let previous = null;
        let length = 0;
        function end() {
            if (length === 1) isolated.push(previous);
            length = 0;
            previous = null;
        }
        for (const point of line.points) {
            if (!Number.isFinite(point.at) || point.at < first || point.at > last || !Number.isFinite(point.n)) {
                end();
                continue;
            }
            const x = (3 + (600 * (point.at - first)) / Math.max(1, last - first)).toFixed(2);
            if (previous && !line.stepped && (point.at - previous.at > step || previous.minutes !== point.minutes))
                end();
            if (previous && line.stepped) path.push(`H${x}`);
            const py = y(point.n);
            path.push(`${previous ? "L" : "M"}${x} ${py}`);
            previous = { x, y: py, at: point.at, minutes: point.minutes };
            length++;
        }
        end();
        if (path.length)
            svg.push(
                `<path d="${path.join(" ")}" fill="none" stroke="${line.color}" stroke-width="1.7" stroke-linecap="${cap}" stroke-linejoin="round"/>`,
            );
        for (const p of isolated) svg.push(`<circle cx="${p.x}" cy="${p.y}" r="${radius}" fill="${line.color}"/>`);
    }
    svg.push("</svg>");
    return svg.join("");
}

function legendItem(line) {
    return ui.row({ align: "center", gap: 6, shrink: true, minW: 0 }, [
        dot(line.color),
        caption(line.name, { shrink: true, minW: 0 }),
    ]);
}

function chartHeader(title, series, subtitle) {
    return ui.row({ w: "full", wrap: true, gap: 12, align: "center", justify: "between" }, [
        ui.col({}, [heading(title, { lineHeight: 20 }), subtitle && caption(subtitle)]),
        ui.row({ shrink: true, minW: 0, wrap: true, gap: 14, align: "center" }, series.map(legendItem)),
    ]);
}

// A change in the plotted data replaces the image. Moving the cursor doesn't
// reallocate an SVG or decode thousands of history points on each frame.
function createChart(ctx, redraw) {
    const images = ctx.GetService("Images");
    let handle = null,
        cached = null,
        selection = null;
    function select(next) {
        if (selection !== next) {
            selection = next;
            redraw();
        }
    }
    function clear() {
        if (handle != null) images.Release(handle);
        handle = cached = selection = null;
    }
    ctx.FocusChanged.Connect((focused) => {
        if (!focused) select(null);
    });

    function render(env, data) {
        const { view, layout } = env;
        const { first, last, step, series, history, formatScale, timeStyle } = data;
        if (!Number.isFinite(first) || !Number.isFinite(last) || !Number.isFinite(step) || step <= 0 || last < first) {
            return caption("No observations in this interval.");
        }
        if (cached !== data) {
            if (cached?.key !== data.key) selection = null;
            if (handle != null) images.Release(handle);
            cached = data;
            handle = images.FromSvg(drawing(data));
        }
        if (handle == null) return caption("Chart unavailable.");
        const end = Math.floor((last - first) / step);
        // History holds an absolute bucket. Usage follows its index as the
        // rolling interval advances under the cursor.
        let index = selection;
        if (index != null) {
            index = history ? (index - first) / step : Math.min(index, end);
            if (!Number.isInteger(index) || index < 0 || index > end) index = null;
        }
        const move = (i) => select(history ? first + i * step : i);
        const point = ({ nx }) => {
            if (Number.isFinite(nx)) move(Math.round(Math.min(1, Math.max(0, (nx * 606 - 3) / 600)) * end));
        };
        // Scale the 600 × 184 plot against the 668-unit reference width.
        // Leave the SVG's three-point inset on each side for isolated points.
        // The labels stay native and legible even in a narrow side panel.
        const innerWidth = env.width - 2 * chartPanel.pad;
        const scale = innerWidth / 668;
        const height = Math.max(68, Math.round(190 * scale));
        const size = Math.max(9, Math.min(12, Math.round(11 * scale)));
        const lineHeight = size + 2;
        const labelStyle = { size, lineHeight, tabular: true, noWrap: true, wrap: false };
        const labels = [],
            grid = [];
        let axis = 34 * scale;
        for (let i = 4; i >= 0; i--) {
            const label = formatScale((i * data.peak) / 4);
            axis = Math.max(axis, label.length * size * 0.61);
            labels.push(caption(label, labelStyle));
            grid.push(ui.box({ w: "full", h: 0.5, fill: "border-base" }));
        }
        const gap = Math.max(5, 7 * scale);
        const right = 21 * scale;
        const width = innerWidth - axis - gap - right;
        const tickCount = Math.max(
            2,
            Math.min(history ? 8 : 5, Math.floor(width / (size * (timeStyle === "time" ? 5.3 : 4.5)))),
        );
        const ticks = [];
        // Space anchors by bucket index, independent of how wide the dates are.
        const tickWidth = size * 6;
        let previous = -1;
        for (let i = 0; i < tickCount; i++) {
            const tick = Math.round((end * i) / (tickCount - 1));
            if (tick === previous) continue;
            if (previous >= 0) ticks.push(ui.spacer({ grow: tick - previous }));
            const align = tick === 0 ? "start" : tick === end ? "end" : "center";
            const left = align === "start" ? 0 : align === "end" ? -tickWidth : -tickWidth / 2;
            ticks.push(
                ui.box({ w: 0, h: lineHeight }, [
                    caption(env.date(first + tick * step, timeStyle), {
                        ...labelStyle,
                        w: tickWidth,
                        pin: { top: 0, left },
                        textAlign: align,
                    }),
                ]),
            );
            previous = tick;
        }
        const plot = [
            ui.col({ w: "full", key: "chart-grid", h: height, py: (height * 3) / 190, justify: "between" }, grid),
            ui.surface({
                key: "chart-surface",
                image: handle,
                fit: "fill",
                w: "full",
                h: height,
                mt: -height,
                label: data.title,
                cursor: "crosshair",
                onPointerMove: view.Handler(point),
                onPointerDown: view.Handler((event) => {
                    layout.Focus("chart-inspector");
                    point(event);
                }),
            }),
        ];
        if (index != null) {
            const at = first + index * step;
            const x = (3 + (600 * index) / Math.max(1, end)) / 606;
            const time = env.date(
                data.tooltipEnds?.[at] ?? at,
                history || timeStyle === "time" ? "monthDayTime" : "monthDay",
            );
            const tooltip = [figure(time, { weight: 530 })];
            const marks = [ui.box({ w: 1, h: "full", fill: "border-strong" })];
            for (const line of series) {
                const sample = line.samples.get(at);
                const n = sample?.n;
                const text = history
                    ? n == null
                        ? "Not observed"
                        : percent(n, line.percentDigits)
                    : data.formatValue(n) + (sample?.partial ? " (partial)" : "");
                tooltip.push(
                    ui.row({ w: "full", align: "center", gap: 8, justify: "between", wrap: true }, [
                        legendItem(line),
                        caption(text, { tabular: true, color: n == null ? "text-muted" : "text-chrome" }),
                    ]),
                );
                if (Number.isFinite(n)) {
                    const y = (height * (187 - 184 * Math.min(1, Math.max(0, n / data.peak)))) / 190;
                    marks.push(
                        ui.box({
                            pin: { left: -3, top: y - 3.5 },
                            w: 7,
                            h: 7,
                            radius: 3.5,
                            fill: line.color,
                            border: "bg-base",
                            borderWidth: 1,
                        }),
                    );
                }
            }
            marks.push(
                ui.tooltip(
                    {
                        key: "chart-tooltip",
                        open: true,
                        side: x > 0.5 ? "left" : "right",
                        align: "start",
                        gap: 24,
                        pin: { left: 0, top: 8 },
                    },
                    [ui.box({ w: 1, h: 1 }), ui.col({ role: "status", gap: history ? 8 : 12, w: 212 }, tooltip)],
                ),
            );
            plot.push(
                ui.row({ w: "full", h: height, mt: -height }, [
                    ui.spacer({ grow: x }),
                    ui.col({ w: 1, h: height }, marks),
                    ui.spacer({ grow: 1 - x }),
                ]),
            );
        }
        const labelOverhang = lineHeight / 2 - (height * 3) / 190;
        return ui.col({ ...chartPanel, gap: history ? 0 : 12 }, [
            history ? caption("Left") : chartHeader(data.title, series, data.subtitle),
            ui.col(
                {
                    w: "full",
                    pt: 4 + Math.max(0, 17 * scale - labelOverhang),
                    pr: right,
                    pb: 8 + Math.max(0, 13 * scale - lineHeight / 2),
                    gap: Math.max(4, 20 * scale - lineHeight / 2 - labelOverhang),
                },
                [
                    ui.row({ w: "full", align: "center", gap }, [
                        ui.col({ w: axis, h: height + 2 * labelOverhang, align: "end", justify: "between" }, labels),
                        ui.frame(
                            {
                                ...grow,
                                key: "chart-inspector",
                                h: height,
                                focusable: true,
                                label: `${data.title}. Use left and right arrows to inspect an interval.`,
                                onHover: view.Handler(({ entered }) => {
                                    if (!entered) select(null);
                                }),
                                keys: ["ArrowLeft", "ArrowRight", "Home", "End", "Escape"],
                                onKey: view.Handler(({ keyName }) => {
                                    if (keyName === "Home") move(0);
                                    if (keyName === "End") move(end);
                                    if (keyName === "Escape") select(null);
                                    if (keyName === "ArrowLeft") move(Math.max(0, (index ?? end) - 1));
                                    if (keyName === "ArrowRight") move(Math.min(end, (index ?? end) + 1));
                                }),
                            },
                            plot,
                        ),
                    ]),
                    ui.row({ w: "full", pl: axis + gap + (width * 3) / 606, pr: (width * 3) / 606 }, ticks),
                ],
            ),
        ]);
    }
    return { render, clear };
}

module.exports = { createChart, chartHeader, chartPanel, colors, ceiling };
