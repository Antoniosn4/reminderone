// =============================================================
//  mobileKit.js
//  Carrega o kit de testes do app mobile (reminderMobile) para os
//  testes que usam os dois motores de verdade lado a lado.
//
//  O caminho vem de REMINDER_MOBILE_PATH ou, se não estiver definido,
//  da pasta irmã `../reminderMobile` (o layout do COMO_RODAR.md).
//  Sem o mobile, esses testes ficam de fora (describe.runIf).
//
//  O esbuild roda num processo Node separado: dentro do ambiente
//  jsdom do Vitest ele recusa iniciar ("TextEncoder ... instanceof
//  Uint8Array"), porque o jsdom troca os typed arrays globais. Pelo
//  mesmo motivo o kit recebe os construtores do realm do Node.
// =============================================================

import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { Buffer } from "node:buffer";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { TextDecoder as NodeTextDecoder, TextEncoder as NodeTextEncoder } from "node:util";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const KIT = "src/services/__tests__/support/syncTestKit.ts";

function findMobilePath() {
    const fromEnv = process.env.REMINDER_MOBILE_PATH;
    if (fromEnv) return fromEnv.replaceAll("\\", "/");
    const sibling = resolve(repoRoot, "..", "reminderMobile");
    return existsSync(resolve(sibling, KIT)) ? sibling.replaceAll("\\", "/") : null;
}

export const mobilePath = findMobilePath();

let cached = null;

function bundleKit() {
    const outfile = join(mkdtempSync(join(tmpdir(), "reminder-mobile-kit-")), "kit.cjs");
    const script = `require("esbuild").buildSync({ entryPoints: [process.argv[1]], outfile: process.argv[2],
        bundle: true, platform: "node", format: "cjs", logLevel: "error" });`;
    const result = spawnSync(process.execPath, ["-e", script, `${mobilePath}/${KIT}`, outfile], {
        cwd: repoRoot,
        encoding: "utf8",
    });
    if (result.status !== 0) throw new Error(`Falha ao empacotar o kit do mobile:\n${result.stderr}`);
    return readFileSync(outfile, "utf8");
}

/** O módulo `syncTestKit.ts` do mobile, empacotado para o Node. */
export async function loadMobileKit() {
    if (!mobilePath) throw new Error("reminderMobile não encontrado (defina REMINDER_MOBILE_PATH).");
    if (!cached) {
        const code = bundleKit();
        const NodeUint8Array = Object.getPrototypeOf(Buffer.prototype).constructor;
        const loaded = { exports: {} };
        new Function("require", "module", "exports", "Uint8Array", "ArrayBuffer", "TextEncoder", "TextDecoder", code)(
            createRequire(import.meta.url),
            loaded,
            loaded.exports,
            NodeUint8Array,
            new NodeUint8Array(0).buffer.constructor,
            NodeTextEncoder,
            NodeTextDecoder,
        );
        cached = loaded.exports;
    }
    return cached;
}

/**
 * Um relógio só para os dois aparelhos: cada leitura anda 1 s. Assim "quem
 * editou por último" nos testes é quem editou por último de verdade.
 * `offsetMs` simula um aparelho com o relógio adiantado ou atrasado.
 */
export function sharedClock(start) {
    let ticks = 0;
    const read = () => Date.parse(start) + 1000 * ticks++;
    return {
        ms: (offsetMs = 0) => () => read() + offsetMs,
        iso: (offsetMs = 0) => () => new Date(read() + offsetMs).toISOString(),
    };
}
