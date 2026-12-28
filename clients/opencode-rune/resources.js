const ui = require("@opencode/ui");
const {
    grow,
    panel,
    heading,
    caption,
    figure,
    toneBorder,
    badge,
    notice,
    empty,
    readState,
    list,
    row,
    section,
    button,
    iconButton,
} = require("./components");
const { value, lastUsed } = require("./format");
const modelFeatures = [
    { id: "reasoning", label: "Reasoning" },
    { id: "tools", label: "Tools" },
    { id: "image_input", label: "Image input" },
    { id: "image_generation", label: "Image generation" },
    { id: "image_editing", label: "Image editing" },
    { id: "embeddings", label: "Embeddings" },
];
function modelName(item) {
    return typeof item.display_name === "string" && item.display_name !== ""
        ? item.display_name.replace(/-/g, " ")
        : item.id;
}
function modelPlatform(item) {
    if (item.source === "platform") {
        return "Platform API";
    }
    return item.platform_fallback === true ? "Platform API fallback" : "";
}
function modelLabels(item) {
    const labels = [];
    for (const feature of modelFeatures) {
        if ((item.capabilities || []).includes(feature.id)) {
            labels.push(feature.label);
        }
    }
    const platform = modelPlatform(item);
    if (platform !== "") {
        labels.push(platform);
    }
    return labels;
}
function tokenMenu(env, item, status, state) {
    const { view, menu } = env;
    const id = item.id,
        name = value(item.name);
    const key = "token-actions-" + id;
    const enabled = state.enabled;
    const usable = enabled && (status === "Active" || status === "Disabled");
    const modes = [
        { id: "fast-default", title: "Default", checked: item.fast_mode == null, enabled: usable },
        { id: "fast-allow", title: "Allow", checked: item.fast_mode === true, enabled: usable },
        { id: "fast-block", title: "Block", checked: item.fast_mode === false, enabled: usable },
    ];
    const canGuard = usable && item.model_guard !== undefined;
    const guards = [
        { id: "guard-default", title: "Default", checked: item.model_guard == null, enabled: canGuard },
        { id: "guard-on", title: "On", checked: item.model_guard === true, enabled: canGuard },
        { id: "guard-off", title: "Off", checked: item.model_guard === false, enabled: canGuard },
    ];
    const items = [
        { id: "rename", title: "Rename", enabled },
        { id: "fast", title: "Fast mode", enabled: usable, children: modes },
        { id: "guard", title: "Model guard", enabled: canGuard, children: guards },
        { id: "enable", title: item.disabled ? "Enable" : "Disable", enabled: usable },
        { id: "rotate", title: "Rotate", enabled: usable },
        { id: "revoke", title: "Revoke", enabled: enabled && status !== "Revoked", danger: true },
    ];
    return iconButton(
        view,
        "outline-dots",
        `Actions for ${name}`,
        async () => {
            const picked = await menu.OpenAsync({
                anchorKey: key,
                label: `Actions for ${name}`,
                align: "end",
                width: 188,
                items,
            });
            const entry = [...items, ...modes, ...guards].find((option) => option.id === picked && option.enabled);
            if (!entry || entry.children) return;
            const input = { id, confirmed: true };
            if (picked === "rename") return state.open({ action: "token_rename", id }, name);
            if (picked === "rotate") input.action = "token_rotate";
            else if (picked === "guard-default" || picked === "guard-on" || picked === "guard-off") {
                input.action = "token_model_guard";
                if (picked !== "guard-default") input.enabled = picked === "guard-on";
            } else if (picked === "enable") {
                input.action = "token_set_enabled";
                input.enabled = item.disabled === true;
            } else if (picked === "revoke") input.action = "token_revoke";
            else {
                input.action = "token_fast_mode";
                if (picked !== "fast-default") input.enabled = picked === "fast-allow";
            }
            state.open(input, name);
        },
        { key, menuTrigger: true, help: "Token actions" },
    );
}

function tokenRow(env, item, state, copy) {
    const status =
        item.revoked_at != null
            ? "Revoked"
            : item.expires_at != null && item.expires_at <= env.now
              ? "Expired"
              : item.disabled
                ? "Disabled"
                : "Active";
    function timestamp(label, at, title = label) {
        const text = `${label} ${label === "Used" ? lastUsed(at, env) : env.date(at, "monthDay")}`;
        return ui.frame({ label: text, help: `${title} ${env.date(at)}`, focusable: true }, [
            caption(text, { size: 11, tabular: true, wrap: false, noWrap: true }),
        ]);
    }
    const separator = () => caption("·", { size: 11 });
    const dates = ui.row({ gap: 5, align: "center", wrap: true }, [
        timestamp("Created", item.created_at),
        separator(),
        timestamp("Expires", item.expires_at),
        separator(),
        timestamp("Used", item.last_used_at, "Last used"),
    ]);
    const badges = [
        badge(status, status === "Active" ? "success" : null),
        item.model_guard != null && badge(item.model_guard ? "Model guard: On" : "Model guard: Off"),
        item.fast_mode != null && badge(item.fast_mode ? "Fast: Allow" : "Fast: Block"),
        state.local && tokenMenu(env, item, status, state),
    ];
    const identity = ui.row({ w: "full", align: "center", gap: 8 }, [
        caption(value(item.id), { minW: 0, shrink: true, truncate: true, wrap: false, help: item.id }),
        copy(item.id, "Copy token ID"),
    ]);
    // Keep dates readable when the status controls would split their line.
    if (env.width < (item.fast_mode != null ? 374 : 310) + (item.model_guard != null ? 120 : 0)) {
        return ui.col({ w: "full", py: 16, gap: 4 }, [
            ui.row({ w: "full", wrap: true, gap: 8, align: "center" }, [
                heading(value(item.name), { ...grow, w: 86 }),
                ...badges,
            ]),
            identity,
            dates,
        ]);
    }
    return ui.col({ w: "full", pb: 16, gap: 4 }, [
        ui.row({ w: "full", pt: 16, align: "center", gap: 16 }, [
            ui.col({ ...grow, gap: 8 }, [heading(value(item.name), { w: "full" }), identity]),
            ui.row({ align: "center", gap: 8, mt: 20 }, badges),
        ]),
        dates,
    ]);
}
function modelRow(env, item, copy) {
    const context = env.count(item.exetrouter?.context_window);
    const labels = modelLabels(item);
    return row(
        modelName(item),
        [
            caption(item.id, { w: "full", truncate: true, wrap: false, help: item.id }),
            labels.length > 0 &&
                ui.row(
                    { w: "full", wrap: true, gap: 8 },
                    labels.map((name) => badge(name)),
                ),
        ],
        [
            ui.col({ align: "end", help: `${context} token context window` }, [
                figure(context, { weight: 440 }),
                caption("context", { size: 11 }),
            ]),
            copy(item.id, `Copy ${item.id} ID`),
        ],
        env.width <= 328 ? 8 : 16,
    );
}
function accountMenu(env, account, state) {
    const key = `local-account-${account.id}`;
    const label = `Actions for ${account.email}`;
    const items = [
        { id: "reauthorize", title: "Reauthorize account", enabled: state.enabled },
        {
            id: "disable",
            title: "Disable account",
            enabled: state.enabled && account.state !== "disabled",
            danger: true,
        },
    ];
    return iconButton(
        env.view,
        "outline-dots",
        label,
        async () => {
            const picked = await env.menu.OpenAsync({ anchorKey: key, label, align: "end", items });
            if (!items.some((item) => item.id === picked && item.enabled)) return;
            state.open(
                picked === "disable"
                    ? { action: "account_disable", account: account.id, confirmed: true }
                    : { action: "login_start", account: account.id },
                account.email,
            );
        },
        { key, menuTrigger: true },
    );
}

// The host's SettingsRow uses 20 px of vertical padding and a tighter
// title/description gap. Match the catalog row heights in the dashboard.
function settingsRow(props, control) {
    return ui.settingsRow({ my: props.description ? -3 : -4, ...props }, control);
}
function settings(env, state) {
    const { view } = env;
    const { update, checking, updateError, profile } = state;
    if (!state.local) return notice("Native profile actions require a local window.", null, null);
    const available = update?.available;
    const title = available ? "An update is available" : update ? "You're up to date" : "Not checked";
    const version = update
        ? `exr ${value(update.current)}${available ? ` → ${value(update.latest)}` : ""}`
        : "No release information available.";
    const updateButtons = [
        button(view, "Check updates", state.checkUpdates, { size: "normal", disabled: state.busy, loading: checking }),
        available &&
            button(
                view,
                "Install update",
                () => state.open({ action: "update_install", confirmed: true }, update.latest),
                {
                    size: "normal",
                    variant: "contrast",
                    disabled: state.busy || state.pending,
                },
            ),
    ];
    const stack = env.width < (available ? 440 : 278);
    const updateCopy = ui.col({ ...(stack ? { w: "full" } : grow), gap: 8 }, [
        ui.row({ w: "full", gap: 8, align: "center" }, [
            available && ui.icon("download", { size: 16, color: "status-warning" }),
            heading(title, {
                shrink: true,
                minW: 0,
                lineHeight: 19,
                color: available ? "status-warning" : "text-chrome",
            }),
        ]),
        caption(version),
    ]);
    const updates = section("Client updates", [
        (stack ? ui.col : ui.row)(
            {
                ...panel,
                pad: 16,
                gap: 16,
                align: stack ? "start" : "center",
                ...(available ? { fill: "status-warning-bg", border: undefined, borderWidth: undefined } : {}),
            },
            [
                available && toneBorder("warning", 8),
                updateCopy,
                ui.row({ wrap: true, gap: 8, w: stack ? "full" : undefined }, updateButtons),
            ],
        ),
        updateError && notice(updateError),
    ]);
    const parts = [updates];
    const connection = [readState("profile", state.busy && !profile, state.profileFailed, profile)];
    if (profile && !state.current) connection.push(notice("Profile changed. Refresh to manage the current profile."));
    else if (profile) {
        const rows = [
            settingsRow({
                id: "connection-profile",
                title: value(profile.mode),
                description: value(profile.destination),
            }),
            ...(profile.fields || []).map((field, i) =>
                settingsRow({
                    id: `connection-field-${i}`,
                    title: value(field.label),
                    description: value(field.value),
                }),
            ),
        ];
        connection.push(ui.settingsList({ key: "connection", catalog: true }, rows));
    }
    parts.push(
        section(
            "Connection",
            connection,
            button(
                view,
                "Configure",
                () => state.open({ action: "configure", confirmed: true }, null, profile.connection),
                { disabled: !state.enabled || !profile?.connection },
            ),
        ),
    );
    if (state.current && profile?.mode === "Standalone") {
        const accounts = (profile.accounts || []).map((account) =>
            settingsRow(
                {
                    id: `account-row-${account.id}`,
                    title: value(account.email),
                },
                ui.row({ gap: 8, align: "center" }, [badge(value(account.state)), accountMenu(env, account, state)]),
            ),
        );
        if (!accounts.length)
            accounts.push(
                settingsRow({
                    id: "local-accounts-empty",
                    title: "No accounts yet",
                    description: "Add an account to get started.",
                }),
            );
        parts.push(
            section(
                "Local accounts",
                [
                    ui.settingsList({ key: "local-accounts", catalog: true }, accounts),
                    caption(
                        "The standalone API runs while this desktop bridge is open. An attached exr serve remains running when it closes.",
                        { mt: -4 },
                    ),
                ],
                button(view, "Add account", () => state.open({ action: "login_start" }), { disabled: !state.enabled }),
            ),
        );
    }
    return ui.col({ w: "full", gap: 24 }, parts);
}

module.exports = function resourceViews(ctx, redraw) {
    const system = ctx.GetService("System");
    const editors = { Tokens: ctx.CreateEditor(""), Models: ctx.CreateEditor("") };
    for (const editor of Object.values(editors)) {
        editor.Changed.Connect(redraw);
        editor.KeyPressed.Connect((key) => {
            if (key === "Escape" && editor.Text()) {
                editor.SetText("");
                editor.Focus();
            }
        });
    }
    const capabilities = new Set();
    function filters(view) {
        const options = [{ id: "", label: "All" }, ...modelFeatures];
        return ui.row(
            {
                key: "model-filters",
                w: "full",
                role: "group",
                label: "Filter models by capability",
                wrap: true,
                gap: 6,
            },
            options.map(({ id, label }) => {
                const active = id ? capabilities.has(id) : capabilities.size === 0;
                return ui.frame(
                    {
                        key: `filter-${id || "all"}`,
                        role: "checkbox",
                        selected: active,
                        label,
                        center: true,
                        radius: 4,
                        hover: "surface-hover",
                        onPress: view.Handler(() => {
                            if (!id) capabilities.clear();
                            else if (active) capabilities.delete(id);
                            else capabilities.add(id);
                            redraw();
                        }),
                    },
                    [
                        ui.row(
                            {
                                px: 7,
                                py: 4,
                                radius: 4,
                                border: "border-base",
                                borderWidth: 1,
                                fill: active ? "surface-3" : undefined,
                            },
                            [
                                caption(label, {
                                    size: 11,
                                    lineHeight: 20,
                                    color: active ? "text-chrome" : "text-muted",
                                    noWrap: true,
                                    wrap: false,
                                }),
                            ],
                        ),
                    ],
                );
            }),
        );
    }
    const copiedIds = new Map();
    let sequence = 0;
    function render(env, state) {
        const { tab, report, reading, failed, pending } = state;
        if (tab === "Settings") return settings(env, state);
        const tokens = tab === "Tokens";
        const editor = editors[tab];
        const query = editor.Text().toLowerCase().trim();
        function copy(id, label) {
            const key = `${tab}:${id}`;
            const copied = copiedIds.has(key);
            return iconButton(
                env.view,
                copied ? "check" : "copy",
                copied ? "Copied" : label,
                () => {
                    try {
                        system.CopyText(id);
                    } catch {
                        ctx.GetService("Toast").Error("Could not copy to clipboard");
                        return;
                    }
                    const ticket = ++sequence;
                    copiedIds.set(key, ticket);
                    redraw();
                    task.delay(2, () => {
                        if (copiedIds.get(key) === ticket) {
                            copiedIds.delete(key);
                            redraw();
                        }
                    });
                },
                { key: `copy-${key}`, w: 20, h: 20, helpOpen: copied },
            );
        }

        const children = [];
        if (tokens) {
            const warning = state.copyNotice || state.staleMessage;
            if (state.local || warning)
                children.push(
                    ui.col({ w: "full", gap: 12, mb: warning ? -4 : -8 }, [
                        state.local &&
                            ui.row({ w: "full", justify: "end" }, [
                                button(env.view, "Create token", () => state.open({ action: "token_create" }), {
                                    disabled: !state.enabled,
                                }),
                            ]),
                        state.copyNotice,
                        state.staleMessage &&
                            (state.copyNotice ? caption(state.staleMessage) : notice(state.staleMessage)),
                    ]),
                );
        }
        const label = `Search ${tab.toLowerCase()}`;
        const hasQuery = editor.Text() !== "";
        children.push(
            ui.row(
                {
                    w: "full",
                    h: 36,
                    mb: 8,
                    pl: 14,
                    pr: 4,
                    gap: 6,
                    radius: 6,
                    align: "center",
                    fill: editor.Focused() ? "surface-2" : undefined,
                    hover: "surface-2",
                },
                [
                    // Mix just the search surface at 60%, preserving text contrast.
                    ui.box({
                        pin: { top: 0, right: 0, bottom: 0, left: 0 },
                        fill: "surface-2",
                        radius: 6,
                        opacity: 0.6,
                    }),
                    ui.icon("magnifying-glass", { size: 16, color: "icon-weak" }),
                    ui.field({
                        key: `search-${tab}`,
                        editor,
                        label,
                        placeholder: `${label}…`,
                        ...grow,
                        variant: "bare",
                        keys: hasQuery ? ["Escape"] : [],
                    }),
                    hasQuery &&
                        iconButton(
                            env.view,
                            "circle-xmark",
                            `Clear ${label.toLowerCase()}`,
                            () => {
                                editor.SetText("");
                                editor.Focus();
                            },
                            { variant: "ghost-muted", w: 20, h: 20 },
                        ),
                ],
            ),
        );
        if (!tokens) children.push(filters(env.view));
        children.push(readState(tab.toLowerCase(), reading && !pending, failed && !(tokens && pending), report));
        if (report) {
            let items = (report.data || report).filter((item) => {
                if (tokens) return `${value(item.name || item.display_name)} ${item.id}`.toLowerCase().includes(query);
                for (const id of capabilities) if (!item.capabilities?.includes(id)) return false;
                const text = [
                    modelName(item),
                    item.id,
                    modelPlatform(item),
                    (item.capabilities || []).join(" ").replace(/_/g, " "),
                ];
                return text.join(" ").toLowerCase().includes(query);
            });
            if (!tokens) {
                items = [
                    ...items.filter((item) => item.source !== "platform").reverse(),
                    ...items.filter((item) => item.source === "platform"),
                ];
            }
            let fallback = null;
            if (!items.length && !(tokens && state.needRefresh)) {
                if (tokens)
                    fallback = query
                        ? empty("No matching tokens", "Try another name or token ID.", "lock")
                        : empty("No API tokens yet", "Create your first token to connect an app.", "lock");
                else
                    fallback =
                        query || capabilities.size
                            ? empty(
                                  "No matching models",
                                  "Try another model name, ID or capability selection.",
                                  "models",
                              )
                            : empty(
                                  "No models available",
                                  "Refresh the catalog after connecting an account.",
                                  "models",
                              );
            }
            if (items.length || fallback)
                children.push(
                    list(
                        `catalog-${tab}`,
                        items,
                        env.version,
                        tokens ? 108 : 112,
                        (item) => (tokens ? tokenRow(env, item, state, copy) : modelRow(env, item, copy)),
                        fallback,
                    ),
                );
        }
        return ui.col({ w: "full", gap: 16 }, children);
    }
    return render;
};
