// =============================================================
//  realServer.js
//  Sobe o FastAPI deste repositório (server/main.py) numa porta livre,
//  com um diretório de dados próprio, para os testes de ponta a ponta.
// =============================================================

import { spawn } from "node:child_process";
import { existsSync, statSync } from "node:fs";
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

/** O servidor nativo (Rust) já compilado: o mais recente entre release e debug. */
export const nativeServerBin = ["release", "debug"]
    .flatMap((profile) => ["reminder-server.exe", "reminder-server"].map((name) => join(repoRoot, "native", "reminder-server", "target", profile, name)))
    .filter(existsSync)
    .sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];

/** O ajudante de transcrição rodando do código-fonte (o servidor nativo o sobe sob demanda). */
export const whisperHelperCmd = python ? JSON.stringify([python, join(repoRoot, "server", "whisper_entrypoint.py")]) : undefined;

/**
 * Sobe um servidor com o backend deste repositório.
 * - `kind: "python"` (padrão): uvicorn com `server/main.py`, a referência.
 * - `kind: "native"`: o binário Rust (`REMINDER_SERVER_BIN` ou o compilado em `native/`).
 * `REMINDER_SERVER_BIN` no ambiente troca o padrão pelo binário: assim os
 * testes de ponta a ponta já existentes rodam contra o servidor nativo.
 */
export async function startServer(dataDir, port, { kind, env = {} } = {}) {
    const bin = kind === "python" ? undefined : process.env.REMINDER_SERVER_BIN || (kind === "native" ? nativeServerBin : undefined);
    const output = [];
    const command = bin
        ? [bin, ["--host", "127.0.0.1", "--port", String(port)]]
        : [python, ["-m", "uvicorn", "main:app", "--app-dir", "server", "--host", "127.0.0.1", "--port", String(port), "--log-level", "warning"]];
    const childEnv = {
        ...process.env,
        REMINDER_DATA_DIR: dataDir,
        PYTHONUTF8: "1",
        ...(bin && whisperHelperCmd ? { REMINDER_WHISPER_CMD: whisperHelperCmd } : {}),
        ...env,
    };
    // `env: { NOME: null }` tira a variável herdada (ex.: testar a leitura do .env).
    for (const [name, value] of Object.entries(childEnv)) if (value === null || value === undefined) delete childEnv[name];
    const child = spawn(command[0], command[1], {
        cwd: repoRoot,
        env: childEnv,
        stdio: ["ignore", "pipe", "pipe"],
        windowsHide: true,
    });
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
