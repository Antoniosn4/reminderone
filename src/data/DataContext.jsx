// =============================================================
//  DataContext.jsx
//  Abre o armazenamento de registros quando o cofre destrava,
//  importa (uma vez) os dados de antes e liga a sincronização.
//  Os hooks de domínio leem por `useCollection`.
// =============================================================

import { createContext, useContext, useEffect, useRef, useState, useSyncExternalStore } from "react";
import toast from "react-hot-toast";
import { useVault } from "../components/vault/VaultContext";
import { factoryReset } from "../services/factoryReset";
import { logger } from "../utils/logger";
import { createDataStore } from "./dataStore";
import { importLegacyData, legacySources } from "./legacyImport";
import { createIdbPersistence, createVaultCipher } from "./persistence";
import { createSyncController } from "./syncController";

const DataContext = createContext(null);

export function DataProvider({ children, createPersistence = createIdbPersistence }) {
    const { key } = useVault();
    const [state, setState] = useState({ store: null, sync: null, error: null });

    useEffect(() => {
        if (!key) return undefined;
        let cancelled = false;
        let controller = null;
        (async () => {
            try {
                // StrictMode (dev) monta, desmonta e monta de novo: a rodada
                // cancelada não pode importar os dados antigos em paralelo.
                const persistence = await createPersistence();
                if (cancelled) return;
                const store = createDataStore({ persistence, vaultCipher: createVaultCipher(key) });
                await store.load();
                if (cancelled) return;
                await importLegacyData(store, legacySources(key));
                if (cancelled) return;
                controller = createSyncController({ store, vaultKey: key });
                await controller.start();
                if (cancelled) controller.stop();
                else setState({ store, sync: controller, error: null });
            } catch (error) {
                logger.error("[data] falha ao abrir os dados:", error);
                if (!cancelled) setState({ store: null, sync: null, error });
            }
        })();
        return () => {
            cancelled = true;
            controller?.stop();
        };
    }, [key, createPersistence]);

    if (state.error) {
        return <DataOpenError />;
    }
    if (!state.store) {
        return <div className="h-screen bg-gray-900" aria-busy="true" />;
    }
    return <DataContext.Provider value={state}><PersistenceNotice store={state.store} /><JoinNotice sync={state.sync} />{children}</DataContext.Provider>;
}

/**
 * Os dados locais não abrem com a chave deste PIN (ex.: o cofre foi recriado
 * e os registros seguem cifrados com a chave antiga). Sem ela não há como
 * decifrar: a saída é apagar os dados deste aparelho e, se ele estava
 * pareado, puxá-los de novo do servidor de sincronização.
 */
function DataOpenError() {
    const discard = async () => {
        if (!window.confirm(
            "Os dados deste computador foram cifrados com outro PIN e não podem ser abertos.\n\n" +
            "Apagar os dados locais e começar de novo? O que já estiver no servidor de " +
            "sincronização volta quando você parear de novo.",
        )) return;
        try {
            await factoryReset();
        } catch (error) {
            logger.error("[data] falha ao apagar os dados locais:", error);
        } finally {
            window.location.reload();
        }
    };
    return (
        <div className="h-screen flex flex-col items-center justify-center gap-4 bg-gray-900 text-gray-300 p-8 text-center">
            <p>Não foi possível abrir os dados locais com este PIN.</p>
            <p className="text-sm text-gray-500 max-w-md">
                Se você acabou de criar o PIN, os dados salvos antes foram cifrados com um PIN anterior.
                Feche e abra o app de novo; se continuar, apague os dados locais para recomeçar.
            </p>
            <button
                onClick={() => void discard()}
                className="px-4 py-2 rounded-xl bg-red-600/80 hover:bg-red-600 text-white text-sm"
            >
                Apagar dados locais e recomeçar
            </button>
        </div>
    );
}

const NO_JOINS = { pending: [], autoApprove: true, lastJoined: null };

/** Avisa quando um celular entra sozinho na sincronização (ou pede para entrar). */
function JoinNotice({ sync }) {
    const joins = useSyncExternalStore(sync.subscribe, sync.getJoinState ?? (() => NO_JOINS));
    const seen = useRef(null);
    const asked = useRef(new Set());
    useEffect(() => {
        const last = joins.lastJoined;
        if (last && seen.current !== last.id) {
            seen.current = last.id;
            toast.success(`📱 ${last.name} conectado à sincronização`, { duration: 4000 });
        }
        for (const request of joins.pending) {
            if (asked.current.has(request.id)) continue;
            asked.current.add(request.id);
            toast(`📱 ${request.deviceName} quer sincronizar. Permita em Configurações › Sincronização.`, { duration: 6000 });
        }
    }, [joins]);
    return null;
}

function PersistenceNotice({ store }) {
    const status = useSyncExternalStore(store.subscribePersistence, store.getPersistenceStatus);
    useEffect(() => {
        const beforeUnload = event => {
            if (store.getPersistenceStatus().state === 'saved') return;
            event.preventDefault();
            event.returnValue = '';
        };
        window.addEventListener('beforeunload', beforeUnload);
        return () => window.removeEventListener('beforeunload', beforeUnload);
    }, [store]);
    if (status.state === 'saved') return null;
    return <div role={status.state === 'error' ? 'alert' : 'status'} className="fixed bottom-4 right-4 z-[100] rounded-xl bg-gray-800 border border-gray-600 p-4 text-sm text-white shadow-xl">
        {status.state === 'saving' ? 'Salvando neste dispositivo…' : <>
            Não foi possível salvar. Mantenha o app aberto.
            {status.error?.message && <div className="mt-2 max-w-sm text-gray-300">{status.error.message}</div>}
            <button className="ml-3 text-blue-300 underline" onClick={() => store.retryPersistence().catch(() => undefined)}>Tentar novamente</button>
        </>}
    </div>;
}

export function useData() {
    const ctx = useContext(DataContext);
    if (!ctx) throw new Error("useData deve ser usado dentro de DataProvider");
    return ctx;
}

/** Os registros vivos de uma entidade; re-renderiza quando ela muda (aqui ou pelo celular). */
export function useCollection(entity) {
    const { store } = useData();
    return useSyncExternalStore(store.subscribe, () => store.list(entity));
}

/** Estado da sincronização para a tela de Configurações e a barra lateral. */
export function useSyncStatus() {
    const { sync } = useData();
    return useSyncExternalStore(sync.subscribe, sync.getStatus);
}

/** Para testes: injeta um store/controlador prontos sem IndexedDB nem cofre. */
export function TestDataProvider({ store, sync, children }) {
    return <DataContext.Provider value={{ store, sync, error: null }}>{children}</DataContext.Provider>;
}
