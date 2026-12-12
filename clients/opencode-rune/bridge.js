const native = require("./native");

// Identical metadata reads in different windows keep the same generation.
function sameTokenRows(previous, current) {
    return (
        previous?.length === current.length &&
        current.every((row, index) => {
            const old = previous[index];
            return (
                row != null &&
                old != null &&
                typeof row === "object" &&
                typeof old === "object" &&
                Object.keys(row).length === Object.keys(old).length &&
                Object.keys(row).every((key) => old[key] === row[key])
            );
        })
    );
}

// One process and at most one outstanding operation per app. Only the matching
// ticket can collect the result. Losing the response never replays a mutation.
module.exports = function createBridge(client, clipboard, now, profileChanged, tokensChanged) {
    let child = null;
    let chunks = [];
    let bytes = 0;
    let sequence = 0;
    let pending = false;
    let operation = "";
    let result = null;
    let expiresAt = 0;
    let revision = 0;
    let tokenGeneration = 0;
    let tokenRows = null;
    let copyPending = false;
    let copyRevision = 0;

    function setTokenRows(rows) {
        tokenRows = rows;
        tokensChanged(++tokenGeneration);
    }

    // Profile and clipboard revisions are independent; the live bridge may
    // still hold a secret from the previous profile.
    function setClipboard(value) {
        if (copyPending !== value) {
            copyPending = value;
            clipboard(value, ++copyRevision);
        }
    }

    function invalidateProfile() {
        revision++;
        tokenRows = null;
        profileChanged(revision);
    }

    function finish(reply) {
        result = { ...reply, revision };
        expiresAt = now() + 30000;
        pending = false;
    }

    function expireReply() {
        if (result && now() >= expiresAt) {
            result = null;
        }
    }

    function fail() {
        chunks = [];
        bytes = 0;
        setClipboard(false);
        const old = child;
        child = null;
        invalidateProfile();
        finish({ status: "Interrupted; refresh before repeating an operation." });
        if (old?.Running()) {
            old.Kill();
        }
    }

    function accept(line) {
        bytes += native.byteLength(line);
        if (bytes > 8388608) {
            fail();
            return;
        }
        const newline = line.indexOf("\n");
        chunks.push(line);
        if (newline < 0) {
            return;
        }
        if (newline !== line.length - 1) {
            fail();
            return;
        }
        let reply;
        try {
            reply = JSON.parse(chunks.join(""));
        } catch {
            fail();
            return;
        }
        chunks = [];
        bytes = 0;
        if (!pending || reply?.id !== sequence) {
            fail();
            return;
        }
        const value = reply.value;
        const status = value?.status;
        if (operation === "configure" || status === "profile_changed" || status === "profile_change_pending_copy") {
            invalidateProfile();
        }
        if (typeof status !== "string" || native.byteLength(status) > 256) {
            finish({ status: "Operation failed; refresh before repeating." });
            return;
        }
        if (operation === "token_list" && Array.isArray(value.tokens) && !sameTokenRows(tokenRows, value.tokens)) {
            setTokenRows(value.tokens);
        }
        if (value.retryCopy || operation === "copy_retry" || operation === "copy_discard") {
            setClipboard(value.retryCopy === true);
        }
        let publicStatus = status;
        if (status === "profile_changed") {
            publicStatus = "Profile changed; refresh and review the action again.";
        } else if (status === "profile_change_pending_copy") {
            publicStatus = "Profile changed; copy or discard the pending secret before refreshing.";
        }
        finish({
            status: publicStatus,
            copied: value.copied === true,
            retryCopy: value.retryCopy === true,
            login: value.login,
            profile: value.profile,
            tokens: value.tokens,
            tokenGeneration,
            update: value.update,
        });
    }

    function start(input, expectedRevision, expectedTokens) {
        const action = input.action;
        const copyAction = action === "copy_retry" || action === "copy_discard";
        const guarded = !copyAction && action !== "update_install";
        if (copyAction && (!copyPending || expectedRevision !== copyRevision)) {
            return [null, "The pending clipboard copy changed; review it again."];
        }
        // Timeouts can kill the only process holding the secret.
        if (copyPending && !copyAction) {
            return [null, "Copy or discard the pending secret before using native actions.", true];
        }
        if (guarded && action !== "profile" && action !== "token_list" && expectedRevision !== revision) {
            return [null, "Profile changed; refresh and review the action again."];
        }
        expireReply();
        if (pending || result) {
            return [null, "Another native operation is running."];
        }
        const tokenMutation = action.startsWith("token_") && action !== "token_list";
        if (tokenMutation && action !== "token_create" && (!tokenRows || expectedTokens !== tokenGeneration)) {
            return [null, "Token list changed; review the action again."];
        }
        const id = ++sequence;
        const frame = JSON.stringify({ id, input, guard_profile: guarded }) + "\n";
        if (native.byteLength(frame) > 65536) {
            return [null];
        }
        pending = true;
        operation = action;
        result = null;
        if (tokenMutation) {
            setTokenRows(null);
        }
        try {
            if (!child) {
                // Spawn is queued; Write can run before the host attaches stdin.
                const handle = client.desktop(frame);
                child = handle;
                handle.Output.Connect((stream, line) => {
                    if (child === handle && stream === "stdout") {
                        accept(line);
                    }
                });
                handle.Exited.Connect(() => {
                    if (child === handle) {
                        child = null;
                        if (pending) {
                            fail();
                        } else {
                            invalidateProfile();
                            setClipboard(false);
                        }
                    }
                });
            } else if (!child.Write(frame)) {
                fail();
            }
        } catch {
            fail();
        }
        task.delay(action === "update_install" ? 600 : 55, () => {
            if (pending && sequence === id) {
                fail();
            }
        });
        return [id];
    }

    return {
        start,
        idle() {
            expireReply();
            return !copyPending && !pending && !result;
        },
        revision: () => revision,
        collect(id) {
            expireReply();
            if (id !== sequence || (!pending && !result)) {
                return { status: "Result superseded; refresh metadata." };
            }
            return result;
        },
        acknowledge(id) {
            if (id === sequence && !pending) {
                result = null;
            }
        },
    };
};
