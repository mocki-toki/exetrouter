#!/usr/bin/env python3
"""Run the actual Psychoscript entrypoints against an offline Rune test host."""
import json
import os
from pathlib import Path
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PLUGIN = ROOT / "clients/opencode-rune"


def script(startup_failure):
    manifest = tomllib.loads((PLUGIN / "plugin.toml").read_text())
    parts = ["const factories = {"]
    for file in sorted(PLUGIN.glob("*.js")):
        parts.append(f"{json.dumps(file.stem)}: (require, module, task) => {{\n{file.read_text()}\n}},")
    parts.append(
        """};
const loaded = {};
function load(name, libraries, task) {
    if (loaded[name]) {
        return loaded[name].exports;
    }
    const module = { exports: {} };
    loaded[name] = module;
    factories[name]((specifier) => {
        if (specifier.startsWith("./")) {
            return load(specifier.slice(2), libraries, task);
        }
        if (!Object.hasOwn(libraries, specifier)) {
            throw new Error("Unmocked plugin library: " + specifier);
        }
        return libraries[specifier];
    }, module, task);
    return module.exports;
}
async function runTests() {"""
    )
    parts.append("const startupFailure = " + json.dumps(startup_failure) + ";")
    parts.append("const capabilities = " + json.dumps(manifest.get("capabilities", [])) + ";")
    for test in ("rune_host", "rune_dashboard"):
        parts.append((ROOT / "tests" / f"{test}.js").read_text())
    parts.append("}")
    return "\n".join(parts)


if __name__ == "__main__":
    for failure in ("unavailable", "disabled", None):
        source = script(failure) + """
let completed = false;
process.on("beforeExit", () => {
    if (!completed && !process.exitCode) {
        console.error("Rune tests stopped before their assertions finished");
        process.exitCode = 1;
    }
});
runTests().then(() => { completed = true; }).catch(error => {
    console.error(error);
    process.exitCode = 1;
});
"""
        subprocess.run([os.environ.get("NODE", "node"), "-"], input=source, text=True, check=True)
