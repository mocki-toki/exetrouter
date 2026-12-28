function assert(value, message = "Assertion failed") {
    if (!value) {
        throw new Error(message);
    }
    return value;
}

function failTest(message) {
    throw new Error(message);
}

// Advance a deterministic clock; only native/UI Promise continuations run between ticks.
let now = 0;
const sleepers = [];
const errors = [];
const task = {
    spawn(run) {
        Promise.resolve(run()).catch((error) => errors.push(error));
    },
    wait(seconds) {
        return new Promise((resume) => task.delay(seconds, resume));
    },
    delay(seconds, run) {
        sleepers.push({ at: now + seconds, run });
    },
};

async function flush() {
    for (let i = 0; i < 16; i++) {
        await Promise.resolve();
    }
    if (errors.length) {
        throw errors[0];
    }
}

async function advance(seconds) {
    await flush();
    const target = now + seconds;
    sleepers.sort((a, b) => a.at - b.at);
    while (sleepers[0]?.at <= target) {
        const { at, run } = sleepers.shift();
        now = at;
        task.spawn(run);
        await flush();
        sleepers.sort((a, b) => a.at - b.at);
    }
    now = target;
}

function signal() {
    const callbacks = [];
    let version = 0;
    return {
        Version: () => version,
        Connect(callback) {
            callbacks.push({ callback, once: false });
        },
        Once(callback) {
            callbacks.push({ callback, once: true });
        },
        Fire(...args) {
            version++;
            for (const entry of [...callbacks]) {
                if (entry.once) {
                    callbacks.splice(callbacks.indexOf(entry), 1);
                }
                task.spawn(() => entry.callback(...args));
            }
        },
    };
}

function editor(text) {
    const Changed = signal();
    return {
        KeyPressed: signal(),
        Focus() {
            focusedControl = this;
        },
        Focused() {
            return focusedControl === this;
        },
        Text: () => text,
        SetText(value) {
            text = value;
            Changed.Fire(value);
        },
        Changed,
    };
}

const libraries = {
    "@opencode/plugin": { defineWindow: (setup) => setup, defineApp: (setup) => setup },
    "@opencode/ui": Object.fromEntries(
        [
            "box",
            "icon",
            "surface",
            "tooltip",
            "button",
            "col",
            "dialogHeader",
            "divider",
            "field",
            "frame",
            "iconButton",
            "image",
            "loader",
            "progressCircle",
            "row",
            "settingsList",
            "settingsRow",
            "spacer",
            "text",
            "virtualList",
        ].map((kind) => [
            kind,
            (props, children) => {
                if (kind === "icon") return { kind, props: { icon: props, ...children } };
                if (kind === "text") {
                    return { text: props, props: children };
                }
                if (kind === "settingsRow") {
                    children = children ? [children] : [];
                }
                if (kind === "virtualList") {
                    children = Array.from({ length: props.count }, (_, index) => props.renderRow(index));
                }
                return { kind, props, children: children?.filter(Boolean) };
            },
        ]),
    ),
};

const modules = {
    app: load("app", libraries, task),
    init: load("init", libraries, task),
    overview: load("overview", libraries, task),
    forecast: load("forecast", libraries, task),
    bridge: load("bridge", libraries, task),
};
// Synthetic services only. The runner injects the actual plugin modules below.
const contracts = {},
    registrations = {},
    requests = [],
    mutations = [];
let tokenReads = 0;
function live(id) {
    if (!contracts[id]) {
        let c = { Changed: signal() };
        c.Get = () => {
            return c.value;
        };
        contracts[id] = c;
    }
    return contracts[id];
}
let NOW = 2000000000;
let session = { id: "synthetic-session", serverId: "local", directory: "/workspace", messagesVersion: 1 };
let accountEvents = signal();
let accountReadDelay = null;
let localWindow = true;
let lastSvg = "";
let logoStatus = "loaded";
let logoLoads = 0;
let clipboardWrites = [];
let clipboardUnavailable = false;
let toastErrors = [],
    successes = [];
let focusedControl = null;
let services = {
    Toast: {
        Success: (title) => {
            successes.push(title);
        },
        Error: (title) => {
            toastErrors.push(title);
        },
    },
    Store: {
        Value: (_unused0, v) => {
            return {
                Get: () => {
                    return v;
                },
                Set: (n) => {
                    v = n;
                },
            };
        },
    },
    Images: {
        FromSvg: (svg) => {
            assert(svg.includes("<svg"));
            if (svg === modules.overview.routerLogo) {
                logoLoads++;
                return "fixture-logo";
            }
            lastSvg = svg;
            return "fixture-image";
        },
        State: (image) => ({ status: image === "fixture-logo" ? logoStatus : "loaded" }),
        Release: () => {},
    },
    Contracts: {
        Use: (id) => {
            return live(id);
        },
        Provide: (id, v) => {
            let c = live(id);
            c.value = v;
            c.Changed.Fire();
        },
    },
    App: { Platform: "linux", PluginDataDir: () => "/fixture/app data/exetrouter-dashboard" },
    System: {
        OpenExternal: (url) => {
            assert(url === "https://auth.openai.com/device");
        },
        Now: () => {
            return NOW * 1000;
        },
        CopyText: (text) => {
            if (clipboardUnavailable) {
                failTest("Synthetic clipboard failure");
            }
            clipboardWrites.push(text);
        },
    },
    I18n: {
        Number: (n, format) => {
            if (!format && n >= 0 && n % 1 === 0) {
                const grouped = String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
                return grouped;
            }
            return String(n);
        },
        Date: (v, style) => {
            // English/UTC date service for the token fixture.
            let dates = {
                [1990000000]: "Jan 22, 09:46 AM",
                [2010000000]: "Sep 10, 09:20 PM",
                [1999999700]: "May 18, 03:28 AM",
                [1999999941]: "May 18, 03:32 AM",
                [1999996400]: "May 18, 02:33 AM",
                [1999913600]: "May 17, 03:33 AM",
                [2000000060]: "May 18, 03:34 AM",
            };
            let full = dates[v / 1000];
            if (full && style === "monthDayTime") {
                return full;
            }
            if (full && style === "monthDay") {
                return full.split(",")[0];
            }
            return String(v);
        },
    },
    Layout: {
        Focus: (key) => {
            focusedControl = key;
        },
        OpenPanel: () => {},
        PanelState: () => {
            return "open";
        },
    },
    Sessions: {
        Routed: () => {
            return session;
        },
        Get: () => {
            return session;
        },
        RoutedChanged: signal(),
    },
    Server: {
        IsLive: () => {
            return true;
        },
        IsLocal: () => {
            return localWindow;
        },
        RpcAsync: async (rpc, method, input, options) => {
            assert(rpc === "exetrouter.accounts" && method === "get");
            assert(input.sessionID === session.id);
            assert(options.server === session.serverId && options.directory === session.directory);
            if (accountReadDelay) {
                await task.wait(accountReadDelay);
            }
            return { ok: true, json: { data: { output: { key: "synthetic-key", resource: "codex" } } } };
        },
        Connected: signal(),
        OnEvent: (name) => {
            assert(name === "rpc.exetrouter.accounts.changed");
            return accountEvents;
        },
    },
};
let savedConnection = {
    mode: "remote",
    host: "old.example.test",
    port: 2222,
    ssh_user: "operator",
    identity: "fixture-key",
    state_dir: "fixture-state",
    listen: "127.0.0.1:8888",
};
let loginPending = false,
    loginComplete = false;
let loginAccounts = [
    { id: 71, email: "inactive@example.test", state: "disabled" },
    { id: 42, email: "active@example.test", state: "active" },
];
const accountsByState = {};
function profileReply(savedConnection) {
    if (savedConnection.mode === "standalone") {
        return {
            mode: "Standalone",
            destination: savedConnection.listen,
            connection: savedConnection,
            fields: [],
            accounts: accountsByState[savedConnection.state_dir] || loginAccounts,
        };
    }
    return {
        mode: "Remote Server",
        destination: `${savedConnection.ssh_user}@${savedConnection.host}:${savedConnection.port}`,
        fields: [
            { label: "SSH host", value: savedConnection.host },
            { label: "Port", value: String(savedConnection.port) },
        ],
        accounts: [],
        connection: savedConnection,
    };
}
let fixtures = {
    update: { current: "0.0.1", latest: "0.0.2", available: true },
    doctor: {
        server: {
            schema_version: 1,
            capabilities: { weekly_capacity: 1 },
            checked_at: NOW,
            limits: {
                generations: { active_for_user: 1, per_user_limit: 12 },
                websockets: { active_for_user: 2, per_user_limit: 8 },
            },
            quota_accounts: [
                {
                    id: 1,
                    label: "Synthetic account",
                    weekly_capacity_multiplier: 1,
                    observation_key: "synthetic-key",
                    subscription: { plan_usd: 100 },
                    reset_credits: { available_count: 2, observed_at: NOW },
                    quota: {
                        windows: [
                            {
                                window_minutes: 300,
                                status: "current",
                                remaining_percent: 13,
                                observed_at: NOW,
                            },
                            {
                                window_minutes: 10080,
                                status: "current",
                                remaining_percent: 34,
                                observed_at: NOW,
                            },
                        ],
                    },
                    platform: {
                        budget: {
                            initial_usd_nanos: 1000000000,
                            remaining_usd_nanos: 980000000,
                            reset_at: NOW + 86400,
                        },
                    },
                },
            ],
        },
    },
    usage: {
        from_utc: NOW - 86400,
        to_utc: NOW,
        rows: [{ name: "total", requests: 7, total_tokens: 12 }],
        timeline: [{ from_utc: NOW - 2000, rows: [{ name: "total", requests: 7 }] }],
    },
    models: { data: [{ id: "test-model", capabilities: ["tools"] }] },
    token: [{ id: "test-token", name: "Synthetic token", created_at: 1990000000, expires_at: 2010000000 }],
    ["quota-history"]: { points: [{ kind: "weekly", window_minutes: 10080, hour: NOW, used_percent: 12 }] },
};
let updateCheckFailure = null;
let doctorUnavailable = false;
let modelsUnavailable = false;
let tokensUnavailable = false;
let stallTokenReads = false;
let bridgeKills = 0;
let issuedSecret = null,
    recoveredSecret = null;
let usageUnavailable = false;
let usageReadDelay = null;
let historyUnavailable = false;
services.Process = {
    Spawn: (spec) => {
        assert(spec.env.EXR_RUNE_DIR === services.App.PluginDataDir());
        assert(!spec.args[1].includes(spec.env.EXR_RUNE_DIR), "Private path was interpolated into shell code");
        if (!spec.keepStdin) {
            let args = spec.args;
            assert(args[0] === "-c" && args[1].includes("unset EXETROUTER_TOKEN"));
            requests.push(args);
            if (args[3] === "usage") {
                assert(!args.includes("total"));
            }
            const out = signal();
            const exited = signal();
            async function respond() {
                if (args[3] === "usage" && usageReadDelay) {
                    await task.wait(usageReadDelay);
                }
                if (
                    (args[3] === "usage" && usageUnavailable) ||
                    (args[3] === "quota-history" && historyUnavailable) ||
                    (args[3] === "models" && modelsUnavailable)
                ) {
                    return { code: 1 };
                }
                if (args[3] === "doctor" && doctorUnavailable) {
                    out.Fire(
                        "stdout",
                        '{"schema_version":1,"local":{"ssh_identity":"ok","management_ssh":"unavailable"},"server":null,"public_api":{"tls":"not_checked","websocket":"not_checked"}}',
                    );
                    return { code: 1 };
                }
                if (args[3] === "update" && updateCheckFailure) {
                    if (updateCheckFailure === "disabled") {
                        assert(args[1].includes("EXR_NO_UPDATE_CHECK"));
                        out.Fire("stdout", '{"disabled":true}');
                        return { code: 0 };
                    }
                    return { code: 1 };
                }
                const body = JSON.stringify(assert(fixtures[args[3]], args[3]));
                out.Fire("stdout", body.slice(0, 8));
                out.Fire("stdout", body.slice(8));
                return { code: 0 };
            }
            task.spawn(async () => {
                // The host queues process events until the script has attached its listeners.
                await Promise.resolve();
                exited.Fire(await respond());
            });
            return { Output: out, Exited: exited };
        }
        assert(spec.keepStdin && spec.args[3] === "desktop");
        let connection = { ...savedConnection };
        let secretPending = null;
        let running = true;
        let handle = {
            Output: signal(),
            Exited: signal(),
            Running: () => {
                return running;
            },
        };
        handle.Kill = () => {
            bridgeKills += 1;
            [running, secretPending] = [false, null];
            handle.Exited.Fire();
        };
        handle.Write = (text) => {
            assert(running);
            let request = JSON.parse(text);
            if (request.input.action === "token_list") {
                tokenReads += 1;
                if (stallTokenReads) {
                    return true;
                }
            } else {
                mutations.push(request.input);
            }
            let value = { status: "saved" };
            let action = request.input.action;
            assert(
                request.guard_profile ===
                    (action !== "copy_retry" && action !== "copy_discard" && action !== "update_install"),
            );
            if (
                request.guard_profile &&
                (connection.mode !== savedConnection.mode || connection.state_dir !== savedConnection.state_dir)
            ) {
                if (secretPending) {
                    value.status = "profile_change_pending_copy";
                } else {
                    connection = { ...savedConnection };
                    loginPending = false;
                    value.status = "profile_changed";
                }
            } else if (action === "token_list") {
                if (!tokensUnavailable) {
                    value.tokens = [];
                    for (const token of fixtures.token) {
                        if (!token.revoked_at) {
                            value.tokens.push(token);
                        }
                    }
                }
            } else if (request.input.action === "token_create") {
                assert(!secretPending);
                secretPending = "synthetic clipboard value " + String(mutations.length);
                issuedSecret = secretPending;
                value = { status: "copy_failed", copied: false, retryCopy: true };
            } else if (action === "token_rotate") {
                assert(request.input.id === fixtures.token[0].id && request.input.confirmed === true);
                fixtures.token[0] = { ...fixtures.token[0], id: "rotated-token" };
                value = { status: "copied", copied: true, retryCopy: false };
            } else if (request.input.action === "token_rename") {
                assert(request.input.id === fixtures.token[0].id);
                fixtures.token[0].name = request.input.name;
            } else if (request.input.action === "token_set_enabled") {
                assert(request.input.id === fixtures.token[0].id && request.input.confirmed === true);
                assert(typeof request.input.enabled === "boolean");
                fixtures.token[0].disabled = !request.input.enabled;
            } else if (request.input.action === "token_revoke") {
                assert(request.input.id === fixtures.token[0].id && request.input.confirmed === true);
                fixtures.token[0].revoked_at = NOW;
                value.status = "revoked";
            } else if (request.input.action === "token_model_guard") {
                assert(request.input.confirmed && request.input.id === fixtures.token[0].id);
                fixtures.token[0].model_guard = request.input.enabled ?? null;
            } else if (request.input.action === "token_fast_mode") {
                let input = request.input;
                assert(input.confirmed === true && input.id === fixtures.token[0].id);
                assert(input.enabled == null || typeof input.enabled === "boolean");
                fixtures.token[0].fast_mode = input.enabled;
            } else if (request.input.action === "update_install") {
                assert(request.input.confirmed === true && fixtures.update.available);
                let latest = fixtures.update.latest;
                fixtures.update = { current: latest, latest: latest, available: false };
                value = { status: "updated", update: fixtures.update };
            } else if (request.input.action === "copy_retry") {
                assert(secretPending);
                [recoveredSecret, secretPending] = [secretPending, null];
                value = { status: "copied", copied: true, retryCopy: false };
            } else if (request.input.action === "copy_discard") {
                assert(secretPending);
                secretPending = null;
                value = { status: "discarded", copied: false, retryCopy: false };
            } else if (request.input.action === "account_disable") {
                assert(request.input.confirmed === true);
                let target = null;
                for (const account of accountsByState[connection.state_dir] || loginAccounts) {
                    if (account.id === request.input.account) {
                        target = account;
                        break;
                    }
                }
                assert(target && target.state === "active");
                target.state = "disabled";
                value.status = "disabled";
            } else if (request.input.action === "login_start") {
                assert(connection.mode === "standalone" && !loginPending);
                loginPending = true;
                value = {
                    status: "pending",
                    login: { url: "https://auth.openai.com/device", code: "TEST-CODE" },
                };
            } else if (request.input.action === "login_status") {
                assert(loginPending);
                if (loginComplete) {
                    loginPending = false;
                    loginComplete = false;
                    loginAccounts.push({ id: 1, email: "fixture@example.test", state: "active" });
                    value = { status: "complete" };
                } else {
                    value = { status: "pending" };
                }
            } else if (request.input.action === "login_cancel") {
                assert(loginPending);
                loginPending = false;
                value = { status: "cancelled" };
            } else if (request.input.action === "profile") {
                value.profile = profileReply(connection);
            } else if (request.input.action === "configure") {
                connection = request.input.connection;
                savedConnection = { ...connection };
                value.profile = profileReply(connection);
            }
            let body = JSON.stringify({ id: request.id, value: value }) + "\n";
            handle.Output.Fire("stdout", body.slice(0, 8));
            handle.Output.Fire("stdout", body.slice(8));
            return true;
        };
        assert(spec.stdin, "Initial request must be provided to Spawn");
        let connectExit = handle.Exited.Connect;
        handle.Exited.Connect = (callback) => {
            connectExit(callback);
            handle.Write(spec.stdin);
        };
        return handle;
    },
};
let ctx = {
    FocusChanged: signal(),
    GetService: (n) => {
        if (n === "Process") {
            assert(capabilities.includes("process"), 'Process requires "process" in plugin.toml');
        }
        return assert(services[n], n);
    },
    CreateSignal: signal,
    CreateEditor: (text) => {
        return editor(text);
    },
};
function windowContext(windowRegistrations) {
    let window = { ...ctx };
    windowRegistrations.dialogs = {};
    let dialog = {
        Open: (id) => {
            assert(windowRegistrations.dialogs[id], id);
            windowRegistrations.Dialog = windowRegistrations.dialogs[id];
            windowRegistrations.dialogOpen = id;
        },
        Close: () => {
            windowRegistrations.dialogOpen = null;
        },
        IsOpen: (id) => {
            return windowRegistrations.dialogOpen === id;
        },
    };
    let menu = {
        OpenAsync: async (spec) => {
            windowRegistrations.lastMenu = spec;
            let pick = windowRegistrations.menuPick;
            windowRegistrations.menuPick = null;
            for (const entry of spec.items.flatMap((e) => [e, ...((e.enabled !== false && e.children) || [])])) {
                if (pick && entry.id === pick && entry.enabled !== false) {
                    return pick;
                }
            }
            return null;
        },
    };
    window.GetService = (name) => {
        if (name === "Menu") {
            return menu;
        }
        if (name === "Store" && windowRegistrations.preferences) {
            return {
                Value: (key, defaults) =>
                    services.Store.Value(key, { ...defaults, ...windowRegistrations.preferences }),
            };
        }
        return name === "Dialog" ? dialog : ctx.GetService(name);
    };
    for (const name of ["Command", "MenuItem", "Panel", "ComposerPill", "Dialog"]) {
        window["Add" + name] = (spec) => {
            if (name === "Dialog") windowRegistrations.dialogs[spec.id] = spec;
            else windowRegistrations[name] = spec;
        };
    }
    return window;
}
let view = {
    Memo: (_unused0, _unused1, f) => {
        return f();
    },
    Handler: (f) => {
        return f;
    },
};
function render(window) {
    let active = window || registrations;
    let panel = active.Panel.render(view, { width: active.width ?? 520, height: 720, active: true });
    if (active.dialogOpen) {
        return { children: [active.Dialog.render(view), panel] };
    }
    return panel;
}
function find(node, text) {
    if (
        node.text === text ||
        (node.props &&
            (node.props.label === text ||
                node.props.text === text ||
                node.props.placeholder === text ||
                node.props.title === text ||
                node.props.description === text ||
                node.props.help === text))
    ) {
        return node;
    }
    for (const child of node.children || []) {
        let result = find(child, text);
        if (result) {
            return result;
        }
    }
    return null;
}
async function click(text, window) {
    let button = assert(find(render(window), text), text);
    assert(!button.props.disabled, text);
    assert(typeof button.props.onPress === "function", "Not interactive: " + text);
    await button.props.onPress();
    await flush();
}
