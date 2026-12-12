// The dimensions here follow opencode-desktop/src/window.css. Rune supplies
// the palette, controls, text shaping, focus handling and floating surfaces.
const ui = require("@opencode/ui");

const grow = { grow: 1, shrink: true, minW: 0 };
/** @type {UiBoxProps} */
const panel = { w: "full", fill: "surface-1", border: "border-weak", borderWidth: 0.5, radius: 8 };

function body(text, props) {
    return ui.text(text, {
        size: 13,
        weight: 440,
        lineHeight: 20,
        tracking: -0.04,
        color: "text-chrome",
        wrap: true,
        ...props,
    });
}
function heading(text, props) {
    return body(text, { role: "heading", weight: 530, lineHeight: 16, ...props });
}
function caption(text, props) {
    return body(text, { size: 12, lineHeight: 16, color: "text-muted", ...props });
}
function figure(text, props) {
    return caption(text, { tabular: true, weight: 500, color: "text-chrome", ...props });
}
function dot(color, size = 6) {
    return ui.box({ w: size, h: size, radius: size / 2, fill: color });
}
// Rune exposes a tone's foreground and background, but not its subtle border.
// Tint just the hairline, leaving the content at full contrast in both themes.
/** @param {"success" | "warning" | "danger"} tone */
function toneBorder(tone, radius) {
    return ui.box({
        pin: { top: 0, right: 0, bottom: 0, left: 0 },
        radius,
        border: `status-${tone}`,
        borderWidth: 0.5,
        opacity: 0.35,
    });
}
/**
 * @param {"success" | "warning" | "danger"} [tone]
 * @param {string} [help]
 */
function badge(text, tone, help) {
    return ui.row(
        {
            align: "center",
            h: 16,
            px: 5,
            radius: 2,
            borderWidth: tone ? undefined : 1,
            border: tone ? undefined : "border-base",
            fill: tone ? `status-${tone}-bg` : "surface-2",
            help,
        },
        [
            tone && toneBorder(tone, 2),
            caption(text, {
                color: tone ? `status-${tone}` : "text-muted",
                size: 11,
                weight: 530,
                lineHeight: 12,
                tracking: 0.05,
                tabular: true,
                wrap: false,
                noWrap: true,
            }),
        ],
    );
}

/** @param {"success" | "warning" | "danger" | null} [tone] */
function notice(message, actions, tone = "warning") {
    /** @type {Color} */
    const color = tone ? `status-${tone}` : "text-muted";
    return ui.row(
        {
            role: tone === "danger" ? "alert" : "status",
            w: "full",
            align: "start",
            pad: 13,
            gap: 8,
            border: tone ? undefined : "border-weak",
            borderWidth: tone ? undefined : 0.5,
            radius: 6,
            fill: tone ? `status-${tone}-bg` : "surface-1",
        },
        [
            tone && toneBorder(tone, 6),
            ui.icon(tone ? "circle-exclamation" : "info", { size: 16, color, mt: 2 }),
            ui.col(grow, [
                caption(message, { w: "full", color, lineHeight: 20 }),
                actions && ui.row({ w: "full", gap: 8, wrap: true, align: "center" }, actions),
            ]),
        ],
    );
}
function empty(title, description, icon = "archive") {
    return ui.col({ role: "status", w: "full", py: 48, gap: 8, align: "center" }, [
        ui.icon(icon, { size: 24, color: "icon-weak", mb: 4 }),
        heading(title, { textAlign: "center", lineHeight: 20 }),
        body(description, { w: "full", maxW: 360, textAlign: "center", color: "text-muted" }),
    ]);
}
function loading(message) {
    return ui.row({ role: "status", w: "full", py: 48, gap: 8, center: true }, [
        ui.loader({ size: 16 }),
        body(message, { color: "text-muted" }),
    ]);
}
function readState(noun, pending, failed, data) {
    if (pending && !data) return loading(`Loading ${noun}…`);
    if (failed) {
        return notice(
            `Could not load ${noun}. Check your exr profile and connection.` +
                (data ? " Previous data is shown below." : ""),
        );
    }
    return null;
}

function section(title, children, action, description) {
    return ui.col({ w: "full", gap: 16 }, [
        ui.row({ w: "full", align: "start", gap: 16 }, [
            ui.col({ ...grow, gap: 8 }, [heading(title), description && caption(description)]),
            action && ui.row({ mt: -4 }, [action]),
        ]),
        ...children,
    ]);
}
function fields(rows, columns = 2, lineHeight = 16) {
    return ui.col(
        { w: "full", cols: columns, gap: 16 },
        rows.map(([label, text]) =>
            ui.col({ minW: 0, gap: 4 }, [caption(label, { lineHeight }), figure(text, { lineHeight })]),
        ),
    );
}

// Keep a single scroller per pane even for long catalogs and token lists.
function list(key, items, version, estimate, render, fallback) {
    return ui.col({ ...panel, key, px: 16 }, [
        items.length
            ? ui.virtualList({
                  count: items.length,
                  w: "full",
                  scrollY: false,
                  estimatedRowHeight: estimate,
                  version,
                  renderRow: (index) =>
                      ui.col({ w: "full" }, [
                          index > 0 && ui.box({ w: "full", h: 1, fill: "border-base" }),
                          render(items[index], index),
                      ]),
              })
            : fallback,
    ]);
}
function row(title, description, controls, gap = 16) {
    return ui.row({ w: "full", align: "center", py: 16, gap, wrap: true }, [
        ui.col({ ...grow, w: 116, gap: 8 }, [
            typeof title === "string" ? heading(title, { w: "full" }) : title,
            description && ui.col({ w: "full", gap: 4 }, description),
        ]),
        controls && ui.row({ align: "center", gap: 8, wrap: true, justify: "end" }, controls),
    ]);
}
function button(view, text, run, props) {
    return ui.button({ text, size: "small", variant: "neutral", onPress: view.Handler(run), ...props });
}
function iconButton(view, icon, label, run, props) {
    return ui.iconButton({
        icon,
        label,
        help: label,
        variant: "ghost",
        size: "small",
        onPress: view.Handler(run),
        ...props,
    });
}

// One roving stop per strip. The host owns focus traversal; arrow selection
// and Home/End also change the view, as in the Electron tab group.
function segments(env, key, label, options, selected, pick, tabs = false) {
    const { view, layout } = env;
    // Let all five tabs and the update dot fit before falling back to scroll.
    const compact = tabs && env.width < 338;
    function select(index, focus) {
        const value = options[index].value;
        if (value !== selected) pick(value);
        if (focus) layout.Focus(`${key}-${value}`);
    }
    return ui.frame(
        {
            key,
            label,
            role: "group",
            direction: "row",
            align: "center",
            focusGroup: true,
            gap: compact ? 4 : 6,
            ...(tabs ? { ...grow, h: 32, px: compact ? 4 : 8, scrollX: true } : { wrap: true }),
        },
        options.map(({ value, label, attention }, index) => {
            const active = selected === value;
            // Keep host selection and roving focus on the frame. The inner row
            // paints the line/pill style over Rune's default selected background.
            const face = ui.frame(
                {
                    direction: "row",
                    px: compact ? 2 : 6,
                    center: true,
                    gap: compact ? 4 : 6,
                    h: tabs ? 32 : 24,
                    pt: tabs ? 2 : 0,
                    radius: tabs ? 0 : 4,
                    fill: active ? (tabs ? "bg-base" : "surface-3") : undefined,
                    // Reserve the border so selection never shifts adjacent labels.
                    border: active ? (tabs ? "text-faint" : "border-weak") : "#00000000",
                    borderSides: tabs ? [0, 0, 1, 0] : undefined,
                },
                [
                    body(label, {
                        lineHeight: 16,
                        wrap: false,
                        noWrap: true,
                        color: active ? "text-chrome" : "text-muted",
                        hoverGroupColor: "text-chrome",
                    }),
                    attention &&
                        ui.box({
                            w: 5,
                            h: 5,
                            radius: 2.5,
                            fill: "status-warning",
                            label: "Update available",
                            help: "Update available",
                        }),
                ],
            );
            return ui.frame(
                {
                    key: `${key}-${value}`,
                    role: tabs ? "tab" : "radio",
                    label,
                    selected: active,
                    radius: tabs ? 0 : 4,
                    hover: tabs ? undefined : "surface-3",
                    hoverGroup: true,
                    focusable: true,
                    hoverTransition: "instant",
                    onPress: view.Handler(() => select(index, false)),
                    keys: ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End"],
                    onKey: view.Handler(({ keyName }) => {
                        const n = options.length;
                        if (keyName === "Home") select(0, true);
                        if (keyName === "End") select(n - 1, true);
                        if (keyName === "ArrowLeft" || keyName === "ArrowUp") select((index + n - 1) % n, true);
                        if (keyName === "ArrowRight" || keyName === "ArrowDown") select((index + 1) % n, true);
                    }),
                },
                [face],
            );
        }),
    );
}
function menuSelect(env, key, label, options, current, onPick) {
    const selected = options.find((item) => item.value === current);
    const title = `${label}: ${selected?.label ?? current}`;
    return ui.frame(
        {
            key,
            role: "button",
            label: title,
            menuTrigger: true,
            direction: "row",
            gap: 6,
            px: 9,
            h: 24,
            radius: 4,
            align: "center",
            hover: "surface-hover",
            press: "surface-press",
            maxW: Math.min(256, env.width),
            shrink: true,
            onPress: env.view.Handler(async () => {
                const id = await env.menu.OpenAsync({
                    anchorKey: key,
                    label,
                    side: "bottom",
                    align: "start",
                    items: options.map((o, i) => ({ id: String(i), title: o.label, checked: current === o.value })),
                });
                if (id != null && options[Number(id)]) onPick(options[Number(id)].value);
            }),
        },
        [
            body(title, { ...grow, weight: 530, tabular: true, truncate: true, wrap: false }),
            ui.icon("chevron-down", { size: 16, color: "icon-base" }),
        ],
    );
}
const periods = [
    { value: "24h", label: "24 hours" },
    { value: "7d", label: "7 days" },
    { value: "30d", label: "30 days" },
    { value: "90d", label: "90 days" },
];
function ranges(env, label, range, latestEnd, pending, update, extra) {
    const { period, before, anchor } = range;
    const span = (period === "24h" ? 1 : Number(period.slice(0, -1))) * 86400;
    const end = before ?? latestEnd;
    return ui.row({ w: "full", gap: 12, wrap: true, align: "center", justify: "between" }, [
        segments(env, "period", `${label} period`, periods, period, (period) => update({ period })),
        ui.row({ gap: 8, grow: 1, minW: extra ? 180 : 56, justify: "end", align: "center" }, [
            iconButton(
                env.view,
                "chevron-left",
                `Previous ${label.toLowerCase()} interval`,
                () => {
                    update({ period, anchor: anchor ?? end, before: end - span });
                },
                { disabled: pending || end < span * 2 },
            ),
            iconButton(
                env.view,
                "chevron-right",
                `Next ${label.toLowerCase()} interval`,
                () => {
                    const next = end + span;
                    update(next >= (anchor ?? latestEnd) ? { period } : { period, anchor, before: next });
                },
                { disabled: pending || before == null },
            ),
            extra,
        ]),
    ]);
}

module.exports = {
    grow,
    panel,
    body,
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
    list,
    row,
    button,
    iconButton,
    segments,
    menuSelect,
    ranges,
};
