// =============================================================
//  syncController.js
//  Liga, desliga e agenda a sincronização do desktop — sozinho:
//   - Conexão automática: ao destravar o cofre, sem chave guardada,
//     o app gera uma, pareia o servidor local e passa a sincronizar.
//     Se o servidor já tem outra chave (outro cofre deste PC), pede a
//     chave a ele (entrada automática); sem resposta, assume o servidor.
//   - Celulares entram sozinhos: o celular acha este PC na rede e pede;
//     este app entrega a chave cifrada para o pedido (syncJoin.js).
//     "Aprovar automaticamente" pode ser desligado nas Configurações.
//   - Recuperação: servidor sem chave (412) volta a ser pareado com a
//     deste cofre; chave trocada por outro app (401) é pedida de novo.
//   - Rodar: ao abrir, logo depois de cada escrita local e a cada 3 s.
//   - A chave fica no cofre (cifrada pelo PIN), como a do Gemini.
//   - Desativar nas Configurações desliga também a conexão automática.
// =============================================================

import { readEncrypted, writeEncrypted, removeEncrypted } from "../services/secureLocalStorage";
import { generateId } from "../utils/id";
import { logger } from "../utils/logger";
import { createSyncClient, SyncHttpError } from "./syncClient";
import {
    authHashFor,
    createSyncCipher,
    deriveAuthToken,
    formatPairingCode,
    generateSyncKeyHex,
    parsePairingCode,
} from "./syncCrypto";
import { createSyncEngine } from "./syncEngine";
import { createJoinKeyPair, openSyncKey, sealSyncKey } from "./syncJoin";

const KEY_STORAGE = "reminder-sync-key";
const DEVICE_STORAGE = "reminder-device-id";
const AUTO_OFF_PREF = "reminder-sync-auto-off";
const AUTO_APPROVE_PREF = "reminder-sync-auto-approve";
const POLL_MS = 3_000;
const DEBOUNCE_MS = 600;
const RETRY_MS = 3_000;
const JOIN_POLL_MS = 1_000;
const JOIN_TIMEOUT_MS = 12_000;

export class PairingCodeError extends Error {
    constructor() {
        super("Código inválido. Copie o código mostrado no app em que a sincronização foi ativada.");
        this.name = "PairingCodeError";
    }
}

export const vaultKeyStorage = {
    async load(vaultKey) {
        const saved = await readEncrypted(vaultKey, KEY_STORAGE, null);
        return saved?.keyHex ?? null;
    },
    save: (vaultKey, keyHex) => writeEncrypted(vaultKey, KEY_STORAGE, { keyHex }),
    clear: async () => removeEncrypted(KEY_STORAGE),
};

/** Preferências simples deste computador (não são segredo). */
export const localPreferences = {
    get(name, fallback) {
        try {
            const value = localStorage.getItem(name);
            return value === null ? fallback : value === "1";
        } catch {
            return fallback;
        }
    },
    set(name, value) {
        try {
            localStorage.setItem(name, value ? "1" : "0");
        } catch {
            // Sem armazenamento: vale só nesta sessão.
        }
    },
};

function deviceId() {
    try {
        const existing = localStorage.getItem(DEVICE_STORAGE);
        if (existing) return existing;
        const created = `desktop-${generateId()}`;
        localStorage.setItem(DEVICE_STORAGE, created);
        return created;
    } catch {
        return "desktop";
    }
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * @param {{
 *   store: ReturnType<import("./dataStore").createDataStore>,
 *   vaultKey: CryptoKey,
 *   clientFactory?: typeof createSyncClient,
 *   keyStorage?: typeof vaultKeyStorage,
 *   preferences?: typeof localPreferences,
 *   autoConnect?: boolean,
 *   pollMs?: number,
 *   retryMs?: number,
 *   joinPollMs?: number,
 *   joinTimeoutMs?: number,
 *   wait?: (ms: number) => Promise<void>,
 * }} deps
 */
export function createSyncController({
    store,
    vaultKey,
    clientFactory = createSyncClient,
    keyStorage = vaultKeyStorage,
    preferences = localPreferences,
    autoConnect = true,
    pollMs = POLL_MS,
    retryMs = RETRY_MS,
    joinPollMs = JOIN_POLL_MS,
    joinTimeoutMs = JOIN_TIMEOUT_MS,
    wait = sleep,
}) {
    let engine = null;
    let keyHex = null;
    let status = { state: "inactive" };
    let lastSyncAt = null;
    let timer = null;
    let debounce = null;
    let unsubscribe = null;
    let watcher = null;
    let syncClient = null;
    let stopped = false;
    let connecting = null;
    let recovering = null;
    let serving = false;
    // A chave deste app vale no servidor (última rodada não deu 401/412): só então ele aprova celulares.
    let keyAccepted = false;
    let joinState = { pending: [], autoApprove: preferences.get(AUTO_APPROVE_PREF, true), lastJoined: null };
    const listeners = new Set();

    function notify() {
        for (const listener of [...listeners]) listener();
    }

    function setStatus(next) {
        status = next;
        notify();
    }

    function setJoinState(patch) {
        joinState = { ...joinState, ...patch };
        notify();
    }

    async function syncNow() {
        const current = engine;
        if (!current) return;
        // Fora de alcance, cada tentativa demora: mantém o aviso de erro até uma dar certo.
        if (status.state !== "error") setStatus({ state: "syncing", lastSyncAt });
        try {
            await current.sync();
            if (engine !== current) return;
            lastSyncAt = new Date().toISOString();
            keyAccepted = true;
            setStatus({ state: "idle", lastSyncAt });
            watch();
            void serveJoinRequests();
        } catch (error) {
            if (engine !== current) return;
            const kind = error instanceof SyncHttpError ? error.kind : "server_error";
            if (!(error instanceof SyncHttpError)) logger.error("[sync] falha:", error);
            if (kind === "unauthorized" || kind === "server_unpaired") keyAccepted = false;
            setStatus({ state: "error", kind, message: error.message, lastSyncAt });
            if (autoConnect && (kind === "unauthorized" || kind === "server_unpaired")) void recover(kind);
        }
    }

    function watch() {
        if (watcher || !syncClient?.waitForChanges || !engine) return;
        const current = engine;
        const client = syncClient;
        const controller = new AbortController();
        watcher = controller;
        void (async () => {
            try {
                while (engine === current && !controller.signal.aborted) {
                    const cursor = Number(store.getMeta("cursor") ?? 0);
                    const storeId = store.getMeta("storeId") ?? "";
                    const event = await client.waitForChanges(cursor, storeId, controller.signal);
                    if (controller.signal.aborted || engine !== current) break;
                    if (event.cursor !== cursor || event.storeId !== storeId) {
                        await syncNow();
                        if (status.state === "error") break;
                    }
                }
            } catch { /* Periodic polling retries offline and older servers. */ }
            finally { if (watcher === controller) watcher = null; }
        })();
    }

    function startLoop() {
        stopLoop();
        timer = setInterval(() => {
            if (typeof document === "undefined" || document.visibilityState !== "hidden") void syncNow();
            // Celulares podem pedir para entrar com a janela minimizada na bandeja.
            void serveJoinRequests();
        }, pollMs);
        unsubscribe = store.subscribe((event) => {
            if (event?.origin !== "local") return;
            if (debounce) clearTimeout(debounce);
            debounce = setTimeout(() => {
                debounce = null;
                void syncNow();
            }, DEBOUNCE_MS);
        });
    }

    function stopLoop() {
        watcher?.abort();
        watcher = null;
        if (timer) clearInterval(timer);
        if (debounce) clearTimeout(debounce);
        unsubscribe?.();
        timer = null;
        debounce = null;
        unsubscribe = null;
    }

    async function activate(hex, { fresh }) {
        const [token, cipher] = await Promise.all([deriveAuthToken(hex), createSyncCipher(hex)]);
        keyHex = hex;
        keyAccepted = false;
        syncClient = clientFactory({ token });
        engine = createSyncEngine({ store, client: syncClient, cipher, deviceId: deviceId() });
        if (fresh) {
            // Banco do servidor novo para este app: recebe tudo e envia tudo.
            store.setMeta("cursor", 0);
            store.setMeta("storeId", null);
            store.markAllDirty();
        }
        setStatus({ state: "idle", lastSyncAt });
        startLoop();
        void syncNow();
    }

    async function enable({ resetServer = false } = {}) {
        const hex = generateSyncKeyHex();
        await clientFactory({}).pair(await authHashFor(hex), resetServer);
        await keyStorage.save(vaultKey, hex);
        preferences.set(AUTO_OFF_PREF, false);
        await activate(hex, { fresh: true });
    }

    /**
     * Pede a chave atual a quem já sincroniza (outro app deste PC) pela entrada
     * automática. null se ninguém aprovar a tempo.
     */
    async function requestKey() {
        const client = clientFactory({});
        const pair = createJoinKeyPair();
        const { requestId } = await client.join({ deviceId: deviceId(), deviceName: "Desktop", publicKey: pair.publicKey });
        const deadline = Date.now() + joinTimeoutMs;
        while (!stopped && Date.now() < deadline) {
            await wait(joinPollMs);
            const state = await client.joinStatus(requestId);
            if (state.status === "approved") {
                return openSyncKey({
                    secretKey: pair.secretKey,
                    requestId,
                    desktopPublicKey: state.desktopPublicKey,
                    sealed: state.sealed,
                });
            }
            if (state.status === "denied") return null;
        }
        return null;
    }

    /** Usa a chave recebida; sem ela, assume o servidor com uma chave nova (os outros aparelhos pedem a nova). */
    async function adoptOrTakeOver(received, fallbackHex = null) {
        if (received) {
            await keyStorage.save(vaultKey, received);
            preferences.set(AUTO_OFF_PREF, false);
            await activate(received, { fresh: true });
            return;
        }
        if (fallbackHex) {
            await clientFactory({}).pair(await authHashFor(fallbackHex), true);
            await activate(fallbackHex, { fresh: true });
            return;
        }
        await enable({ resetServer: true });
    }

    /** Sem chave guardada: conecta sozinho, tentando de novo enquanto o servidor local não sobe. */
    function connect() {
        if (connecting) return connecting;
        connecting = (async () => {
            setStatus({ state: "connecting", lastSyncAt });
            while (!stopped && !engine) {
                try {
                    try {
                        await enable();
                    } catch (error) {
                        if (!(error instanceof SyncHttpError) || error.kind !== "conflict") throw error;
                        // Servidor já pareado com outra chave: pede a ela; sem resposta, assume o servidor.
                        await adoptOrTakeOver(await requestKey());
                    }
                    return;
                } catch (error) {
                    if (stopped || engine) return;
                    logger.warn("[sync] conexão automática:", error?.message ?? error);
                    setStatus({ state: "connecting", message: "Aguardando o servidor local…", lastSyncAt });
                    await wait(retryMs);
                }
            }
        })().finally(() => {
            connecting = null;
        });
        return connecting;
    }

    /** O servidor recusou a chave deste app: volta a sincronizar sem pedir nada ao usuário. */
    function recover(kind) {
        if (recovering || !keyHex) return recovering;
        const hex = keyHex;
        recovering = (async () => {
            try {
                if (kind === "server_unpaired") {
                    // Servidor sem chave (banco novo ou desativado em outro app): pareia com a deste cofre.
                    try {
                        await clientFactory({}).pair(await authHashFor(hex), false);
                        await activate(hex, { fresh: true });
                    } catch (error) {
                        if (!(error instanceof SyncHttpError) || error.kind !== "conflict") throw error;
                    }
                    return;
                }
                // 401: outro app deste PC trocou a chave. Pede a nova; sem resposta, assume com a deste cofre.
                await adoptOrTakeOver(await requestKey(), hex);
            } catch (error) {
                logger.warn("[sync] recuperação:", error?.message ?? error);
            } finally {
                recovering = null;
            }
        })();
        return recovering;
    }

    async function approve(request) {
        const body = await sealSyncKey({ keyHex, requestId: request.id, peerPublicKey: request.publicKey });
        await clientFactory({}).approveJoin(request.id, body);
        setJoinState({
            pending: joinState.pending.filter((item) => item.id !== request.id),
            lastJoined: { id: request.id, name: request.deviceName, at: new Date().toISOString() },
        });
    }

    /** Pedidos de entrada de celulares (e de outros apps deste PC). */
    async function serveJoinRequests() {
        if (serving || !keyHex || !keyAccepted || recovering) return;
        serving = true;
        try {
            // Quem está pedindo a chave (sem chave, ou com a chave recusada) nunca chega aqui.
            const { requests: others = [] } = await clientFactory({}).joinRequests();
            if (joinState.autoApprove) {
                for (const request of others) await approve(request);
            } else {
                const ids = (list) => list.map((item) => item.id).join(",");
                if (ids(others) !== ids(joinState.pending)) setJoinState({ pending: others });
            }
        } catch {
            // Servidor fora do ar ou antigo (sem /join-requests): tenta de novo no próximo ciclo.
        } finally {
            serving = false;
        }
    }

    return {
        /** Retoma a sincronização com a chave do cofre; sem chave, conecta sozinho. */
        async start() {
            stopped = false;
            const saved = await keyStorage.load(vaultKey);
            if (saved) {
                await activate(saved, { fresh: false });
                return;
            }
            if (autoConnect && !preferences.get(AUTO_OFF_PREF, false)) void connect();
        },

        stop() {
            stopped = true;
            stopLoop();
            engine = null;
        },

        /** Espera a conexão automática em andamento (testes). */
        async settled() {
            await connecting;
            await recovering;
        },

        /**
         * Ativa com uma chave nova. Lança `SyncHttpError` "conflict" se o
         * servidor já está pareado com outra chave (e nada muda).
         */
        enable,

        /** Usa a chave de outro app já pareado com este servidor (ou pareia o servidor com ela). */
        async joinWithCode(code) {
            const info = parsePairingCode(code);
            if (!info) throw new PairingCodeError();
            const token = await deriveAuthToken(info.keyHex);
            try {
                await clientFactory({ token }).status();
            } catch (error) {
                if (!(error instanceof SyncHttpError) || error.kind !== "server_unpaired") throw error;
                await clientFactory({}).pair(await authHashFor(info.keyHex), false);
            }
            await keyStorage.save(vaultKey, info.keyHex);
            preferences.set(AUTO_OFF_PREF, false);
            await activate(info.keyHex, { fresh: true });
        },

        /** Desliga a sincronização: o servidor esquece a chave e os dados cifrados; os dados locais ficam. */
        async disable() {
            stopLoop();
            engine = null;
            preferences.set(AUTO_OFF_PREF, true);
            try {
                await clientFactory({}).unpair();
            } catch (error) {
                logger.error("[sync] falha ao desparear o servidor:", error);
            }
            await keyStorage.clear();
            keyHex = null;
            keyAccepted = false;
            store.setMeta("cursor", 0);
            store.setMeta("storeId", null);
            setStatus({ state: "inactive" });
        },

        syncNow,

        /** Endereços do PC na rede e o código de pareamento de cada um (para o QR). */
        async pairingOptions() {
            if (!keyHex) return [];
            const hosts = await clientFactory({}).hosts();
            return (hosts.addresses ?? []).map((address) => {
                const url = `http://${address}:${hosts.port}`;
                return { address, url, code: formatPairingCode({ keyHex, url }) };
            });
        },

        getStatus: () => status,

        /** Celulares pedindo para entrar, a preferência de aprovar sozinho e o último que entrou. */
        getJoinState: () => joinState,

        setAutoApprove(value) {
            preferences.set(AUTO_APPROVE_PREF, !!value);
            setJoinState({ autoApprove: !!value });
            if (value) void serveJoinRequests();
        },

        async approveJoin(requestId) {
            const request = joinState.pending.find((item) => item.id === requestId);
            if (request && keyHex) await approve(request);
        },

        async denyJoin(requestId) {
            await clientFactory({}).denyJoin(requestId);
            setJoinState({ pending: joinState.pending.filter((item) => item.id !== requestId) });
        },

        subscribe(listener) {
            listeners.add(listener);
            return () => listeners.delete(listener);
        },
    };
}
