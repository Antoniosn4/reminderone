// =============================================================
//  syncJoin.js
//  Entrada automática na sincronização, sem QR code
//  (docs/SYNC_PROTOCOL.md, "Pareamento automático"). Mesmo formato
//  do mobile (reminderMobile/src/services/sync/joinProtocol.ts):
//   - quem pede manda uma chave pública X25519 descartável;
//   - o desktop que guarda a chave de sincronização a cifra para o
//     pedido: AES-256-GCM com SHA-256("reminder-sync-join|<pedido>|
//     <segredo X25519>") e AAD "reminder-join|<pedido>";
//   - o servidor só repassa o envelope, que ele não abre.
// =============================================================

import { x25519 } from "@noble/curves/ed25519";
import { base64ToBytes, bytesToBase64, createSyncCipher, sha256Hex } from "./syncCrypto";

export const JOIN_KEY_PREFIX = "reminder-sync-join|";

const randomBytes = (length) => crypto.getRandomValues(new Uint8Array(length));
const toHex = (bytes) => [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");

/** Par de chaves X25519 descartável; a pública em base64. */
export function createJoinKeyPair(random = randomBytes) {
    const secretKey = Uint8Array.from(random(32));
    return { secretKey, publicKey: bytesToBase64(x25519.getPublicKey(secretKey)) };
}

export function sharedSecretHex(secretKey, peerPublicKey) {
    return toHex(x25519.getSharedSecret(secretKey, base64ToBytes(peerPublicKey)));
}

export const joinKeyMaterial = (requestId, sharedHex) => `${JOIN_KEY_PREFIX}${requestId}|${sharedHex}`;
export const joinAad = (requestId) => `reminder-join|${requestId}`;

async function cipherFor(secretKey, peerPublicKey, requestId) {
    return createSyncCipher(await sha256Hex(joinKeyMaterial(requestId, sharedSecretHex(secretKey, peerPublicKey))));
}

/** Desktop: cifra a chave de sincronização para um pedido. */
export async function sealSyncKey({ keyHex, requestId, peerPublicKey, random = randomBytes }) {
    const pair = createJoinKeyPair(random);
    const cipher = await cipherFor(pair.secretKey, peerPublicKey, requestId);
    return {
        desktopPublicKey: pair.publicKey,
        sealed: await cipher.encrypt(joinAad(requestId), JSON.stringify({ keyHex })),
    };
}

/** Quem pediu: abre o envelope. null se não autenticar ou não trouxer uma chave válida. */
export async function openSyncKey({ secretKey, requestId, desktopPublicKey, sealed }) {
    try {
        const cipher = await cipherFor(secretKey, desktopPublicKey, requestId);
        const text = await cipher.decrypt(joinAad(requestId), sealed);
        if (text === null) return null;
        const keyHex = JSON.parse(text)?.keyHex;
        return typeof keyHex === "string" && /^[0-9a-f]{64}$/.test(keyHex) ? keyHex : null;
    } catch {
        return null;
    }
}
