// @vitest-environment node
// =============================================================
//  Contrato HTTP: servidor nativo (Rust) = servidor Python.
//
//  O servidor Python (server/main.py) é a referência. Cada
//  requisição desta suíte vai aos DOIS servidores, um depois do
//  outro, e as respostas têm de ser iguais: status, corpo (JSON
//  comparado por valor) e os headers que os clientes usam (CORS,
//  Allow, Location, Retry-After, Content-Type). IDs aleatórios
//  (storeId, requestId) viram apelidos na ordem em que aparecem.
//
//  O Gemini é trocado por um servidor falso (REMINDER_GEMINI_URL),
//  para comparar também o que cada servidor repassa ao Google.
//  A rede local (lan_guard) não dá para simular por HTTP numa
//  máquina só: está coberta em native/reminder-server/tests.
//
//  Precisa de server/.venv e do binário em native/reminder-server
//  (cargo build) ou de REMINDER_SERVER_BIN.
// =============================================================

import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { freePort, nativeServerBin, python, startServer } from "./support/realServer";

const nativeBin = process.env.REMINDER_SERVER_BIN || nativeServerBin;

const sha256 = (text) => createHash("sha256").update(text).digest("hex");
const KEY_HEX = "11".repeat(32);
const TOKEN = sha256(`reminder-sync-auth|${KEY_HEX}`);
const AUTH_HASH = sha256(TOKEN);
const OTHER_HASH = sha256("outra-chave");
const AUTH = { Authorization: `Bearer ${TOKEN}` };
const PHONE_KEY = Buffer.from(Array.from({ length: 32 }, (_, i) => i)).toString("base64");
const DESKTOP_KEY = Buffer.from(Array.from({ length: 32 }, (_, i) => i + 32)).toString("base64");
const T1 = "2026-10-11T12:00:00.000Z";
const T2 = "2026-10-11T12:00:05.000Z";
const T3 = "2026-10-11T12:00:09.000Z";
const ORIGIN = "http://localhost:5173";

const envelope = (overrides = {}) => ({
    entity: "task",
    id: "t1",
    updatedAt: T1,
    deleted: false,
    payload: "v1.aXY=.Y3Q=",
    ...overrides,
});

const COMPARED_HEADERS = [
    "content-type",
    "access-control-allow-origin",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "access-control-max-age",
    "vary",
    "location",
];

/** Gemini falso: guarda o que recebeu e responde conforme `mode`. */
function fakeGemini() {
    const received = [];
    let mode = "ok";
    const server = createServer((request, response) => {
        let body = "";
        request.on("data", (chunk) => { body += chunk; });
        request.on("end", () => {
            received.push({ path: request.url, key: request.headers["x-goog-api-key"], body: JSON.parse(body || "null") });
            if (mode === "ok") {
                response.writeHead(200, { "content-type": "application/json" });
                response.end(JSON.stringify({ candidates: [{ content: { parts: [{ text: "{\"title\":\"x\"}" }] } }], score: 0.25 }));
            } else if (mode === "quota") {
                response.writeHead(429, { "content-type": "application/json" });
                response.end("{\n  \"error\": {\"code\": 429, \"message\": \"Resource exhausted ção\"}\n}\n");
            } else {
                response.writeHead(200, { "content-type": "application/json" });
                response.end("isto não é JSON");
            }
        });
    });
    return {
        received,
        setMode: (next) => { mode = next; },
        listen: (port) => new Promise((done) => server.listen(port, "127.0.0.1", done)),
        close: () => new Promise((done) => server.close(done)),
    };
}

describe.runIf(Boolean(python && nativeBin))("contrato HTTP: servidor nativo = servidor Python", () => {
    const dirs = [];
    let gemini;
    let reference;
    let native;
    const sides = { python: { aliases: new Map(), vars: {} }, native: { aliases: new Map(), vars: {} } };

    beforeAll(async () => {
        gemini = fakeGemini();
        const geminiPort = await freePort();
        await gemini.listen(geminiPort);
        const env = { GEMINI_API_KEY: "", REMINDER_GEMINI_URL: `http://127.0.0.1:${geminiPort}/v1beta/models/x:generateContent` };
        const start = async (kind) => {
            const dir = mkdtempSync(join(tmpdir(), `reminder-contract-${kind}-`));
            dirs.push(dir);
            return startServer(dir, await freePort(), { kind, env });
        };
        [reference, native] = await Promise.all([start("python"), start("native")]);
        // Cada servidor escuta numa porta: ela aparece no Location e no /hosts.
        sides.python.port = Number(new URL(reference.base).port);
        sides.native.port = Number(new URL(native.base).port);
    }, 90_000);

    afterAll(async () => {
        await Promise.all([reference?.stop(), native?.stop()]);
        await gemini?.close();
        for (const dir of dirs) rmSync(dir, { recursive: true, force: true });
    });

    /** Troca valores aleatórios pelo apelido (na ordem em que surgem) e tira o que varia de servidor a servidor. */
    function normalize(side, value, key = "") {
        if (Array.isArray(value)) return value.map((item) => normalize(side, item));
        if (value && typeof value === "object") {
            const result = {};
            for (const [name, inner] of Object.entries(value)) result[name] = normalize(side, inner, name);
            if (result.type === "json_invalid") {
                result.loc = result.loc.slice(0, 1);
                delete result.ctx;
            }
            return result;
        }
        if (key === "createdAt" && typeof value === "number") return "<monotonic>";
        if (key === "port" && value === sides[side].port) return "<porta>";
        if (typeof value === "string") {
            let text = value.replace(/Tente novamente em \d+s\./, "Tente novamente em Ns.");
            text = text.split(`:${sides[side].port}/`).join(":<porta>/");
            text = text.replace(/[0-9a-f]{32}/g, (id) => {
                if (!sides[side].aliases.has(id)) sides[side].aliases.set(id, `<id${sides[side].aliases.size + 1}>`);
                return sides[side].aliases.get(id);
            });
            return text;
        }
        return value;
    }

    async function send(server, side, request) {
        const { method = "GET", path, headers = {}, json, raw } = typeof request === "function" ? request(sides[side].vars) : request;
        const init = { method, headers: { ...headers }, redirect: "manual" };
        if (json !== undefined) {
            init.body = JSON.stringify(json);
            init.headers["content-type"] ??= "application/json";
        } else if (raw !== undefined) {
            init.body = raw;
        }
        const response = await fetch(`${server.base}${path}`, init);
        const text = await response.text();
        const contentType = response.headers.get("content-type") ?? "";
        let body = text;
        if (contentType.includes("json") && text) body = JSON.parse(text);
        const headers_ = {};
        for (const name of COMPARED_HEADERS) {
            const value = response.headers.get(name);
            if (value !== null) headers_[name] = normalize(side, value);
        }
        const allow = response.headers.get("allow");
        if (allow) headers_.allow = allow.split(",").map((m) => m.trim()).sort().join(", ");
        if (response.headers.get("retry-after")) headers_["retry-after"] = "<presente>";
        return { raw: body, view: { status: response.status, headers: headers_, body: normalize(side, body) } };
    }

    /** Manda a mesma requisição aos dois servidores e exige respostas iguais. */
    async function both(request, { save } = {}) {
        const fromPython = await send(reference, "python", request);
        const fromNative = await send(native, "native", request);
        expect(fromNative.view, typeof request === "function" ? "requisição dinâmica" : `${request.method ?? "GET"} ${request.path}`)
            .toEqual(fromPython.view);
        if (save) {
            save(sides.python.vars, fromPython.raw);
            save(sides.native.vars, fromNative.raw);
        }
        return fromPython.view;
    }

    it("health check e documentação", async () => {
        const health = await both({ path: "/" });
        expect(health.body).toMatchObject({ service: "Reminder Local Server", syncProtocol: 1, api_key_loaded: false });
        for (const path of ["/openapi.json", "/docs", "/redoc", "/docs/oauth2-redirect"]) {
            expect((await both({ path })).status).toBe(200);
        }
        await both({ method: "HEAD", path: "/docs" });
        await both({ method: "POST", path: "/docs" });
    });

    it("404, 405, barra final e HEAD", async () => {
        await both({ path: "/nao-existe" });
        await both({ method: "DELETE", path: "/api/sync/status" });
        await both({ method: "HEAD", path: "/" });
        await both({ path: "/api/sync/status/", headers: AUTH });
        await both({ path: "/api/sync/pull/?since=1", headers: AUTH });
        await both({ method: "POST", path: "/api/sync/unpair/" });
        await both({ path: "/api/sync/join-requests/x" });
        await both({ path: "/api/sync/join/" });
    });

    it("pareamento, status e desparear", async () => {
        await both({ path: "/api/sync/status", headers: AUTH });
        await both({ path: "/api/sync/pull?since=abc", headers: AUTH });
        await both({ method: "POST", path: "/api/sync/pair", json: {} });
        await both({ method: "POST", path: "/api/sync/pair", json: { authHash: "XYZ" } });
        await both({ method: "POST", path: "/api/sync/pair", raw: "{ruim", headers: { "content-type": "application/json" } });
        await both({ method: "POST", path: "/api/sync/pair", json: { authHash: AUTH_HASH } });
        await both({ method: "POST", path: "/api/sync/pair", json: { authHash: AUTH_HASH, reset: "no" } });
        await both({ method: "POST", path: "/api/sync/pair", json: { authHash: OTHER_HASH } });
        await both({ path: "/api/sync/status", headers: AUTH });
        await both({ path: "/api/sync/status", headers: { Authorization: "Bearer errado" } });
        await both({ path: "/api/sync/status", headers: { Authorization: `bearer   ${TOKEN}  ` } });
        await both({ path: "/api/sync/status", headers: { Authorization: `Bearer\t${TOKEN}` } });
        await both({ path: "/api/sync/status" });
        await both({ method: "POST", path: "/api/sync/unpair" });
        await both({ path: "/api/sync/status", headers: AUTH });
        await both({ method: "POST", path: "/api/sync/pair", json: { authHash: AUTH_HASH, reset: true } });
    });

    it("push e pull: ordem global, conflito, reenvio, lápide e paginação", async () => {
        await both({ method: "POST", path: "/api/sync/pair", json: { authHash: AUTH_HASH, reset: true } });
        await both({ method: "POST", path: "/api/sync/push", headers: AUTH, json: { deviceId: "d1", changes: [envelope({ id: "a" }), envelope({ id: "b", entity: "project" })] } });
        await both({ path: "/api/sync/pull", headers: AUTH });
        await both({ path: "/api/sync/pull?since=2", headers: AUTH });
        await both({ method: "POST", path: "/api/sync/push", headers: AUTH, json: { changes: [envelope({ id: "c", updatedAt: T2, payload: "v1.bm92bw==.YQ==" })] } });
        await both({ method: "POST", path: "/api/sync/push", headers: AUTH, json: { changes: [envelope({ id: "c", updatedAt: T1, payload: "v1.dmVsaG8=.YQ==" })] } });
        await both({ method: "POST", path: "/api/sync/push", headers: AUTH, json: { changes: [envelope({ id: "c", updatedAt: T2, payload: "v1.bm92bw==.YQ==" })] } });
        await both({ method: "POST", path: "/api/sync/push", headers: AUTH, json: { changes: [envelope({ id: "c", updatedAt: T3, deleted: true, payload: "v1.Mw==.Mw==" })] } });
        await both({ method: "POST", path: "/api/sync/push", headers: AUTH, json: { changes: Array.from({ length: 5 }, (_, i) => envelope({ id: `p${i}` })) } });
        for (const query of ["since=0&limit=2", "since=2&limit=2", "since=4&limit=3", "since=0&limit=1000", "since=99", "since=3&since=1"]) {
            await both({ path: `/api/sync/pull?${query}`, headers: AUTH });
        }
        await both({ path: "/api/sync/status", headers: AUTH });
    });

    it("validação no formato do Pydantic", async () => {
        await both({ method: "POST", path: "/api/sync/pair", json: { authHash: AUTH_HASH, reset: true } });
        const push = (json, headers = AUTH) => both({ method: "POST", path: "/api/sync/push", headers, json });
        for (const change of [
            envelope({ entity: "unknown" }),
            envelope({ entity: "Task" }),
            envelope({ entity: 5 }),
            envelope({ updatedAt: "2026-10-11 12:00" }),
            envelope({ updatedAt: "2026-10-11T12:00:00Z" }),
            envelope({ updatedAt: `${T1}\n` }),
            envelope({ updatedAt: "٢٠٢٦-10-11T12:00:00.000Z", id: "unicode" }),
            envelope({ updatedAt: 5 }),
            envelope({ id: "" }),
            envelope({ id: "x".repeat(200) }),
            envelope({ id: "x".repeat(201) }),
            envelope({ id: "é".repeat(200) }),
            envelope({ id: 1 }),
            envelope({ id: null }),
            envelope({ payload: "" }),
            envelope({ entity: 5, id: null, updatedAt: "x", deleted: "maybe", payload: null }),
            { id: "faltando" },
        ]) {
            await push({ changes: [change] });
        }
        for (const deleted of [true, 1, 0, "true", "yes", "on", "f", "0", "TRUE", "Yes", " true ", "N", "off", "1.0", "", 1.0, 2, 2.0, 1.5, 0.5, -0.0, null, [], {}, "maybe", "１"]) {
            await push({ changes: [envelope({ id: `d-${JSON.stringify(deleted)}`, deleted })] });
        }
        await push({ deviceId: 5, changes: [] });
        await push({ deviceId: null, changes: [envelope({ deleted: null })] });
        await push({ deviceId: "x".repeat(101), changes: [1, "a"] });
        await push({ deviceId: "x" });
        await push({ changes: {} });
        await push([]);
        await push("texto");
        await push({ changes: Array.from({ length: 501 }, (_, i) => envelope({ id: `t${i}` })) });
        await push({ changes: [1, ...Array.from({ length: 500 }, (_, i) => envelope({ id: `t${i}` }))] });
        await push({ changes: 5 }, { Authorization: "Bearer x" });
        const raw = (body, contentType) =>
            both({ method: "POST", path: "/api/sync/push", headers: { ...AUTH, ...(contentType ? { "content-type": contentType } : {}) }, raw: body });
        await raw("{ruim", "application/json");
        await raw("{\"changes\": [}", "application/json");
        await raw("", "application/json");
        await raw("{\"changes\":[]}", "text/plain");
        await raw("{\"changes\":[]}", undefined);
        await raw("{\"changes\":[]}", "application/vnd.api+json");
        await raw("{\"changes\":[]}", "application/json; charset=latin-1");
        await raw("\"str\"", "application/json");
        await both({ method: "POST", path: "/api/sync/push", raw: "{ruim", headers: { "content-type": "application/json" } });

        const pull = (query) => both({ path: `/api/sync/pull?${query}`, headers: AUTH });
        for (const since of ["5", " 5", "5.0", "5.00", "+5", "-1", "1e2", "abc", "5.5", "0x10", "1_0", "1__0", "_1", "1_", "5.", ".5", "", "١٢", "05", "%095%0A", "-0.0", "1_0.0", "5%C2%A0"]) {
            await pull(`since=${since}`);
        }
        for (const limit of ["0", "1", "1000", "1001", "25.5", "nan", "inf", "-0", "1e1", "2.0"]) {
            await pull(`limit=${limit}`);
        }
        await pull("since=-1&limit=0");
        const changes = (query) => both({ path: `/api/sync/changes?since=0&store_id=x&${query}`, headers: AUTH });
        for (const timeout of ["0", "25.0001", "nan", "inf", "-inf", "-0.0", "1e-3", "abc", "0x1", "1,5", "Infinity", ".0", "0_0"]) {
            await changes(`timeout=${timeout}`);
        }
        await changes("timeout=0&since=-5");
    });

    it("entrada automática: pedir, listar, aprovar, recusar e expirar", async () => {
        await both({ method: "POST", path: "/api/sync/pair", json: { authHash: AUTH_HASH, reset: true } });
        await both({ method: "POST", path: "/api/sync/join", json: { deviceId: "x", publicKey: "curta" } });
        await both({ method: "POST", path: "/api/sync/join", json: { deviceId: "", publicKey: "x" } });
        await both({ method: "POST", path: "/api/sync/join", json: { deviceId: "x", deviceName: null, publicKey: PHONE_KEY } });
        await both({ path: "/api/sync/join/nao-e-um-id" });
        await both({ path: `/api/sync/join/${"a".repeat(32)}` });
        await both({ method: "POST", path: "/api/sync/join", json: { deviceId: "phone-1", deviceName: "  Pixel  7 ", publicKey: PHONE_KEY } }, { save: (vars, body) => { vars.first = body.requestId; } });
        await both((vars) => ({ path: `/api/sync/join/${vars.first}` }));
        await both({ path: "/api/sync/join-requests" });
        await both({ method: "POST", path: "/api/sync/join", json: { deviceId: "phone-1", deviceName: "   ", publicKey: PHONE_KEY } }, { save: (vars, body) => { vars.second = body.requestId; } });
        await both((vars) => ({ path: `/api/sync/join/${vars.first}` }));
        await both({ path: "/api/sync/join-requests" });
        await both({ method: "POST", path: "/api/sync/join-requests/zz/approve", json: { desktopPublicKey: "x" } });
        await both({ method: "POST", path: `/api/sync/join-requests/${"a".repeat(32)}/approve`, json: { desktopPublicKey: DESKTOP_KEY, sealed: "x".repeat(2001) } });
        await both({ method: "POST", path: `/api/sync/join-requests/${"a".repeat(32)}/approve`, json: { desktopPublicKey: DESKTOP_KEY, sealed: "s" } });
        await both({ method: "POST", path: `/api/sync/join-requests/${"a".repeat(32)}/deny` });
        await both({ method: "POST", path: "/api/sync/join-requests/zz/deny" });
        await both((vars) => ({ method: "POST", path: `/api/sync/join-requests/${vars.second}/approve`, json: { desktopPublicKey: DESKTOP_KEY, sealed: "v1.AAAAAAAAAAAAAAAA.c2VsYWRv" } }));
        await both({ path: "/api/sync/join-requests" });
        await both((vars) => ({ path: `/api/sync/join/${vars.second}` }));
        await both((vars) => ({ path: `/api/sync/join/${vars.second}` }));
        await both({ method: "POST", path: "/api/sync/join", json: { deviceId: "phone-2", publicKey: PHONE_KEY } }, { save: (vars, body) => { vars.third = body.requestId; } });
        await both((vars) => ({ method: "POST", path: `/api/sync/join-requests/${vars.third}/deny` }));
        await both((vars) => ({ path: `/api/sync/join/${vars.third}` }));
        await both({ method: "POST", path: "/api/sync/join", json: { deviceId: "phone-3", publicKey: PHONE_KEY } }, { save: (vars, body) => { vars.fourth = body.requestId; } });
        await both({ method: "POST", path: "/api/sync/unpair" });
        await both((vars) => ({ path: `/api/sync/join/${vars.fourth}` }));
        // Limite de 12 pedidos por minuto por IP (os dois servidores contam do mesmo jeito).
        for (let index = 0; index < 10; index += 1) {
            await both({ method: "POST", path: "/api/sync/join", json: { deviceId: `extra-${index}`, publicKey: PHONE_KEY } });
        }
    });

    it("CORS: preflight, origem permitida e recusada", async () => {
        await both({ method: "OPTIONS", path: "/api/gemini", headers: { Origin: ORIGIN, "Access-Control-Request-Method": "POST", "Access-Control-Request-Headers": "content-type, x-gemini-key" } });
        await both({ method: "OPTIONS", path: "/api/gemini", headers: { Origin: "http://evil", "Access-Control-Request-Method": "PUT", "Access-Control-Request-Headers": "x-foo" } });
        await both({ method: "OPTIONS", path: "/api/sync/status", headers: { Origin: ORIGIN, "Access-Control-Request-Method": "GET", "Access-Control-Request-Headers": "authorization," } });
        await both({ method: "OPTIONS", path: "/api/sync/status", headers: { Origin: ORIGIN } });
        await both({ path: "/", headers: { Origin: ORIGIN } });
        await both({ path: "/", headers: { Origin: "http://tauri.localhost" } });
        await both({ path: "/", headers: { Origin: "http://evil" } });
        await both({ path: "/nao", headers: { Origin: ORIGIN } });
        await both({ path: "/api/sync/status", headers: { Origin: ORIGIN } });
    });

    it("hosts: só desta máquina, porta do Host", async () => {
        await both({ path: "/api/sync/hosts" });
    });

    it("Gemini: validação, chave, repasse, erro do Google e limite", async () => {
        const call = (json, headers = {}) => both({ method: "POST", path: "/api/gemini", json, headers });
        await call({});
        await call({ contents: "x", generationConfig: { responseMimeType: "x" } });
        await call({ contents: [], generationConfig: 5 });
        await call({ contents: [], generationConfig: { responseMimeType: 5, responseSchema: 1 } });
        await call({ contents: [], generationConfig: { responseMimeType: "application/json", responseSchema: null } });
        await call({ contents: [], generationConfig: { responseMimeType: "x", responseSchema: null } }, { "X-Gemini-Key": "" });

        const request = { contents: [{ parts: [{ text: "Comprar pão às 10h" }] }], generationConfig: { responseMimeType: "application/json", responseSchema: { type: "OBJECT" }, extra: 1 }, extra: true };
        gemini.received.length = 0;
        gemini.setMode("ok");
        await call(request, { "X-Gemini-Key": "chave-do-cofre" });
        gemini.setMode("quota");
        await call(request, { "X-Gemini-Key": "chave-do-cofre" });
        gemini.setMode("lixo");
        await call(request, { "X-Gemini-Key": "chave-do-cofre" });
        // Python e nativo, alternados: o que cada um mandou ao Google é igual.
        expect(gemini.received).toHaveLength(6);
        for (let index = 0; index < 6; index += 2) expect(gemini.received[index + 1]).toEqual(gemini.received[index]);
        expect(gemini.received[0]).toEqual({
            path: "/v1beta/models/x:generateContent",
            key: "chave-do-cofre",
            body: { contents: request.contents, generationConfig: { responseMimeType: "application/json", responseSchema: { type: "OBJECT" } } },
        });
        gemini.setMode("ok");
        // 20 por minuto por IP: as três acima mais 17 passam; a seguinte recebe 429.
        for (let index = 0; index < 18; index += 1) await call(request, { "X-Gemini-Key": "k" });
    }, 60_000);

    it("Whisper: validação feita pelo ajudante, igual à do servidor Python", async () => {
        await both({ method: "POST", path: "/api/whisper" });
        const form = (blob, name) => () => {
            const data = new FormData();
            data.append("file", blob, name);
            return { method: "POST", path: "/api/whisper", raw: data };
        };
        await both(form(new Blob([new Uint8Array(10)], { type: "image/png" }), "foto.png"));
        await both(form(new Blob([], { type: "audio/webm" }), "vazio.webm"));
        await both(form(new Blob([new Uint8Array(10 * 1024 * 1024 + 1)], { type: "audio/webm" }), "grande.webm"));
    }, 120_000);

    it("long poll de /changes: responde na hora quando a push grava", async () => {
        await both({ method: "POST", path: "/api/sync/pair", json: { authHash: AUTH_HASH, reset: true } }, { save: (vars, body) => { vars.storeId = body.storeId; } });
        await both({ method: "POST", path: "/api/sync/push", headers: AUTH, json: { changes: [envelope({ id: "lp" })] } });
        const status = await both({ path: "/api/sync/status", headers: AUTH });
        expect(status.status).toBe(200);
        for (const [server, side] of [[reference, "python"], [native, "native"]]) {
            const { storeId } = sides[side].vars;
            const { cursor } = await (await fetch(`${server.base}/api/sync/status`, { headers: AUTH })).json();
            const started = Date.now();
            const waiting = fetch(`${server.base}/api/sync/changes?since=${cursor}&store_id=${storeId}&timeout=10`, { headers: AUTH }).then((r) => r.json());
            await new Promise((done) => setTimeout(done, 400));
            await fetch(`${server.base}/api/sync/push`, { method: "POST", headers: { ...AUTH, "content-type": "application/json" }, body: JSON.stringify({ changes: [envelope({ id: `lp-${side}` })] }) });
            const event = await waiting;
            expect(event).toEqual({ storeId, cursor: cursor + 1 });
            expect(Date.now() - started).toBeLessThan(3_000);
        }
        // Sem mudança, espera o timeout e devolve o mesmo cursor.
        await both((vars) => ({ path: `/api/sync/changes?since=0&store_id=${vars.storeId}&timeout=0.3`, headers: AUTH }));
    }, 30_000);
});
