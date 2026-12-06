// @vitest-environment node
// =============================================================
//  Troca do servidor Python pelo nativo (Rust) num app já em uso.
//
//  1. `.env` do diretório de dados: o app instalado tira dele a
//     chave do Gemini. Os dois servidores leem o mesmo arquivo do
//     mesmo jeito (aspas, comentários, `export`, linha inválida).
//     O Gemini é falso: nenhuma chave sai desta máquina.
//  2. O mesmo `sync.db`: o que o Python gravou o Rust lê, e o que
//     o Rust gravou o Python lê (o caminho de volta, se preciso).
// =============================================================

import { createHash } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { freePort, nativeServerBin, python, startServer } from "./support/realServer";

const nativeBin = process.env.REMINDER_SERVER_BIN || nativeServerBin;
const sha256 = (text) => createHash("sha256").update(text).digest("hex");

describe.runIf(Boolean(python && nativeBin))("migração Python → nativo", () => {
    const dirs = [];
    let gemini;
    let geminiUrl;
    const keys = [];

    beforeAll(async () => {
        gemini = createServer((request, response) => {
            keys.push(request.headers["x-goog-api-key"]);
            request.resume();
            request.on("end", () => {
                response.writeHead(200, { "content-type": "application/json" });
                response.end("{\"candidates\":[]}");
            });
        });
        const port = await freePort();
        await new Promise((done) => gemini.listen(port, "127.0.0.1", done));
        geminiUrl = `http://127.0.0.1:${port}/v1beta/models/x:generateContent`;
    });

    afterAll(async () => {
        await new Promise((done) => gemini?.close(done));
        for (const dir of dirs) rmSync(dir, { recursive: true, force: true });
    });

    const tempDir = (label) => {
        const dir = mkdtempSync(join(tmpdir(), `reminder-migracao-${label}-`));
        dirs.push(dir);
        return dir;
    };

    /** O que cada servidor tirou do .env: chave carregada, chave repassada e origens do CORS. */
    async function observe(kind, envText) {
        const dir = tempDir(kind);
        writeFileSync(join(dir, ".env"), envText);
        // GEMINI_API_KEY e REMINDER_ALLOWED_ORIGINS fora do ambiente: valem as do .env.
        const server = await startServer(dir, await freePort(), {
            kind,
            env: { GEMINI_API_KEY: null, REMINDER_ALLOWED_ORIGINS: null, REMINDER_ENV_FILE: null, REMINDER_GEMINI_URL: geminiUrl },
        });
        try {
            const health = await (await fetch(`${server.base}/`)).json();
            keys.length = 0;
            const proxied = await fetch(`${server.base}/api/gemini`, {
                method: "POST",
                headers: { "content-type": "application/json" },
                body: JSON.stringify({ contents: [], generationConfig: { responseMimeType: "application/json", responseSchema: null } }),
            });
            const origins = {};
            for (const origin of ["http://a.test", "http://b.test", "http://c.test", "http://d.test", "http://localhost:5173"]) {
                const response = await fetch(`${server.base}/`, { headers: { Origin: origin } });
                origins[origin] = response.headers.get("access-control-allow-origin");
            }
            // Só o hash: se o .env de teste não valer, a chave real do server/.env não aparece no relatório.
            const forwardedKey = keys[0] ? sha256(keys[0]).slice(0, 16) : null;
            return { apiKeyLoaded: health.api_key_loaded, geminiStatus: proxied.status, forwardedKey, origins };
        } finally {
            await server.stop();
        }
    }

    it.each([
        ["aspas duplas e comentário", "GEMINI_API_KEY=\"chave entre aspas\"  # comentário\nREMINDER_ALLOWED_ORIGINS=http://a.test,http://b.test # comentário\n"],
        ["export, aspas simples e linha inválida", "export GEMINI_API_KEY='chave-simples'\nlinha invalida sem igual\nREMINDER_ALLOWED_ORIGINS=\"http://c.test\"\n"],
        ["sinal de igual no valor e espaços", "# só comentário\nGEMINI_API_KEY=chave=com=iguais\nREMINDER_ALLOWED_ORIGINS = http://d.test  \n"],
        ["CRLF", "GEMINI_API_KEY=chave-crlf\r\nREMINDER_ALLOWED_ORIGINS=http://a.test\r\n"],
        ["escapes entre aspas duplas", "GEMINI_API_KEY=\"a\\\"b\\\\c\"\nREMINDER_ALLOWED_ORIGINS='http://b.test' # x\n"],
        ["interpolação ${VAR}", "BASE_T=http://c.test\nREMINDER_ALLOWED_ORIGINS=${BASE_T},${NAO_EXISTE:-http://d.test}\nGEMINI_API_KEY=k-${BASE_T}\n"],
        ["chave entre aspas simples e chave sem =", "'GEMINI_API_KEY'=chave-aspas\nREMINDER_ALLOWED_ORIGINS\nOUTRA=1\n"],
    ])("lê o .env do diretório de dados igual: %s", async (_label, envText) => {
        const reference = await observe("python", envText);
        const native = await observe("native", envText);
        expect(native).toEqual(reference);
        expect(reference.apiKeyLoaded).toBe(true);
        expect(reference.forwardedKey).toBeTruthy();
    }, 60_000);

    it("BOM no começo do .env: a 1ª variável não vale nos dois (comportamento do python-dotenv)", async () => {
        const envText = "﻿REMINDER_ALLOWED_ORIGINS=http://a.test\r\nGEMINI_API_KEY=chave-bom\r\n";
        const reference = await observe("python", envText);
        const native = await observe("native", envText);
        expect(native).toEqual(reference);
        expect(reference.origins["http://a.test"]).toBeNull();
        expect(reference.forwardedKey).toBe(sha256("chave-bom").slice(0, 16));
    }, 60_000);

    it("o mesmo sync.db passa do Python para o Rust e volta", async () => {
        const dir = tempDir("syncdb");
        const keyHex = "33".repeat(32);
        const token = sha256(`reminder-sync-auth|${keyHex}`);
        const auth = { Authorization: `Bearer ${token}`, "content-type": "application/json" };
        const envelope = (id, updatedAt, deleted = false) => ({ entity: "task", id, updatedAt, deleted, payload: `v1.aXY=.${Buffer.from(id).toString("base64")}` });
        const env = { GEMINI_API_KEY: "" };
        const withServer = async (kind, work) => {
            const server = await startServer(dir, await freePort(), { kind, env });
            try {
                return await work(async (path, init = {}) => {
                    const response = await fetch(`${server.base}${path}`, { headers: auth, ...init });
                    return { status: response.status, body: await response.json() };
                });
            } finally {
                await server.stop();
            }
        };

        const fromPython = await withServer("python", async (call) => {
            const paired = await call("/api/sync/pair", { method: "POST", body: JSON.stringify({ authHash: sha256(token) }) });
            await call("/api/sync/push", { method: "POST", body: JSON.stringify({ deviceId: "celular", changes: [envelope("a", "2026-12-01T10:00:00.000Z"), envelope("b", "2026-12-01T10:00:01.000Z")] }) });
            await call("/api/sync/push", { method: "POST", body: JSON.stringify({ changes: [envelope("a", "2026-12-01T11:00:00.000Z", true)] }) });
            return { storeId: paired.body.storeId, status: await call("/api/sync/status"), pull: await call("/api/sync/pull") };
        });

        const fromNative = await withServer("native", async (call) => {
            const status = await call("/api/sync/status");
            const pull = await call("/api/sync/pull");
            const again = await call("/api/sync/pair", { method: "POST", body: JSON.stringify({ authHash: sha256(token) }) });
            const older = await call("/api/sync/push", { method: "POST", body: JSON.stringify({ changes: [envelope("b", "2026-12-01T09:00:00.000Z")] }) });
            await call("/api/sync/push", { method: "POST", body: JSON.stringify({ changes: [envelope("c", "2026-12-01T12:00:00.000Z")] }) });
            return { status, pull, again, older, after: await call("/api/sync/pull?since=3") };
        });
        expect(fromNative.status).toEqual(fromPython.status);
        expect(fromNative.pull).toEqual(fromPython.pull);
        expect(fromNative.again.body.storeId).toBe(fromPython.storeId);
        expect(fromNative.older.body.rejected[0].payload).toBe(envelope("b", "").payload);

        const back = await withServer("python", async (call) => ({ status: await call("/api/sync/status"), pull: await call("/api/sync/pull?since=3") }));
        expect(back.status.body).toEqual({ paired: true, storeId: fromPython.storeId, cursor: 4 });
        expect(back.pull).toEqual(fromNative.after);
        expect(back.pull.body.changes.map((change) => change.id)).toEqual(["c"]);
    }, 90_000);
});
