// GUI hosts cache their login environment. An optional private install lets
// a source plugin use its matching client without replacing the user's CLI.
// Only fixed code runs in the shell: the host path and argv are separate.
const command = `unset EXETROUTER_TOKEN
if [ -n "$EXR_RUNE_BINARY" ]; then exec "$EXR_RUNE_BINARY" "$@"; fi
if [ -n "$EXR_RUNE_DIR" ] && [ -x "$EXR_RUNE_DIR/bin/exr" ]; then exec "$EXR_RUNE_DIR/bin/exr" "$@"; fi
if command -v exr >/dev/null; then exec exr "$@"; fi
exec "$HOME/.local/bin/exr" "$@"`;

// Fast path for ASCII; only encode when UTF-16 length differs from wire bytes.
function byteLength(text) {
    return /[^\x00-\x7f]/.test(text) ? new TextEncoder().encode(text).length : text.length;
}

async function readReport(process, spec, maxBytes, allowNonzero) {
    try {
        spec.timeout = 50;
        const handle = process.Spawn(spec);
        const chunks = [];
        let bytes = 0;
        handle.Output.Connect((stream, text) => {
            if (bytes > maxBytes) {
                return;
            }
            bytes += byteLength(text);
            if (bytes > maxBytes) {
                chunks.length = 0;
                handle.Kill();
            } else if (stream === "stdout") {
                chunks.push(text);
            }
        });
        // The exit signal follows Output. Subscribe directly: Rune's Signal.Wait()
        // can reject when it registers a waiter owned by a spawned task.
        const exit = await new Promise((resolve) => handle.Exited.Once(resolve));
        if (
            bytes > maxBytes ||
            exit.code == null ||
            exit.killed ||
            exit.timedOut ||
            (exit.code !== 0 && !allowNonzero)
        ) {
            return null;
        }
        const report = JSON.parse(chunks.join(""));
        return report && typeof report === "object" ? report : null;
    } catch {
        return null;
    }
}

function client(ctx) {
    const process = ctx.GetService("Process");
    const app = ctx.GetService("App");
    const dir = app.PluginDataDir();
    function spec(args) {
        return app.Platform === "windows"
            ? { program: "exr", args }
            : { program: "/bin/sh", args: ["-c", command, "exr", ...args], env: { EXR_RUNE_DIR: dir } };
    }

    function read(args) {
        const request = spec(args);
        request.env = { ...request.env, EXR_NO_UPDATE_CHECK: "1" };
        return readReport(process, request, 8388608, args[0] === "doctor");
    }

    async function update() {
        const request = spec(["update", "--check", "--json"]);
        if (app.Platform !== "windows") {
            request.args[1] =
                'if [ -n "${EXR_NO_UPDATE_CHECK+x}" ]; then echo \'{"disabled":true}\'; exit 0; fi; ' + command;
        }
        const report = await readReport(process, request, 65536, false);
        if (report?.disabled === true) {
            return [null, "Update check disabled by EXR_NO_UPDATE_CHECK."];
        }
        if (typeof report?.available === "boolean") {
            return [report, null];
        }
        return [null, "Update check unavailable."];
    }

    function desktop(frame) {
        return process.Spawn({ ...spec(["desktop"]), keepStdin: true, stdin: frame });
    }
    return { read, update, desktop };
}

module.exports = { client, byteLength };
