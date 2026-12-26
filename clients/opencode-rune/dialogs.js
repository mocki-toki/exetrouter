const ui = require("@opencode/ui");
const { byteLength } = require("./native");
const { body, heading, caption, button, segments, loading, notice } = require("./components");

function promptFor(input, name) {
    switch (input.action) {
        case "token_create":
            return [
                "Create token",
                "The secret will be copied directly to your clipboard, never displayed.",
                "Create and copy",
            ];
        case "token_rename":
            return ["Rename token", "Change the encrypted label without changing its secret.", "Save name"];
        case "token_model_guard": {
            const mode = input.enabled == null ? "inherit server default" : input.enabled ? "on" : "off";
            return [
                "Change model guard?",
                `${name}: ${mode}. Background checks consume quota. Output may arrive before verification. A confirmed session downgrade ends the session.`,
                "Save",
            ];
        }
        case "token_fast_mode": {
            const mode = input.enabled == null ? "default" : input.enabled ? "allow" : "block";
            return [
                "Change Fast mode?",
                `${name}: ${mode}. Default inherits the server policy; allow and block override it.`,
                "Save",
            ];
        }
        case "token_set_enabled":
            return input.enabled
                ? ["Enable token?", `${name} will work again with its existing secret.`, "Enable"]
                : [
                      "Disable token temporarily?",
                      `${name} will stop authorizing new requests. You can enable it later without changing the secret.`,
                      "Disable",
                  ];
        case "token_rotate":
            return [
                "Rotate token?",
                `Replace ${name}. The old secret stops working immediately. The new secret is copied directly to your clipboard.`,
                "Rotate and copy",
                true,
            ];
        case "token_revoke":
            return [
                "Revoke token?",
                `${name} will stop authorizing new requests. This cannot be undone.`,
                "Revoke",
                true,
            ];
        case "copy_discard":
            return [
                "Discard uncopied secret?",
                "This secret cannot be retrieved afterward. You can rotate the token to replace it.",
                "Discard secret",
                true,
            ];
        case "configure":
            return [
                "Configure connection",
                "Save the native exr profile. Existing keys and private state are preserved.",
                "Save connection",
            ];
        case "account_disable":
            return [
                "Disable account?",
                `New requests will stop using ${name}. Existing responses can finish. Reauthorize it to enable it again.`,
                "Disable account",
                true,
            ];
        case "update_install":
            return [
                "Update exr?",
                `Install ${name} using the existing installation method and prefix. Settings, accounts and keys are preserved. Reopen the dashboard after installation.`,
                "Install update",
            ];
        case "login_start":
            return [
                input.account == null ? "Add account" : "Reauthorize account",
                name || "Sign in to ChatGPT through your browser.",
            ];
    }
}

const fieldLabels = {
    name: "Token name",
    days: "Expires in days",
    api_url: "HTTP API URL (optional)",
    host: "SSH host",
    port: "SSH port",
    ssh_user: "SSH username",
    identity: "Private key path",
    listen: "Loopback listen address",
    state_dir: "Private state directory",
};
const modes = [
    { value: "remote", label: "Remote server" },
    { value: "standalone", label: "Standalone" },
];
const signInFailure =
    "Sign-in could not be completed. Close this dialog and inspect account metadata before trying again.";

// Keep the exact row, profile and clipboard revisions from the invoking view.
// A refresh while a menu or dialog is open must never retarget its action.
module.exports = function actionDialog(ctx, environment, redraw, run, blocked) {
    const dialog = ctx.GetService("Dialog");
    const toast = ctx.GetService("Toast");
    const editors = {};
    let active = null;
    for (const key of Object.keys(fieldLabels)) {
        const editor = ctx.CreateEditor("");
        editor.Changed.Connect(redraw);
        editors[key] = editor;
    }

    function close(form) {
        if (form !== active) return;
        active = null;
        if (form.login && !form.running) cancelLogin(form);
        if (dialog.IsOpen("dashboard-action")) dialog.Close();
        redraw();
    }
    function cancelLogin(form) {
        form.login = null;
        task.spawn(async () => {
            await run({ action: "login_cancel" }, form.binding);
        });
    }
    async function signIn(form) {
        let input = form.input;
        while (active === form) {
            form.running = true;
            const result = await run(input, form.binding);
            form.running = false;
            if (result.status === "complete") {
                form.login = null;
                close(form);
                toast.Success("Account signed in");
                return;
            }
            if (result.login) form.login = result.login;
            if (form !== active) {
                if (form.login) cancelLogin(form);
                return;
            }
            if (!result.deferred && (result.status !== "pending" || !form.login)) {
                form.error = result.error || signInFailure;
                redraw();
                return;
            }
            if (form.login) input = { action: "login_status" };
            redraw();
            await task.wait(2);
        }
    }

    function open(input, name, connection, binding) {
        if (active) return;
        const form = {
            input,
            binding,
            prompt: promptFor(input, name),
            mode: connection?.mode,
            login: null,
            error: null,
            running: false,
        };
        if (connection) {
            for (const key of Object.keys(editors)) editors[key].SetText(String(connection[key] ?? ""));
        } else if (input.action === "token_create" || input.action === "token_rename") {
            editors.name.SetText(name ?? "");
            editors.days.SetText("90");
        }
        active = form;
        dialog.Open("dashboard-action");
        if (input.action === "token_create" || input.action === "token_rename") editors.name.Focus();
        if (connection) editors[form.mode === "remote" ? "api_url" : "listen"].Focus();
        if (input.action === "login_start") task.spawn(() => signIn(form));
        redraw();
    }

    function payload(form) {
        const input = form.input;
        if (input.action === "configure") {
            const connection = { mode: form.mode };
            for (const key of ["api_url", "host", "ssh_user", "identity", "listen", "state_dir"]) {
                connection[key] = editors[key].Text();
            }
            const port = editors.port.Text();
            connection.port = /^\d+$/.test(port) ? Number(port) : 0;
            if (!connection.api_url) connection.api_url = null;
            if (form.mode === "standalone") {
                if (!connection.listen.trim() || !connection.state_dir.trim()) return null;
                if (connection.port < 1 || connection.port > 65535) connection.port = 22;
            } else if (
                !connection.host.trim() ||
                !connection.ssh_user.trim() ||
                !connection.identity.trim() ||
                connection.port < 1 ||
                connection.port > 65535
            )
                return null;
            return { ...input, connection };
        }
        if (input.action === "token_create" || input.action === "token_rename") {
            const raw = editors.name.Text();
            const name = raw.trim();
            if (!name || byteLength(name) > 80 || /[\x00-\x1f\x7f]/.test(raw)) return null;
            if (input.action === "token_rename") return { ...input, name };
            const days = editors.days.Text();
            if (!/^\d+$/.test(days) || Number(days) < 1 || Number(days) > 365) return null;
            return { ...input, name, days: Number(days) };
        }
        return input;
    }

    function loginContent(view, form) {
        if (form.error) return [notice(form.error)];
        const login = form.login;
        if (!login) return [loading("Requesting browser sign-in…")];
        return [
            body("Enter this one-time code in your browser:"),
            heading(login.code, { size: 20, lineHeight: 24, tabular: true, tracking: 2 }),
            button(
                view,
                "Open sign-in page",
                () => {
                    if (active !== form || login !== form.login) return;
                    try {
                        if (/^https:\/\/(auth\.openai\.com|chatgpt\.com)\//i.test(login.url)) {
                            ctx.GetService("System").OpenExternal(login.url);
                            return;
                        }
                    } catch {
                        // Show the same safe error for invalid and unavailable links.
                    }
                    form.error = signInFailure;
                    redraw();
                },
                { size: "normal" },
            ),
            caption(
                "Waiting for sign-in. OAuth credentials are never sent to this window." +
                    (form.input.account != null ? " Sign in to the same account to reauthorize it." : ""),
            ),
        ];
    }

    ctx.AddDialog({
        id: "dashboard-action",
        title: "ExetRouter",
        size: "normal",
        hideScrollbar: true,
        onDismiss: () => {
            if (active) close(active);
        },
        render: (view) => {
            const form = active;
            if (!form) return null;
            const [title, description, submitText, danger] = form.prompt;
            const action = form.input.action;
            const login = action === "login_start";
            const configuring = action === "configure";
            const token = action === "token_create" || action === "token_rename";
            const disabled = () => form.running || !!form.error || blocked(action) || !payload(form);
            function submit() {
                if (active !== form || disabled()) return;
                const input = payload(form);
                form.running = true;
                redraw();
                task.spawn(async () => {
                    const result = await run(input, form.binding);
                    form.running = false;
                    if (result.error) {
                        if (active === form) form.error = result.error;
                        else toast.Error(result.error);
                        redraw();
                        return;
                    }
                    close(form);
                    if (result.retryCopy) toast.Error("Token issued, but not copied. Retry copying in Tokens.");
                    else toast.Success(result.copied ? "Secret copied to clipboard" : "Changes applied");
                });
            }
            function field(key) {
                return ui.col({ w: "full", gap: 8 }, [
                    body(fieldLabels[key]),
                    ui.field({
                        key: `edit-${key}`,
                        label: fieldLabels[key],
                        editor: editors[key],
                        w: "full",
                        h: 28,
                        disabled: form.running || !!form.error,
                        onSubmit: view.Handler(submit),
                    }),
                ]);
            }
            const contents = login ? loginContent(view, form) : [];
            if (token) {
                contents.push(field("name"));
                if (action === "token_create") {
                    contents.push(
                        field("days"),
                        caption("Choose 1–365 days. Clipboard support is checked before issuance."),
                    );
                }
            }
            if (configuring) {
                contents.push(
                    segments(environment(view, 408), "connection-mode", "Connection type", modes, form.mode, (next) => {
                        if (active === form && !form.running) {
                            form.mode = next;
                            redraw();
                        }
                    }),
                );
                if (form.mode === "remote") {
                    for (const key of ["api_url", "host", "port", "ssh_user", "identity"]) contents.push(field(key));
                    contents.push(
                        caption(
                            "Register your public key with the operator and verify the host key first. The private key itself is not stored in this profile.",
                        ),
                    );
                } else contents.push(field("listen"), field("state_dir"));
            }
            if (form.error && !login) contents.push(notice(form.error));
            return ui.col({ w: "full" }, [
                ui.dialogHeader({ title, description, closeLabel: "Close", hideClose: form.running && !login }),
                contents.length > 0 && ui.col({ w: "full", gap: login ? 24 : 16, px: 16, pb: 16 }, contents),
                ui.row({ w: "full", pad: 16, gap: 8, wrap: true, justify: "end" }, [
                    button(view, login ? "Cancel sign-in" : form.error ? "Close" : "Cancel", () => close(form), {
                        variant: "ghost",
                        size: "normal",
                        autofocus: !token && !configuring,
                        disabled: !login && form.running,
                    }),
                    !login &&
                        button(view, submitText, submit, {
                            size: "normal",
                            variant: danger ? "danger" : "neutral",
                            disabled: disabled(),
                            loading: form.running,
                        }),
                ]),
            ]);
        },
    });
    return { open, isOpen: () => active != null };
};
