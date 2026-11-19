// @vitest-environment node
// =============================================================
//  Ponta a ponta, sem nenhuma configuração.
//
//  Servidor real (server/main.py), o controlador real do desktop
//  (conexão automática + aprovação) e o código real do celular
//  (descoberta, entrada automática com X25519 e o motor de sync).
//  Ninguém digita código nem lê QR.
// =============================================================

import { mkdtempSync, rmSync } from "node:fs";
import { createHash, randomBytes } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import { createDataStore } from "../src/data/dataStore";
import { createMemoryPersistence } from "../src/data/persistence";
import { createSyncClient } from "../src/data/syncClient";
import { createSyncController } from "../src/data/syncController";
import { authHashFor, deriveAuthToken, generateSyncKeyHex } from "../src/data/syncCrypto";
import { loadMobileKit, mobilePath, sharedClock } from "./support/mobileKit";
import { freePort, python, startServer } from "./support/realServer";
import { plainVaultCipher } from "./support/syncKit";

function memoryKeyStorage() {
    let saved = null;
    return { get saved() { return saved; }, load: async () => saved, save: async (_v, hex) => { saved = hex; }, clear: async () => { saved = null; } };
}

function memoryPreferences() {
    const values = {};
    return { get: (name, fallback) => (name in values ? values[name] : fallback), set: (name, value) => { values[name] = value; } };
}

async function until(check, timeout = 20_000) {
    const deadline = Date.now() + timeout;
    while (Date.now() < deadline) {
        if (await check()) return;
        await new Promise((resolve) => setTimeout(resolve, 50));
    }
    throw new Error("condição não atingida a tempo");
}

describe.runIf(Boolean(python && mobilePath))("servidor real: conexão automática, sem código nem QR", () => {
    let kit;
    const cleanups = [];

    beforeAll(async () => {
        kit = await loadMobileKit();
    }, 60_000);

    afterEach(async () => {
        while (cleanups.length) await cleanups.pop()();
    });

    async function freshServer() {
        const dataDir = mkdtempSync(join(tmpdir(), "reminder-autopair-"));
        const server = await startServer(dataDir, await freePort());
        cleanups.push(async () => { await server.stop(); rmSync(dataDir, { recursive: true, force: true }); });
        return server;
    }

    function openDesktop(server, clock) {
        const store = createDataStore({ persistence: createMemoryPersistence(), vaultCipher: plainVaultCipher, clock });
        const keyStorage = memoryKeyStorage();
        const controller = createSyncController({
            store,
            vaultKey: {},
            clientFactory: ({ token } = {}) => createSyncClient({ token, fetchImpl: (url, init) => fetch(`${server.base}${url}`, init) }),
            keyStorage,
            preferences: memoryPreferences(),
            pollMs: 150,
            retryMs: 100,
            joinPollMs: 100,
            joinTimeoutMs: 1_500,
        });
        cleanups.push(async () => controller.stop());
        return { store, controller, keyStorage };
    }

    /** O celular: acha o desktop entre endereços prováveis, pede a chave e abre o motor real com ela. */
    async function phoneJoins(server, name, now) {
        const url = await kit.findDesktop({ candidates: ["http://127.0.0.1:9", server.base] });
        expect(url).toBe(server.base);
        const keyHex = await kit.requestSyncKey(url, {
            deviceId: name,
            deviceName: `Celular ${name}`,
            random: (length) => new Uint8Array(randomBytes(length)),
            sha256Hex: async (text) => createHash("sha256").update(text).digest("hex"),
            cipherFor: (hex) => kit.createWebCryptoCipher(hex),
            pollMs: 100,
            timeoutMs: 15_000,
        });
        expect(keyHex).toMatch(/^[0-9a-f]{64}$/);
        return openPhone(server, name, now, keyHex);
    }

    async function openPhone(server, name, now, keyHex) {
        const phone = await kit.openDevice(name, null, {
            start: "2026-11-18T12:00:00.000Z",
            now,
            keyHex,
            batchSize: 200,
            pageSize: 500,
            client: kit.createHttpSyncClient({ baseUrl: server.base, token: await deriveAuthToken(keyHex) }),
        });
        return { ...phone, keyHex };
    }

    it("abrir os dois apps basta: o desktop se pareia sozinho e o celular entra sozinho", async () => {
        const server = await freshServer();
        const clock = sharedClock("2026-11-18T12:00:00.000Z");
        const desk = openDesktop(server, clock.ms());
        desk.store.write("task", "do-desktop", { title: "Criada no desktop", projectId: "inbox", status: "todo", priority: "high" });

        await desk.controller.start();
        await desk.controller.settled();
        await until(() => desk.controller.getStatus().lastSyncAt);

        const phone = await phoneJoins(server, "pixel", clock.iso());
        expect(phone.keyHex).toBe(desk.keyStorage.saved);
        expect(desk.controller.getJoinState().lastJoined).toMatchObject({ name: "Celular pixel" });

        await phone.tasks.create({ title: "Criada no celular" });
        await phone.engine.sync();
        expect((await phone.tasks.get("do-desktop")).title).toBe("Criada no desktop");
        await until(() => desk.store.list("task").some((task) => task.title === "Criada no celular"));
    }, 60_000);

    it("servidor com uma chave órfã: o desktop assume e o celular com a chave velha reentra sem perder dados", async () => {
        const server = await freshServer();
        const orphanKey = generateSyncKeyHex();
        await createSyncClient({ fetchImpl: (url, init) => fetch(`${server.base}${url}`, init) }).pair(await authHashFor(orphanKey));
        const clock = sharedClock("2026-11-18T13:00:00.000Z");

        // Um celular que sincronizava com a chave antiga e criou algo offline.
        const stale = await openPhone(server, "antigo", clock.iso(), orphanKey);
        await stale.notes.create({ title: "Nota do celular antigo" });
        await stale.engine.sync();

        const desk = openDesktop(server, clock.ms());
        await desk.controller.start();
        await desk.controller.settled();
        await until(() => desk.controller.getStatus().lastSyncAt);
        expect(desk.keyStorage.saved).not.toBe(orphanKey);

        // A chave velha não vale mais: o celular pede a nova e reenvia o que tem.
        await expect(stale.engine.sync()).rejects.toMatchObject({ kind: "unauthorized" });
        const rejoined = await phoneJoins(server, "antigo-2", clock.iso());
        expect(rejoined.keyHex).toBe(desk.keyStorage.saved);
        // Mesmo banco local do celular antigo, agora com a chave nova (o que o serviço faz sozinho ao receber 401).
        const resumed = await kit.openDevice("antigo", null, {
            start: "2026-11-18T13:00:00.000Z",
            now: clock.iso(),
            keyHex: rejoined.keyHex,
            client: kit.createHttpSyncClient({ baseUrl: server.base, token: await deriveAuthToken(rejoined.keyHex) }),
        });
        for (const note of await stale.notes.list()) await resumed.notes.create({ title: note.title });
        await resumed.engine.sync();
        await until(() => desk.store.list("note").some((note) => note.title === "Nota do celular antigo"));
    }, 60_000);

    it("dois apps desktop no mesmo PC: o segundo recebe a chave do primeiro, sem redefinir", async () => {
        const server = await freshServer();
        const clock = sharedClock("2026-11-18T14:00:00.000Z");
        const first = openDesktop(server, clock.ms());
        await first.controller.start();
        await first.controller.settled();
        await until(() => first.controller.getStatus().lastSyncAt);
        first.store.write("note", "n1", { title: "Do primeiro", content: "", color: "gray", completed: false, parentId: null, position: 1 });

        const second = openDesktop(server, clock.ms());
        await second.controller.start();
        await second.controller.settled();
        expect(second.keyStorage.saved).toBe(first.keyStorage.saved);
        await until(() => second.store.get("note", "n1")?.title === "Do primeiro");
    }, 60_000);
});
