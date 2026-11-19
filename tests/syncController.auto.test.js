// =============================================================
//  syncController.auto.test.js
//  Sincronização sem configuração: o desktop conecta sozinho ao
//  destravar, se recupera quando o servidor perde ou troca a chave,
//  e entrega a chave aos aparelhos que pedem para entrar.
// =============================================================

import { afterEach, describe, expect, it } from "vitest";
import { createSyncController } from "../src/data/syncController";
import { SyncHttpError } from "../src/data/syncClient";
import { authHashFor } from "../src/data/syncCrypto";
import { createJoinKeyPair, openSyncKey } from "../src/data/syncJoin";
import { sha256 } from "./support/hash.js";
import { openStore } from "./support/syncKit";

const ORPHAN_KEY = "44".repeat(32);

function memoryKeyStorage(initial = null) {
    let saved = initial;
    return {
        get saved() { return saved; },
        load: async () => saved,
        save: async (_vaultKey, keyHex) => { saved = keyHex; },
        clear: async () => { saved = null; },
    };
}

function memoryPreferences(initial = {}) {
    const values = { ...initial };
    return { values, get: (name, fallback) => (name in values ? values[name] : fallback), set: (name, value) => { values[name] = value; } };
}

/** Servidor local de mentira com pareamento, push/pull autenticados e a entrada automática. */
function fakeServer({ pairedHash = null, up = true } = {}) {
    const state = { pairedHash, up, calls: [], requests: new Map(), counter: 0 };
    const offline = () => { throw new SyncHttpError("offline", "fora do ar"); };
    async function authorize(token) {
        if (!state.up) offline();
        if (!state.pairedHash) throw new SyncHttpError("server_unpaired", "sem pareamento", 412);
        if ((await sha256(token)) !== state.pairedHash) throw new SyncHttpError("unauthorized", "chave errada", 401);
    }
    const factory = ({ token } = {}) => ({
        async status() { await authorize(token); return { paired: true }; },
        async pair(authHash, reset = false) {
            if (!state.up) offline();
            state.calls.push(reset ? "pair:reset" : "pair");
            if (state.pairedHash && state.pairedHash !== authHash && !reset) throw new SyncHttpError("conflict", "outra chave", 409);
            state.pairedHash = authHash;
            return { storeId: "s1" };
        },
        async unpair() { state.pairedHash = null; state.calls.push("unpair"); return { paired: false }; },
        async push(_device, changes) {
            await authorize(token);
            return { accepted: changes.map(({ entity, id }) => ({ entity, id })), rejected: [], cursor: 0 };
        },
        async pull(since) { await authorize(token); return { storeId: "s1", changes: [], cursor: since, hasMore: false }; },
        async hosts() { return { port: 8000, addresses: [] }; },
        async join(body) {
            if (!state.up) offline();
            const id = `req${(state.counter += 1)}`.padEnd(32, "0");
            state.requests.set(id, { id, ...body, status: "pending" });
            return { requestId: id };
        },
        async joinStatus(id) {
            const item = state.requests.get(id);
            if (!item) throw new SyncHttpError("server_error", "404", 404);
            if (item.status === "approved") { state.requests.delete(id); return { status: "approved", desktopPublicKey: item.desktopPublicKey, sealed: item.sealed }; }
            return { status: item.status };
        },
        async joinRequests() {
            if (!state.up) offline();
            return { requests: [...state.requests.values()].filter((item) => item.status === "pending") };
        },
        async approveJoin(id, body) { Object.assign(state.requests.get(id), { status: "approved", ...body }); return { approved: true }; },
        async denyJoin(id) { state.requests.get(id).status = "denied"; return { denied: true }; },
    });
    return { state, factory };
}

const controllers = [];
function open(server, { keyStorage = memoryKeyStorage(), preferences = memoryPreferences(), store = openStore() } = {}) {
    const controller = createSyncController({
        store,
        vaultKey: {},
        clientFactory: server.factory,
        keyStorage,
        preferences,
        pollMs: 20,
        retryMs: 10,
        joinPollMs: 10,
        joinTimeoutMs: 300,
    });
    controllers.push(controller);
    return { controller, keyStorage, preferences, store };
}

async function until(check, timeout = 3_000) {
    const deadline = Date.now() + timeout;
    while (Date.now() < deadline) {
        if (await check()) return;
        await new Promise((resolve) => setTimeout(resolve, 10));
    }
    throw new Error("condição não atingida a tempo");
}

afterEach(() => {
    while (controllers.length) controllers.pop().stop();
});

describe("desktop conecta sozinho", () => {
    it("servidor livre: gera a chave, pareia e sincroniza, sem nenhum clique", async () => {
        const server = fakeServer();
        const { controller, keyStorage } = open(server);
        await controller.start();
        await controller.settled();

        expect(keyStorage.saved).toMatch(/^[0-9a-f]{64}$/);
        expect(server.state.pairedHash).toBe(await authHashFor(keyStorage.saved));
        await until(() => controller.getStatus().state === "idle" && controller.getStatus().lastSyncAt);
    });

    it("servidor ainda subindo: espera e conecta quando ele responde", async () => {
        const server = fakeServer({ up: false });
        const { controller, keyStorage } = open(server);
        await controller.start();
        await new Promise((resolve) => setTimeout(resolve, 50));
        expect(controller.getStatus().state).toBe("connecting");

        server.state.up = true;
        await until(() => keyStorage.saved !== null);
        await controller.settled();
        expect(server.state.pairedHash).toBe(await authHashFor(keyStorage.saved));
    });

    it("servidor de outro app deste PC: recebe a mesma chave, sem redefinir", async () => {
        const server = fakeServer();
        const first = open(server);
        await first.controller.start();
        await first.controller.settled();
        await until(() => first.controller.getStatus().lastSyncAt);

        const second = open(server);
        await second.controller.start();
        await second.controller.settled();

        expect(second.keyStorage.saved).toBe(first.keyStorage.saved);
        expect(server.state.calls).not.toContain("pair:reset");
    });

    it("servidor pareado com uma chave que ninguém mais tem: assume o servidor", async () => {
        const server = fakeServer({ pairedHash: await authHashFor(ORPHAN_KEY) });
        const { controller, keyStorage } = open(server);
        await controller.start();
        await controller.settled();

        expect(server.state.calls).toContain("pair:reset");
        expect(keyStorage.saved).not.toBe(ORPHAN_KEY);
        expect(server.state.pairedHash).toBe(await authHashFor(keyStorage.saved));
    });

    it("desativado pelo usuário: não volta a conectar sozinho", async () => {
        const server = fakeServer();
        const preferences = memoryPreferences();
        const first = open(server, { preferences });
        await first.controller.start();
        await first.controller.settled();
        await first.controller.disable();

        const again = open(server, { preferences });
        await again.controller.start();
        await again.controller.settled();
        expect(again.keyStorage.saved).toBeNull();
        expect(again.controller.getStatus().state).toBe("inactive");
    });
});

describe("desktop se recupera sozinho", () => {
    it("servidor sem chave (sync.db novo): pareia de novo com a chave do cofre", async () => {
        const key = "55".repeat(32);
        const server = fakeServer();
        const { controller, keyStorage } = open(server, { keyStorage: memoryKeyStorage(key) });
        await controller.start();
        await until(() => server.state.pairedHash !== null);
        expect(server.state.pairedHash).toBe(await authHashFor(key));
        expect(keyStorage.saved).toBe(key);
        await until(() => controller.getStatus().state === "idle" && controller.getStatus().lastSyncAt);
    });

    it("chave trocada por outro app (401): pede a nova chave a ele", async () => {
        const server = fakeServer();
        const holder = open(server);
        await holder.controller.start();
        await holder.controller.settled();
        await until(() => holder.controller.getStatus().lastSyncAt);

        const stale = open(server, { keyStorage: memoryKeyStorage("66".repeat(32)) });
        await stale.controller.start();
        await until(() => stale.keyStorage.saved === holder.keyStorage.saved);
        await until(() => stale.controller.getStatus().state === "idle" && stale.controller.getStatus().lastSyncAt);
        expect(server.state.calls).not.toContain("pair:reset");
    });
});

describe("aparelhos entram sozinhos", () => {
    async function phoneAsks(server, deviceName = "Pixel 8") {
        const client = server.factory({});
        const pair = createJoinKeyPair();
        const { requestId } = await client.join({ deviceId: "phone-1", deviceName, publicKey: pair.publicKey });
        return { client, pair, requestId };
    }

    it("o pedido de um celular é aprovado automaticamente com a chave certa", async () => {
        const server = fakeServer();
        const { controller, keyStorage } = open(server);
        await controller.start();
        await controller.settled();
        await until(() => controller.getStatus().lastSyncAt);

        const { client, pair, requestId } = await phoneAsks(server);
        let answer;
        await until(async () => (answer = await client.joinStatus(requestId)).status === "approved");
        const keyHex = await openSyncKey({ secretKey: pair.secretKey, requestId, desktopPublicKey: answer.desktopPublicKey, sealed: answer.sealed });
        expect(keyHex).toBe(keyStorage.saved);
        expect(controller.getJoinState().lastJoined).toMatchObject({ name: "Pixel 8" });
    });

    it("com a aprovação automática desligada, o pedido espera o clique", async () => {
        const server = fakeServer();
        const { controller } = open(server, { preferences: memoryPreferences({ "reminder-sync-auto-approve": false }) });
        await controller.start();
        await controller.settled();
        await until(() => controller.getStatus().lastSyncAt);

        const asked = await phoneAsks(server);
        await until(() => controller.getJoinState().pending.length === 1);
        expect((await asked.client.joinStatus(asked.requestId)).status).toBe("pending");

        await controller.approveJoin(asked.requestId);
        expect((await asked.client.joinStatus(asked.requestId)).status).toBe("approved");

        const denied = await phoneAsks(server, "Desconhecido");
        await until(() => controller.getJoinState().pending.length === 1);
        await controller.denyJoin(denied.requestId);
        expect((await denied.client.joinStatus(denied.requestId)).status).toBe("denied");
    });

    it("uma chave recusada pelo servidor nunca é entregue a ninguém", async () => {
        const server = fakeServer({ pairedHash: await authHashFor(ORPHAN_KEY) });
        // Este app tem uma chave velha e não há ninguém para aprovar: ele não pode aprovar com a velha.
        const { controller } = open(server, { keyStorage: memoryKeyStorage("77".repeat(32)) });
        const asked = await phoneAsks(server);
        await controller.start();
        await until(() => server.state.calls.includes("pair:reset"));
        // Só depois de assumir o servidor com a própria chave (aceita) o pedido é atendido.
        await until(async () => (await asked.client.joinStatus(asked.requestId)).status === "approved");
    });
});
