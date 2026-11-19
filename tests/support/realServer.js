// =============================================================
//  realServer.js
//  Sobe o FastAPI deste repositório (server/main.py) numa porta livre,
//  com um diretório de dados próprio, para os testes de ponta a ponta.
// =============================================================

import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { createServer } from "node:net";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");

/** O Python do venv do backend, ou undefined (os testes ficam de fora). */
export const python = [
    join(repoRoot, "server", ".venv", "Scripts", "python.exe"),
    join(repoRoot, "server", ".venv", "bin", "python"),
].find(existsSync);

export function freePort() {
    return new Promise((done, fail) => {
        const probe = createServer();
        probe.once("error", fail);
        probe.listen(0, "127.0.0.1", () => {
            const { port } = probe.address();
            probe.close(() => done(port));
        });
    });
}

async function waitUntilUp(base, child, output) {
    const deadline = Date.now() + 30_000;
    while (Date.now() < deadline) {
        if (child.exitCode !== null) throw new Error(`O servidor saiu (código ${child.exitCode}):
${output.join("")}`);
        try {
            const response = await fetch(`${base}/`);
            if (response.ok) return;
        } catch {
            // ainda subindo
        }
        await new Promise((r) => setTimeout(r, 200));
    }
    throw new Error(`O servidor não subiu em 30 s:
${output.join("")}`);
}

/** Um processo uvicorn com o backend deste repositório. */
export async function startServer(dataDir, port) {
    const output = [];
    const child = spawn(
        python,
        ["-m", "uvicorn", "main:app", "--app-dir", "server", "--host", "127.0.0.1", "--port", String(port), "--log-level", "warning"],
        {
            cwd: repoRoot,
            env: { ...process.env, REMINDER_DATA_DIR: dataDir, PYTHONUTF8: "1" },
            stdio: ["ignore", "pipe", "pipe"],
            windowsHide: true,
        },
    );
    child.stdout.on("data", (chunk) => output.push(String(chunk)));
    child.stderr.on("data", (chunk) => output.push(String(chunk)));
    const base = `http://127.0.0.1:${port}`;
    await waitUntilUp(base, child, output);
    return {
        base,
        async stop() {
            if (child.exitCode !== null) return;
            const exited = new Promise((r) => child.once("exit", r));
            child.kill();
            await exited;
        },
    };
}
