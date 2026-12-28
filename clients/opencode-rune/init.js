const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");
const native = require("./native");
const { overview: overviewView, accountDialog, indicator, routerLogo } = require("./overview");
const { notice, segments, button, iconButton } = require("./components");
const actionDialog = require("./dialogs");
const usageView = require("./usage");
const resourceViews = require("./resources");
const TABS = ["Overview", "Usage", "Tokens", "Models", "Settings"];

module.exports = plugin.defineWindow((ctx) => {
    const prefs = ctx.GetService("Store").Value("preferences", {
        tab: "Overview",
        period: "24h",
        group: "total",
        metric: "total_tokens",
    });
    const layout = ctx.GetService("Layout");
    const server = ctx.GetService("Server");
    const sessions = ctx.GetService("Sessions");
    const system = ctx.GetService("System");
    const menu = ctx.GetService("Menu");
    const toast = ctx.GetService("Toast");
    const i18n = ctx.GetService("I18n");
    const images = ctx.GetService("Images");
    const logo = images.FromSvg(routerLogo);
    const client = native.client(ctx);
    const contracts = ctx.GetService("Contracts");
    const overview = contracts.Use("exetrouter-dashboard.snapshot");
    const actions = contracts.Use("exetrouter-dashboard.actions");
    const profileChanges = contracts.Use("exetrouter-dashboard.profile-revision");
    const tokenChanges = contracts.Use("exetrouter-dashboard.token-generation");
    const clipboard = contracts.Use("exetrouter-dashboard.clipboard");
    const release = contracts.Use("exetrouter-dashboard.release");
    const refreshService = contracts.Use("exetrouter-dashboard.refresh");
    const changed = ctx.CreateSignal();
    const redraw = () => changed.Fire();
    function environment(view, width, wide = false) {
        return {
            view,
            layout,
            menu,
            width,
            wide,
            now: system.Now() / 1000,
            version: `${changed.Version()}:${width}`,
            // Two-digit hours keep chart ticks and reset times aligned.
            date: (at, style) =>
                Number.isFinite(at)
                    ? i18n.Date(at * 1000, style ?? "monthDayTime").replace(/\b(\d:\d\d)\b/, "0$1")
                    : "Unknown",
            count: (n) => (Number.isFinite(n) ? i18n.Number(n) : "Unknown"),
        };
    }

    const stored = prefs.Get();
    let tab = TABS.includes(stored.tab) ? stored.tab : "Overview";
    let range = { period: ["24h", "7d", "30d", "90d"].includes(stored.period) ? stored.period : "24h" };
    let group = ["total", "model", "user", "token"].includes(stored.group) ? stored.group : "total";
    let metric = ["total_tokens", "requests", "estimated_usd"].includes(stored.metric) ? stored.metric : "total_tokens";
    function save() {
        prefs.Set({ tab, period: range.period, group, metric });
    }

    let profile = null,
        profileRevision = null,
        tokensRevision = null,
        tokenBinding = null;
    let copyState = clipboard.Get() ?? {};
    let tokensNeedRefresh = copyState.pending === true;
    const startup = release.Get() ?? {};
    let update = startup.report,
        updateError = startup.error,
        manuallyChecked = false;
    let busy = false,
        checking = false,
        refreshing = false,
        reading = false,
        revision = 0;
    let profileRefreshed = false;
    const reports = {},
        failed = {};
    let reportGroup = "total";

    const actionRevision = () => actions.Get()?.revision() ?? null;
    const details = accountDialog(ctx, client, overview, actionRevision, environment, redraw);
    const usage = usageView(ctx, redraw);
    const resources = resourceViews(ctx, redraw);
    const dialogs = actionDialog(ctx, environment, redraw, run, blocked);

    profileChanges.Changed.Connect(redraw);
    tokenChanges.Changed.Connect(redraw);
    release.Changed.Connect(() => {
        if (manuallyChecked) return;
        const state = release.Get() ?? {};
        [update, updateError] = [state.report, state.error];
        redraw();
    });

    async function collect(bridge, id) {
        while (true) {
            const reply = bridge.collect(id);
            if (reply) {
                bridge.acknowledge(id);
                return reply;
            }
            await task.wait(0.1);
        }
    }

    async function readTokens(ticket) {
        const bridge = actions.Get();
        if (copyState.pending || (tokensNeedRefresh && bridge && !bridge.idle())) {
            tokensNeedRefresh = true;
            return;
        }
        let result;
        if (bridge) {
            const [id, , deferred] = bridge.start({ action: "token_list" });
            if (deferred) {
                tokensNeedRefresh = true;
                return;
            }
            if (id) result = await collect(bridge, id);
        }
        if (ticket !== revision) return;
        failed.Tokens = !Array.isArray(result?.tokens) || result.revision !== actionRevision();
        if (!failed.Tokens) {
            [reports.Tokens, tokensRevision] = [result.tokens, result.revision];
            // Each accepted read gets its own binding, even when another
            // window can still use rows from the same shared generation.
            tokenBinding = { generation: result.tokenGeneration };
            tokensNeedRefresh = false;
        }
    }

    // Collapse concurrent refreshes. If a filter or the tab changed during a
    // read, discard its result and read only the latest requested view.
    function refresh() {
        revision++;
        failed[tab] = false;
        if (reading || tab === "Overview" || tab === "Settings") {
            redraw();
            return;
        }
        reading = true;
        redraw();
        task.spawn(async () => {
            while (true) {
                const ticket = revision;
                try {
                    if (tab === "Tokens") {
                        await readTokens(ticket);
                    } else if (tab === "Usage" || tab === "Models") {
                        const args = tab === "Models" ? ["models"] : ["usage", "--period", range.period];
                        if (tab === "Usage") {
                            if (group !== "total") args.push("--by", group);
                            if (range.before != null) args.push("--before", String(range.before));
                        }
                        const result = await client.read([...args, "--json"]);
                        if (ticket === revision) {
                            failed[tab] = !result;
                            if (result) {
                                reports[tab] = result;
                                if (tab === "Usage") reportGroup = group;
                            }
                        }
                    }
                } catch {
                    if (ticket === revision) failed[tab] = true;
                }
                if (ticket === revision) break;
            }
            reading = false;
            redraw();
        });
    }

    function blocked(action) {
        return (
            busy ||
            !server.IsLocal() ||
            (copyState.pending && action !== "copy_discard") ||
            (tokensNeedRefresh && action.startsWith("token_"))
        );
    }
    function readProfile() {
        if (busy || !server.IsLocal() || copyState.pending) return;
        task.spawn(async () => {
            const result = await run({ action: "profile" });
            failed.Settings = !result.profile;
            redraw();
        });
    }

    async function run(input, binding = {}) {
        const action = input.action;
        if (busy || !server.IsLocal()) return { error: "Native operation unavailable.", deferred: true };
        if (tokensNeedRefresh && action.startsWith("token_"))
            return { error: "Refresh tokens before using token actions." };
        if (binding.tokens && binding.tokens !== tokenBinding)
            return { error: "Token list changed; review the action again." };
        if (action === "update_install" && (!update?.available || binding.release !== update)) {
            return { error: "Check updates again before installing." };
        }
        const bridge = actions.Get();
        if (!bridge) return { error: "Could not start the native operation." };
        const [id, reason, deferred] = bridge.start(input, binding.revision, binding.tokens?.generation);
        if (!id)
            return {
                error: reason || "Could not start the native operation.",
                deferred: deferred || reason === "Another native operation is running.",
            };
        busy = true;
        redraw();
        let result;
        try {
            result = await collect(bridge, id);
        } catch {
            result = { status: "Interrupted" };
        }
        busy = false;
        if (result.profile && result.revision === actionRevision()) {
            [profile, profileRevision] = [result.profile, result.revision];
            failed.Settings = false;
        }
        if (result.update) {
            [update, updateError] = [result.update, null];
            manuallyChecked = true;
        }
        if (action.startsWith("token_") && !copyState.pending && tab === "Tokens") refresh();
        if (["complete", "disabled", "updated"].includes(result.status) && tab === "Settings") readProfile();
        if (action === "configure" || result.status === "complete" || result.status === "disabled") {
            profileRefreshed = true;
            refreshService.Get()?.run();
        }
        redraw();
        if (result.status === "clipboard_unavailable") {
            return {
                error: "No native clipboard helper is available. The token was not issued or rotated. Install a clipboard helper before trying again.",
            };
        }
        if (
            [
                "ready",
                "saved",
                "revoked",
                "copied",
                "copy_failed",
                "discarded",
                "disabled",
                "updated",
                "complete",
                "pending",
                "cancelled",
            ].includes(result.status)
        ) {
            return result;
        }
        if (result.status.startsWith("Profile changed;")) return { error: result.status };
        return {
            error: "The operation did not complete normally. Its outcome may be unknown. Refresh metadata before repeating it.",
        };
    }

    clipboard.Changed.Connect(() => {
        const wasPending = copyState.pending;
        copyState = clipboard.Get() ?? {};
        if (copyState.pending) {
            tokensNeedRefresh = true;
            failed.Tokens = false;
        } else if (wasPending && (tab === "Tokens" || tab === "Settings")) {
            const recoveryRevision = copyState.revision,
                recoveryTab = tab;
            task.spawn(async () => {
                // All open windows see the clipboard change before the
                // initiating window has collected its recovery result.
                for (let i = 0; i < 310; i++) {
                    if (
                        copyState.revision !== recoveryRevision ||
                        tab !== recoveryTab ||
                        layout.PanelState("dashboard") === "closed"
                    )
                        return;
                    if (actions.Get()?.idle() && !busy && !reading) {
                        if (tab === "Tokens") refresh();
                        else if (!dialogs.isOpen()) readProfile();
                        return;
                    }
                    await task.wait(0.1);
                }
            });
        }
        redraw();
    });

    function checkUpdates() {
        if (busy) return;
        busy = checking = manuallyChecked = true;
        [update, updateError] = [null, null];
        redraw();
        task.spawn(async () => {
            [update, updateError] = await client.update();
            checking = busy = false;
            redraw();
        });
    }
    function switchTab(next) {
        tab = next;
        save();
        refresh();
        if (tab === "Settings") readProfile();
    }
    function open() {
        layout.OpenPanel("dashboard");
        if (tab !== "Overview") switchTab(tab);
    }
    // The host can restore a panel or open it from the tab launcher without
    // running our command. Load a saved non-Overview tab on its first reveal.
    function onFocus() {
        if (reading || busy || dialogs.isOpen() || failed[tab]) return;
        if (tab === "Settings") {
            if (!profile) readProfile();
        } else if (tab !== "Overview" && !reports[tab]) refresh();
    }
    ctx.AddCommand({ id: "open", title: "Open ExetRouter Dashboard", run: open });
    ctx.AddMenuItem({ id: "open", menu: "session.panel", title: "ExetRouter Dashboard", run: open });
    overview.Changed.Connect(() => {
        const manual = refreshing,
            freshProfile = profileRefreshed;
        refreshing = profileRefreshed = false;
        if (layout.PanelState("dashboard") !== "closed") {
            if (
                tab === "Settings" &&
                (manual || (!freshProfile && !dialogs.isOpen() && !overview.Get()?.profileChanged))
            )
                readProfile();
            const staleRows =
                tab === "Tokens" &&
                tokenBinding &&
                (tokensRevision !== actionRevision() || tokenBinding.generation !== tokenChanges.Get()?.generation);
            if (
                tab !== "Settings" &&
                tab !== "Overview" &&
                !reading &&
                !busy &&
                !copyState.pending &&
                (manual || (!staleRows && !dialogs.isOpen()))
            )
                refresh();
        }
        redraw();
    });
    let observation = null;
    let observedSession = null;
    let attempt = 0;
    function loadAccount() {
        const ticket = ++attempt;
        const session = sessions.Routed();
        observation = null;
        observedSession = session;
        changed.Fire();
        if (!session || !server.IsLive()) {
            return;
        }
        task.spawn(async () => {
            try {
                const response = await server.RpcAsync(
                    "exetrouter.accounts",
                    "get",
                    { sessionID: session.id },
                    { server: session.serverId, directory: session.directory },
                );
                if (ticket === attempt && response?.ok) {
                    const result = response.json;
                    observation = result?.output ?? result?.data?.output;
                    changed.Fire();
                }
            } catch {
                // A failed read leaves the pill hidden until the next session event.
            }
        });
    }
    sessions.RoutedChanged.Connect(loadAccount);
    server.Connected.Connect(loadAccount);
    server.OnEvent("rpc.exetrouter.accounts.changed").Connect((event) => {
        const session = sessions.Routed();
        const payload = event.data;
        const data = payload?.sessionID == null ? payload?.data : payload;
        if (!session || session.serverId !== event.serverId || data?.sessionID !== session.id) {
            return;
        }
        const directory = event.directory ?? payload?.location?.directory;
        if (directory == null) {
            // Some Rune hosts omit the directory from events. Read the routed
            // workspace rather than accepting an account from an unscoped event.
            loadAccount();
        } else if (session.directory === directory) {
            attempt++;
            observation = data.account;
            observedSession = session;
            changed.Fire();
        }
    });
    loadAccount();
    ctx.AddComposerPill({
        id: "quota",
        show: (props) => {
            const session = sessions.Routed();
            if (
                !session ||
                !observedSession ||
                observedSession.serverId !== session.serverId ||
                observedSession.id !== props.sessionId ||
                observedSession.directory !== props.directory
            )
                return null;
            return indicator(overview.Get(), observation, system.Now() / 1000);
        },
        run: () => {
            open();
            const account = overview.Get()?.report?.accounts.find((a) => a.key && a.key === observation?.key);
            if (account) details.open(account.id, actionRevision());
        },
    });

    function page(env, local, pending) {
        if (tab === "Overview") {
            const expected = actionRevision();
            return overviewView(env, overview.Get(), (id) => details.open(id, expected));
        }
        if (tab === "Usage") {
            return usage(env, {
                report: reports.Usage,
                reading,
                failed: failed.Usage,
                range,
                group,
                metric,
                reportGroup,
                setMetric: (next) => {
                    metric = next;
                    save();
                    redraw();
                },
                setGroup: (next) => {
                    group = next;
                    save();
                    refresh();
                },
                setRange: (next) => {
                    range = next;
                    save();
                    refresh();
                },
            });
        }
        const tokens = tab === "Tokens";
        const binding = {
            revision: tokens ? tokensRevision : profileRevision,
            tokens: tokens ? tokenBinding : null,
            release: update,
        };
        const current = binding.revision != null && binding.revision === actionRevision();
        const rowsCurrent = tokenBinding && tokenBinding.generation === tokenChanges.Get()?.generation;
        let staleMessage = null;
        if (tokensRevision != null && !current) {
            staleMessage = "Profile changed. Refresh to manage tokens for the current profile.";
        } else if (tokenBinding && !rowsCurrent && !tokensNeedRefresh) {
            staleMessage = "Token list changed. Refresh to manage the current rows.";
        } else if (tokensNeedRefresh && reports.Tokens && !failed.Tokens) {
            staleMessage = "Previous token data is shown below.";
        }
        return resources(env, {
            tab,
            report: reports[tab],
            reading,
            failed: failed[tab],
            local,
            busy,
            pending,
            current,
            staleMessage,
            copyNotice: tokens && pending && copyNotice(env.view, local),
            enabled: local && current && !pending && !busy && (!tokens || (rowsCurrent && !tokensNeedRefresh)),
            needRefresh: tokensNeedRefresh,
            profile,
            profileFailed: failed.Settings,
            update,
            updateError,
            checking,
            checkUpdates,
            open: (input, name, connection) => {
                if (
                    tokens &&
                    (binding.tokens !== tokenBinding || binding.tokens?.generation !== tokenChanges.Get()?.generation)
                ) {
                    toast.Error("Token list changed; review the action again.");
                    return;
                }
                dialogs.open(input, name, connection, binding);
            },
        });
    }

    function copyNotice(view, local) {
        const binding = { revision: copyState.revision };
        return notice("A token was issued, but its secret has not been copied. Do not issue it again.", [
            button(
                view,
                "Retry copying",
                async () => {
                    const result = await run({ action: "copy_retry" }, binding);
                    if (result.copied) toast.Success("Secret copied to clipboard");
                    else
                        toast.Error(
                            result.error ||
                                "Clipboard is still unavailable. The same secret is retained for another copy attempt.",
                        );
                },
                { disabled: busy || !local },
            ),
            button(view, "Discard secret", () => dialogs.open({ action: "copy_discard" }, null, null, binding), {
                variant: "ghost",
                disabled: busy || !local,
            }),
        ]);
    }

    function refreshSnapshot() {
        if (refreshing) return;
        const service = refreshService.Get();
        if (service) {
            refreshing = true;
            redraw();
            service.run();
        } else refresh();
    }
    ctx.AddPanel({
        id: "dashboard",
        title: "ExetRouter",
        onFocus,
        render: (view, props) => {
            const width = Math.round(props.width);
            const wide = width >= 512;
            const pad = wide ? 24 : 16;
            const env = environment(view, width - 2 * pad, wide);
            if (tab === "Overview" && logo != null) {
                const status = images.State(logo).status;
                env.version += `:${status}`;
                if (status === "loaded") env.logo = logo;
            }
            const local = server.IsLocal();
            function renderDashboard() {
                const options = TABS.map((value) => ({
                    label: value,
                    value,
                    attention: value === "Settings" && update?.available,
                }));
                return ui.col({ w: "full", h: "full" }, [
                    ui.frame(
                        {
                            key: "dashboard-navigation",
                            w: "full",
                            direction: "row",
                            align: "center",
                            pr: 4,
                            border: "border-base",
                            borderSides: [0, 0, 1, 0],
                        },
                        [
                            segments(env, "dashboard-tabs", "ExetRouter views", options, tab, switchTab, true),
                            refreshing
                                ? ui.box({ w: 24, h: 24, center: true, label: "Refreshing router snapshot" }, [
                                      ui.loader({ size: 16 }),
                                  ])
                                : iconButton(
                                      view,
                                      "outline-rotate-clockwise",
                                      "Refresh router snapshot",
                                      refreshSnapshot,
                                  ),
                        ],
                    ),
                    !local &&
                        ui.col({ w: "full", px: 16, pt: 12 }, [
                            notice("Local exr profile. This is not the remote OpenCode server's router configuration."),
                        ]),
                    ui.col(
                        {
                            key: `dashboard-${tab}`,
                            w: "full",
                            grow: 1,
                            minH: 0,
                            scrollY: true,
                            px: pad,
                            pt: 16,
                            pb: 24,
                            gap: 12,
                            label: tab,
                        },
                        [
                            tab !== "Tokens" && copyState.pending && copyNotice(view, local),
                            page(env, local, copyState.pending === true),
                        ],
                    ),
                ]);
            }
            // Native editors need a live render to retain focus and receive input.
            if (tab === "Tokens" || tab === "Models") return renderDashboard();
            return view.Memo("dashboard", `${env.version}:${local}`, renderDashboard);
        },
    });
});
