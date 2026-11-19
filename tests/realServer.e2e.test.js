// @vitest-environment node
// =============================================================
//  Ponta a ponta com o servidor de verdade.
//
//  Sobe o FastAPI deste repositório (server/main.py) numa porta livre,
//  com um diretório de dados temporário, e sincroniza por HTTP o
//  motor do desktop com o motor do mobile (reminderMobile), cada um
//  com o seu cliente HTTP real. Pega o que o servidor em memória dos
//  outros testes não pega: o contrato de routers/sync.py (412/401,
//  validação, paginação com hasMore, recusa do mais antigo, troca de
//  banco, long poll de /changes) e a persistência do sync.db.
//
//  Precisa do venv do backend (server/.venv) e do reminderMobile ao
//  lado; sem eles, o teste fica de fora.
// =============================================================

import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { createDataStore } from "../src/data/dataStore";
import { createMemoryPersistence } from "../src/data/persistence";
import { createSyncClient } from "../src/data/syncClient";
import { authHashFor, createSyncCipher, deriveAuthToken, generateSyncKeyHex } from "../src/data/syncCrypto";
import { createSyncEngine } from "../src/data/syncEngine";
import { loadMobileKit, mobilePath, sharedClock } from "./support/mobileKit";
import { freePort, python, startServer } from "./support/realServer";
import { plainVaultCipher } from "./support/syncKit";

const START = "2026-11-18T12:00:00.000Z";

describe.runIf(Boolean(python && mobilePath))("servidor real: desktop ↔ mobile por HTTP", () => {
    let kit;
    let dataDir;
    let port;
    let server;
    let keyHex;
    let token;

    const fetchFrom = (base) => (url, init) => fetch(`${base}${url}`, init);

    beforeAll(async () => {
        kit = await loadMobileKit();
        dataDir = mkdtempSync(join(tmpdir(), "reminder-e2e-"));
        port = await freePort();
        server = await startServer(dataDir, port);
        keyHex = generateSyncKeyHex();
        token = await deriveAuthToken(keyHex);
    }, 60_000);

    afterAll(async () => {
        await server?.stop();
        if (dataDir) rmSync(dataDir, { recursive: true, force: true });
    });

    async function openDesktop(clock) {
        const store = createDataStore({ persistence: createMemoryPersistence(), vaultCipher: plainVaultCipher, clock });
        const engine = createSyncEngine({
            store,
            client: createSyncClient({ token, fetchImpl: fetchFrom(server.base) }),
            cipher: await createSyncCipher(keyHex),
            deviceId: "desktop-e2e",
        });
        return { store, engine };
    }

    /** Cada teste usa um nome de aparelho próprio: os ids de teste são `<nome>-<n>`. */
    function openPhone(now, name) {
        return kit.openDevice(name, null, {
            start: START,
            now,
            keyHex,
            batchSize: 200,
            pageSize: 500,
            client: kit.createHttpSyncClient({ baseUrl: server.base, token }),
        });
    }

    it("contrato: 412 sem pareamento, 401 com outra chave, 409 ao parear com outra chave", async () => {
        const unpaired = await fetch(`${server.base}/api/sync/status`, { headers: { Authorization: `Bearer ${token}` } });
        expect(unpaired.status).toBe(412);

        const desktopClient = createSyncClient({ token, fetchImpl: fetchFrom(server.base) });
        const { storeId } = await desktopClient.pair(await authHashFor(keyHex));
        expect(storeId).toMatch(/^[0-9a-f]{32}$/);
        expect(await desktopClient.status()).toMatchObject({ paired: true, storeId, cursor: 0 });

        const strangerKey = generateSyncKeyHex();
        const stranger = createSyncClient({ token: await deriveAuthToken(strangerKey), fetchImpl: fetchFrom(server.base) });
        await expect(stranger.pull(0, 10)).rejects.toMatchObject({ kind: "unauthorized" });
        await expect(stranger.pair(await authHashFor(strangerKey))).rejects.toMatchObject({ kind: "conflict" });

        // Envelope fora do formato (updatedAt sem milissegundos) é recusado pela validação.
        const invalid = await fetch(`${server.base}/api/sync/push`, {
            method: "POST",
            headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
            body: JSON.stringify({ deviceId: "x", changes: [{ entity: "task", id: "t", updatedAt: "2026-11-18T12:00:00Z", deleted: false, payload: "v1.a.b" }] }),
        });
        expect(invalid.status).toBe(422);
    });

    it("volume: 1.200 registros do desktop e 300 do celular, com paginação nos dois sentidos", async () => {
        const clock = sharedClock(START);
        const desk = await openDesktop(clock.ms());
        const phone = await openPhone(clock.iso(), "android-volume");

        desk.store.batch(() => {
            for (let index = 0; index < 1200; index += 1) {
                desk.store.write("task", `bulk-${index}`, { title: `Desktop ${index}`, projectId: "inbox", status: "todo", priority: "low" });
            }
        });
        for (let index = 0; index < 300; index += 1) await phone.tasks.create({ title: `Celular ${index}` });

        await desk.engine.sync();
        await phone.engine.sync();
        await desk.engine.sync();

        expect(await phone.tasks.list()).toHaveLength(1500);
        expect(desk.store.list("task")).toHaveLength(1500);
        expect(desk.store.dirtyEntries()).toHaveLength(0);
        expect(await phone.db.getAllAsync("SELECT id FROM sync_queue", [])).toHaveLength(0);
    }, 120_000);

    it("conflito, lápide e reabertura do servidor (sync.db persiste)", async () => {
        const clock = sharedClock("2026-11-18T13:00:00.000Z");
        const desk = await openDesktop(clock.ms());
        const phone = await openPhone(clock.iso(), "android-conflito");
        const both = async () => { await desk.engine.sync(); await phone.engine.sync(); await desk.engine.sync(); await phone.engine.sync(); };
        await both();

        desk.store.write("task", "shared", { title: "Original", projectId: "inbox", status: "todo", priority: "medium" });
        await both();

        // Os dois editam sem rede; vence quem editou por último (o celular).
        desk.store.write("task", "shared", { title: "Editada no desktop" });
        await phone.tasks.update("shared", { title: "Editada no celular" });
        await both();
        expect(desk.store.get("task", "shared").title).toBe("Editada no celular");
        expect((await phone.tasks.get("shared")).title).toBe("Editada no celular");

        // Reinicia o servidor: o sync.db guarda tudo, e a exclusão ainda propaga.
        await server.stop();
        server = await startServer(dataDir, port);
        await phone.tasks.remove("shared");
        await both();
        expect(desk.store.get("task", "shared")).toBeNull();

        // Outro aparelho que pareia depois recebe o estado final, sem a lápide virar registro.
        const late = await openDesktop(sharedClock("2026-11-18T14:00:00.000Z").ms());
        await late.engine.sync();
        expect(late.store.get("task", "shared")).toBeNull();
        expect(late.store.list("task").length).toBe(desk.store.list("task").length);
    }, 120_000);

    it("long poll: /changes responde assim que o outro aparelho envia", async () => {
        const clock = sharedClock("2026-11-18T15:00:00.000Z");
        const desk = await openDesktop(clock.ms());
        const phone = await openPhone(clock.iso(), "android-longpoll");
        await desk.engine.sync();
        await phone.engine.sync();

        const client = createSyncClient({ token, fetchImpl: fetchFrom(server.base) });
        const { cursor, storeId } = await client.status();
        const started = Date.now();
        const controller = new AbortController();
        const waiting = client.waitForChanges(cursor, storeId, controller.signal);
        waiting.catch(() => undefined);
        await new Promise((r) => setTimeout(r, 300));
        await phone.tasks.create({ title: "Avisa o desktop" });
        await phone.engine.sync();
        const event = await waiting;
        expect(event.cursor).toBeGreaterThan(cursor);
        expect(Date.now() - started).toBeLessThan(5_000);
    }, 30_000);

    it("servidor repareado (reset): os aparelhos percebem o banco novo e reenviam tudo", async () => {
        const clock = sharedClock("2026-11-18T16:00:00.000Z");
        const desk = await openDesktop(clock.ms());
        const phone = await openPhone(clock.iso(), "android-reset");
        await desk.engine.sync();
        await phone.engine.sync();
        await phone.notes.create({ title: "Sobrevive ao reset" });
        await phone.engine.sync();
        await desk.engine.sync();
        const before = desk.store.list("task").length;

        const client = createSyncClient({ token, fetchImpl: fetchFrom(server.base) });
        const oldStore = (await client.status()).storeId;
        const { storeId: newStore } = await client.pair(await authHashFor(keyHex), true);
        expect(newStore).not.toBe(oldStore);
        expect((await client.pull(0, 10)).changes).toEqual([]);

        await desk.engine.sync();
        await phone.engine.sync();
        await desk.engine.sync();
        expect(desk.store.list("note").map((note) => note.title)).toContain("Sobrevive ao reset");
        expect(desk.store.list("task")).toHaveLength(before);
        // Tudo voltou ao banco novo: mais de uma página máxima (1.000) de registros.
        const firstPage = await client.pull(0, 1000);
        expect(firstPage.changes).toHaveLength(1000);
        expect(firstPage.hasMore).toBe(true);
    }, 120_000);
});
