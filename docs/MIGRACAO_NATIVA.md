# Migração para código nativo (Rust/C) — plano, paridade e medições

Objetivo: usar Rust/C onde há ganho medido de CPU, memória ou I/O, sem perder nenhuma
funcionalidade nem mudar comportamento. Este documento registra o mapa de funcionalidades,
como a paridade é verificada, o que já foi migrado e o que vem depois.

## Decisões (dez/2026)

| Tema | Decisão | Por quê |
|---|---|---|
| Servidor local (sidecar) | **Migrado para Rust** (`native/reminder-server`) | Maior ganho medido: partida, memória, latência e um processo órfão a menos. |
| Voz (Whisper) | **Continua no faster-whisper**, num ajudante Python que sobe sob demanda | O núcleo do faster-whisper já é C++ (CTranslate2). Trocar por whisper.cpp mudaria o texto transcrito, o modelo (~1,5 GB) e a decodificação de webm/opus. |
| Mobile | **Sair do Expo Go para Development Build + SQLCipher** (próxima fase) | O gargalo do celular é regravar o banco inteiro cifrado a cada escrita; o SQLCipher resolve isso nativamente. |
| Núcleo Rust compartilhado (UniFFI/JSI) | Adiado | A cifra já é nativa nos dois apps (WebCrypto e expo-crypto); o ganho extra não foi medido. |
| Interface React | Fica | Roda no WebView2/Hermes; reescrever não ataca nenhum gargalo medido. |

## Medições: antes × depois

Windows 11, RTX 4060, binários de release, diretório de dados isolado. Os scripts de medição
estão descritos em "Como reproduzir".

### Servidor local

| | Sidecar Python (PyInstaller) | Servidor Rust |
|---|---|---|
| Executável | 102,3 MB | **6,9 MB** (+ ajudante de voz de 97,5 MB, usado só com a voz) |
| Partida até responder `GET /` (mediana de 5) | 2.553 ms (5,2 s na primeira partida a frio) | **17 ms** |
| Partida no layout do app instalado | 4.331 ms | **185 ms** |
| Processos / memória ociosa | 2 / 63,8 MB | **1 / 6,2 MB** |
| Memória depois da carga abaixo | 74,5 MB | **13 MB** |
| `GET /api/sync/status`, p50 | 2,2 ms | **0,5 ms** |
| `GET /api/sync/pull` (1000 registros), p50 | 22 ms | **7 ms** |
| `POST /api/sync/push` (200 registros), p50 | 10,8 ms | 8,1 ms (limitado pelo fsync do SQLite, igual nos dois) |
| `status` com 32 em paralelo | 860 req/s, p95 72 ms | **3.955 req/s, p95 10,6 ms** |
| 20 aparelhos em long poll, uma push | último acordado em 204–266 ms | **9–11 ms** |

### Voz (mesmo áudio pt-BR gerado pelo TTS do Windows)

| Configuração | Python | Rust + ajudante | Texto |
|---|---|---|---|
| `tiny`, CPU (dev) | "Limbrar de comprar pão a manhã às dez horas…" | igual | **idêntico** |
| `medium`, CUDA (dev, venv com torch) | "Lembrar de comprar pão amanhã às 10 horas da manhã, é urgente." | igual | **idêntico** |
| `medium`, CPU (empacotado) | 1ª: 9,6 s · 2ª: 4,4 s | 1ª: 14,0 s · 2ª: 4,6 s | **idêntico** |

- A primeira transcrição de cada sessão do app instalado leva ~4 s a mais, porque o ajudante
  sobe nessa hora. Em troca, o app abre ~4 s mais rápido e não ocupa memória com Python
  enquanto a voz não é usada.
- **Bug corrigido:** ao fechar pelo ícone da bandeja, o Tauri mata o sidecar. No PyInstaller
  isso mata só o carregador e deixa o processo Python vivo: medimos um órfão com 904 MB e a
  porta 8000 presa, o que causa o erro 10048 na próxima abertura. Agora o servidor Rust é um
  processo só, e o ajudante roda num Job Object do Windows com `KILL_ON_JOB_CLOSE`. Ao matar o
  servidor, os dois processos do ajudante também morrem; isso foi verificado.

### Gargalos que continuam (próximas fases)

| Onde | Medido | Causa |
|---|---|---|
| Desktop, `src/data/dataStore.js` | Uma única edição custa 4,5 ms com 100 registros, 44 ms com 1.000, 182 ms com 5.000 e **514 ms com 10.000** (sem contar o IndexedDB) | Cada escrita cifra de novo **todos** os registros e reescreve as três stores do IndexedDB. |
| Mobile, `src/db/init.ts` + `durableDatabase.ts` | Só a conversão para base64 por concatenação de string leva 88 ms/MB no V8; no Hermes é mais lenta | Cada transação serializa o SQLite inteiro duas vezes, converte para base64 em JS (até 3 passadas) e cifra o banco todo. |
| Voz empacotada | Roda em CPU (int8) mesmo com GPU | A detecção de GPU depende do `torch`, que não vai no PyInstaller. |

## Mapa de funcionalidades e como a paridade é verificada

Legenda: **R** = reimplementado em Rust · **=** = inalterado · **P** = continua em Python.

### Servidor local (antes `server/main.py`, agora `native/reminder-server`)

| Funcionalidade | Estado | Verificação |
|---|---|---|
| `GET /` health (`service`, `syncProtocol: 1`, `api_key_loaded`) — o celular acha o desktop por ele | R | contrato |
| `lan_guard`: fora desta máquina, só `/` e `/api/sync/*` sem token; o resto exige `Bearer` (401 `invalid_token`) | R | `tests/rede.rs` |
| CORS do Starlette (origens de `REMINDER_ALLOWED_ORIGINS`, preflight 200/400, `Vary`) | R | contrato |
| `/api/sync/status`, `push`, `pull`, `changes` (token; 412/401) | R | contrato + E2E desktop↔mobile |
| `/api/sync/pair`, `unpair`, `hosts`, `join-requests`, aprovar/recusar (só local; 403) | R | contrato + `rede.rs` |
| `/api/sync/join`, `/join/{id}` (abertos; 12/min por IP; 20 pendentes; TTL 10 min / 2 min; chave sai uma vez) | R | contrato + testes de `join.rs` |
| Regra de conflito (texto de `updatedAt`), reenvio sem novo `seq`, lápide, paginação e cursor `max(cursor, last_seq)` | R | contrato + `store.rs` |
| Mesmo `sync.db` (esquema, `meta.last_seq/auth_hash/store_id`, `BEGIN IMMEDIATE`) | R | `store.rs` (dois processos no mesmo arquivo) + migração (Python → Rust → Python) |
| Erros 422 no formato do Pydantic (tipo, `loc`, mensagem, `input`, `ctx`), na ordem do FastAPI | R | contrato (~100 casos de coerção e limites) |
| 404, 405 com `Allow`, 307 da barra final, HEAD | R | contrato |
| `/openapi.json`, `/docs`, `/redoc`, `/docs/oauth2-redirect` (iguais aos do FastAPI) | R | contrato (compara byte a byte) |
| `POST /api/gemini`: chave do header > env, 500 sem chave, 20/min, repasse filtrado, erro do Google com o mesmo status | R | contrato com Gemini falso |
| `POST /api/whisper`: validação (422/415/413/400), 10/min por aparelho, transcrição | P (ajudante) | contrato + paridade de texto |
| `.env` (`REMINDER_ENV_FILE`, diretório de dados, ao lado do executável, `server/.env` no repo), com a gramática do python-dotenv | R | `dotenv.rs` + migração |
| Diretório de dados (`REMINDER_DATA_DIR`, `%LOCALAPPDATA%\Reminder1`…) | R | `paths.rs` |
| Linha de comando `--host/--port`; porta ocupada → saída 1 | R | manual |

### App desktop (Tauri, `src-tauri/`)

| Funcionalidade | Estado |
|---|---|
| Sobe o sidecar `reminder-server` em `0.0.0.0:8000` e o encerra pela bandeja | = (o binário agora é o Rust; `externalBin` ganhou `reminder-whisper`) |
| Bandeja (mostrar/ocultar, sair), Ctrl+Alt+R, fechar = esconder | = |
| Microfone liberado no WebView2 (`webview_permissions.rs`) | = |
| Updater, notificações, shell | = |

### Interface desktop (`src/`), inalterada nesta fase

Cofre com PIN (PBKDF2 600k + AES-GCM, canário, backoff e espelho durável do localStorage);
tarefas (CRUD completo, subtarefas, IA do Gemini com fallback, voz pelo Whisper e Web Speech
como reserva); projetos e subprojetos; Kanban em pastas; anotações; rotinas com notificação;
equipes; calendário; histórico; prioridades; busca; atalhos; temas; importação dos dados
antigos; sincronização automática (pareamento, entrada sem QR, long poll); restauração de
fábrica. Coberto pelos 176 testes do Vitest, que incluem os testes de ponta a ponta com o servidor
real.

### Mobile (`reminderMobile`), inalterado nesta fase

Hoje, calendário, assistente (IA e voz), Kanban em pastas, anotações em árvore, rotinas,
projetos, perfil, cofre (PIN, biometria, bloqueio automático), rascunhos cifrados e
sincronização (descoberta na rede, entrada automática e QR). Banco local-first: SQLite em
memória com snapshot cifrado, UnitOfWork e outbox. Coberto pelos ~190 testes do Jest e pelo
teste integrado com o motor do desktop.

## O oráculo de paridade

1. **`tests/serverContract.e2e.test.js`** sobe o servidor Python (a referência) e o Rust.
   Cada requisição vai aos dois, e as respostas têm de ser iguais: status, corpo JSON e os
   headers que os clientes usam. IDs aleatórios viram apelidos. O Gemini é um servidor falso
   (`REMINDER_GEMINI_URL`), então também se compara o que cada um repassa ao Google. São 11
   cenários e mais de 200 requisições.
   - Teste de mutação: trocar uma única mensagem no Rust derruba 4 cenários.
2. **`REMINDER_SERVER_BIN=<exe>`** faz os testes de ponta a ponta que já existiam
   (`realServer*.e2e.test.js`, desktop ↔ mobile por HTTP) rodarem contra qualquer binário.
3. **`native/reminder-server/tests/rede.rs`** cobre o que não dá para simular por HTTP numa
   máquina só: conexões vindas da rede local (`lan_guard`, 403, preflight sem token).
4. **Paridade de voz:** o mesmo áudio passa pelos dois caminhos, e o texto tem de ser idêntico.
5. **`tests/serverMigration.e2e.test.js`** cobre a troca num PC que já usa o app:
   - **`.env`:** o mesmo arquivo no diretório de dados (de onde o app instalado tira a chave do
     Gemini) dá a mesma chave e as mesmas origens de CORS nos dois servidores. Cobre aspas,
     comentários, `export`, linha inválida, CRLF, escapes, `${VAR}`, chave entre aspas e BOM.
     O leitor de `.env` do Rust (`src/dotenv.rs`) segue a gramática do python-dotenv 1.0.1;
     o crate dotenvy foi descartado porque parava na primeira linha inválida e removia o BOM.
   - **`sync.db`:** o banco gravado pelo Python é lido pelo Rust (mesmo `storeId`, cursor,
     páginas e token), e o que o Rust gravou depois é lido pelo Python (o caminho de volta).

### Diferenças conhecidas (nenhum cliente depende delas)

- JSON com `NaN`/`Infinity` literais no corpo: o Python aceita; o Rust responde 422 `json_invalid`.
- Erro `json_invalid`: a posição e a mensagem do decodificador vêm do serde, não do Python.
- Corpo acima de 256 MB → 413 (o FastAPI não tinha teto).
- Sem o ajudante de voz instalado, `/api/whisper` responde 500 com "Falha na transcrição do áudio: …"
  em vez de validar o corpo primeiro.
- `/api/sync/changes` responde **na hora** às pushes feitas pelo próprio servidor (o Python
  checava a cada 250 ms). A checagem de 250 ms continua para outro processo que use o mesmo `sync.db`.
- Os acessos ao SQLite dentro do processo passam por uma conexão só. No Windows, conexões
  concorrentes disputam a trava e dormem em passos de ~15 ms.
- Comportamento herdado de propósito: um `.env` salvo com BOM (o Bloco de Notas antigo faz
  isso) perde a primeira variável, nos dois servidores. Corrigir isso é uma mudança de
  comportamento à parte.

### Atualizando um PC que já tem o app

O sidecar antigo deixava processos `reminder-server.exe` órfãos (ver "Bug corrigido"). Um
órfão vivo segura o arquivo e a porta 8000: o instalador pode falhar ao substituir o
executável, ou o servidor novo sai com código 1 por não conseguir escutar na porta. Antes de
instalar a versão nova, feche o app pela bandeja e encerre os `reminder-server.exe` que
sobrarem no Gerenciador de Tarefas, ou reinicie o PC.

## Fases

| Fase | Conteúdo | Estado |
|---|---|---|
| 0 | Mapa de funcionalidades, medições e oráculo (contrato diferencial + E2E com binário configurável) | **feito** |
| 1 | Servidor local em Rust + ajudante de voz sob demanda + empacotamento (`build-sidecar.ps1`, `externalBin`, CI) | **feito** |
| 2 | Desktop: persistência incremental no `dataStore` (cifrar e gravar só os registros alterados, mantendo a transação única "strict" e a checagem de `__revision`). É mudança de algoritmo em JS: o Rust não ajudaria, porque o IndexedDB só existe no WebView2, a chave do cofre não é exportável e o modo navegador (Vite) seria perdido. | próxima |
| 3 | Mobile: Development Build (prebuild/CNG) com `expo-sqlite` + `useSQLCipher` (já suportado no SDK 57), migrando o snapshot cifrado para o SQLCipher com a mesma chave do SecureStore. Impacto na equipe: Android Studio/NDK para rodar; iOS só com Mac ou EAS. | próxima (decisão tomada) |
| 4 | Opcionais, cada um com medição antes: GPU no ajudante empacotado (detecção pelo CTranslate2 e DLLs CUDA; o texto pode mudar de int8 para float16); embutir o servidor no processo do Tauri; núcleo Rust compartilhado via UniFFI | a decidir |

Pontos a revisar no mobile, sem mudar o comportamento em silêncio:
- `vaultStorage.ts` usa CryptoJS PBKDF2 com 5.000 iterações e, se o `getRandomValues` falhar,
  um fallback com `Math.random`. Trocar isso muda a compatibilidade do verificador do PIN.
- `crypto.ts` (rascunhos) usa `sealed.ciphertext({encoding:"base64"})` sem `asBase64`. No
  Android, essa chamada devolveu bytes na sincronização (bug corrigido em `services/sync/codec.ts`),
  então os rascunhos provavelmente têm o mesmo problema. Falta confirmar num aparelho.

## Como rodar

```powershell
# Servidor nativo em desenvolvimento (porta 8000; acha server/.env e o ajudante de voz sozinho)
cargo run --manifest-path native/reminder-server/Cargo.toml -- --port 8000

# O servidor Python continua no repositório como referência do contrato
server/.venv/Scripts/python -m uvicorn main:app --app-dir server --host 127.0.0.1 --port 8000

# Sidecars do app (Rust + ajudante PyInstaller) em src-tauri/binaries/
npm run sidecar:build
```

O servidor Rust procura o ajudante de voz nesta ordem:
1. `REMINDER_WHISPER_CMD` (um comando em JSON);
2. `reminder-whisper.exe` ao lado dele;
3. `server/.venv` + `server/whisper_entrypoint.py`, quando roda de dentro do repositório.

## Como reproduzir os testes e as medições

```powershell
cargo test --manifest-path native/reminder-server/Cargo.toml       # 47 testes
server/.venv/Scripts/python -m pytest server/tests -q                # 52 testes
npm test                                                             # 176 testes, contrato e migração incluídos

# Testes de ponta a ponta já existentes, contra o servidor nativo
$env:REMINDER_SERVER_BIN = (Resolve-Path native/reminder-server/target/release/reminder-server.exe)
node node_modules/vitest/vitest.mjs run tests/realServer.e2e.test.js tests/realServer.autopair.e2e.test.js
```

As medições sobem cada binário com dados isolados (`REMINDER_DATA_DIR` temporário) e usam
`fetch` do Node:
- partida: cronômetro até o primeiro `GET /` com status 200;
- carga: 300 `status`, 25 pushes de 200 registros, 30 pulls de 1000 e 2000 `status` com 32
  em paralelo;
- long poll: 20 esperas em `/changes` acordadas por uma única push.

Nunca use o app instalado nem a porta 8000 dele para medir: os dados reais ficam lá.
