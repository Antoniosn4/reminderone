// @vitest-environment jsdom
// =============================================================
//  Interoperabilidade desktop ↔ mobile, entidade por entidade.
//
//  Os dois motores de verdade (este repositório + reminderMobile),
//  as ações reais de cada app (hooks do desktop, repositórios do
//  mobile) e um servidor com a regra de routers/sync.py. Cobre o que
//  docs/SYNC_PROTOCOL.md promete: todas as entidades, as cascatas,
//  campos desconhecidos preservados e a regra "a edição mais recente
//  vence" — inclusive com relógios diferentes entre os aparelhos.
// =============================================================

import { act } from "@testing-library/react";
import { beforeAll, beforeEach, describe, expect, it } from "vitest";
import { createDataStore } from "../src/data/dataStore";
import { createMemoryPersistence } from "../src/data/persistence";
import { createSyncEngine } from "../src/data/syncEngine";
import { useKanbanBoard, useKanbanFolders } from "../src/hooks/useKanban";
import { useNotes } from "../src/hooks/useNotes";
import { ensureProjectId, useProjects } from "../src/hooks/useProjects";
import { projectsToDesktop, taskToDesktop } from "../src/data/mappers";
import { useRoutines } from "../src/hooks/useRoutines";
import { loadMobileKit, mobilePath, sharedClock } from "./support/mobileKit";
import { renderDataHook } from "./support/renderWithData";
import { plainVaultCipher } from "./support/syncKit";

const START = "2026-10-22T15:00:00.000Z";

describe.runIf(Boolean(mobilePath))("desktop ↔ mobile: todas as entidades", () => {
    let kit;
    let server;
    let phone;
    let desk;
    let deskSync;

    beforeAll(async () => {
        kit = await loadMobileKit();
    });

    /** Liga os dois aparelhos a um servidor novo. `phoneOffsetMs` desloca o relógio do celular. */
    async function connect({ phoneOffsetMs = 0 } = {}) {
        const clock = sharedClock(START);
        server = kit.createFakeSyncServer();
        phone = await kit.openDevice("android", server, { start: START, now: clock.iso(phoneOffsetMs) });
        desk = createDataStore({ persistence: createMemoryPersistence(), vaultCipher: plainVaultCipher, clock: clock.ms() });
        deskSync = createSyncEngine({
            store: desk,
            client: server.client(),
            cipher: await kit.createWebCryptoCipher(),
            deviceId: "desktop",
        });
    }

    /** Uma rodada completa: o que um envia, o outro recebe. */
    async function both() {
        await deskSync.sync();
        await phone.engine.sync();
        await deskSync.sync();
        await phone.engine.sync();
    }

    const hook = (useHook) => renderDataHook(useHook, desk).result;

    beforeEach(async () => {
        await connect();
    });

    it("projetos e subprojetos: criados no celular, renomeados e excluídos no desktop", async () => {
        const work = await phone.projects.create("Trabalho", { color: "#ff0000" });
        const client = await phone.projects.create("Cliente A", { parentId: work.id });
        const task = await phone.tasks.create({ title: "Relatório", projectId: client.id });
        await both();

        const projects = hook(useProjects);
        expect(projects.current.projects).toEqual([
            expect.objectContaining({ id: work.id, label: "Trabalho", color: "#ff0000", subProjects: [{ id: client.id, label: "Cliente A" }] }),
        ]);

        act(() => projects.current.updateProject(work.id, { label: "Trabalho 2" }));
        await both();
        expect((await phone.projects.get(work.id)).name).toBe("Trabalho 2");

        // Excluir no desktop: subprojeto vira lápide e a tarefa vai para a Entrada.
        act(() => projects.current.removeProject(work.id));
        await both();
        expect(await phone.projects.get(work.id)).toBeNull();
        expect(await phone.projects.get(client.id)).toBeNull();
        expect((await phone.tasks.get(task.id)).projectId).toBe("inbox");
    });

    it("projeto excluído no celular: subprojetos somem e as tarefas vão para a Entrada no desktop", async () => {
        const projects = hook(useProjects);
        act(() => projects.current.addProject({ label: "Casa", color: "#00ff00" }));
        const home = projects.current.projects[0];
        act(() => projects.current.addSubProject(home.id, "Reforma"));
        const sub = projects.current.projects[0].subProjects[0];
        desk.write("task", "pintar", { title: "Pintar", projectId: sub.id, status: "todo", priority: "medium" });
        await both();

        await phone.projects.remove(home.id);
        await both();
        expect(desk.get("project", home.id)).toBeNull();
        expect(desk.get("project", sub.id)).toBeNull();
        expect(desk.get("task", "pintar")).toMatchObject({ title: "Pintar", projectId: "inbox" });
        expect(projects.current.projects).toEqual([]);
    });

    it("kanban: pasta do desktop chega com colunas; mover e excluir no celular; excluir a pasta no desktop", async () => {
        const folders = hook(useKanbanFolders);
        let boardId;
        act(() => { boardId = folders.current.createBoard("Tráfego pago", "#123456"); });
        const board = hook(() => useKanbanBoard(boardId));
        const [todo, doing] = board.current.board.columnOrder;
        act(() => board.current.actions.addCard(todo, "Criar campanha"));
        act(() => board.current.actions.addCard(todo, "Revisar orçamento"));
        await both();

        const onPhone = await phone.kanban.getBoard(boardId);
        expect(onPhone.board).toMatchObject({ name: "Tráfego pago", color: "#123456" });
        expect(onPhone.columns.map((column) => column.title)).toEqual(["A fazer", "Fazendo", "Feito"]);
        const campaign = onPhone.columns[0].cards.find((card) => card.title === "Criar campanha");
        expect(campaign).toBeTruthy();

        // Mover no celular chega no desktop.
        await phone.kanban.moveCard(campaign.id, doing, 0);
        await both();
        expect(board.current.board.columns[doing].cardIds).toEqual([campaign.id]);
        expect(board.current.board.columns[todo].cardIds).toHaveLength(1);

        // Excluir a coluna no celular apaga os cartões dela no desktop.
        await phone.kanban.removeColumn(todo);
        await both();
        expect(board.current.board.columnOrder).toHaveLength(2);
        expect(board.current.board.columnOrder[0]).toBe(doing);
        expect(desk.list("kanban_card").map((card) => card.title)).toEqual(["Criar campanha"]);

        // Excluir a pasta no desktop apaga tudo no celular.
        act(() => folders.current.removeBoard(boardId));
        await both();
        expect(await phone.kanban.getBoard(boardId)).toBeNull();
        const leftovers = await phone.db.getAllAsync(
            "SELECT id FROM kanban_columns WHERE board_id = ? AND deleted_at IS NULL UNION ALL SELECT id FROM kanban_cards WHERE board_id = ? AND deleted_at IS NULL",
            [boardId, boardId],
        );
        expect(leftovers).toEqual([]);
        expect(server.records.size).toBeGreaterThan(0);
        expect([...server.records.values()].filter((record) => !record.deleted && record.entity.startsWith("kanban"))).toEqual([]);
    });

    it("anotações: filha criada no celular sobe para o pai quando a mãe é excluída no desktop", async () => {
        const root = await phone.notes.create({ title: "Projetos" });
        const parent = await phone.notes.create({ title: "Viagem", parentId: root.id });
        const child = await phone.notes.create({ title: "Mala", parentId: parent.id });
        await phone.notes.update(child.id, { content: "Levar carregador", color: "blue" });
        await both();

        const notes = hook(useNotes);
        expect(desk.get("note", child.id)).toMatchObject({ title: "Mala", content: "Levar carregador", color: "blue", parentId: parent.id });

        act(() => notes.current.deleteNote(parent.id));
        await both();
        expect(await phone.notes.get(parent.id)).toBeNull();
        expect((await phone.notes.get(child.id)).parentId).toBe(root.id);

        act(() => notes.current.toggleNoteCompletion(child.id));
        await both();
        expect((await phone.notes.get(child.id)).completed).toBe(true);
    });

    it("rotinas: criada no desktop, marcada no celular, editada e excluída", async () => {
        const routines = hook(useRoutines);
        act(() => routines.current.addRoutine({ label: "Beber água", time: "09:00" }));
        const routine = routines.current.routines[0];
        await both();

        expect(await phone.routines.get(routine.id)).toMatchObject({ label: "Beber água", time: "09:00" });
        await phone.routines.toggleDone(routine.id, "2026-10-22");
        await both();
        expect(routines.current.routines[0].completedDates).toEqual(["2026-10-22"]);

        await phone.routines.update(routine.id, { label: "Beber 2 L de água", time: "08:30" });
        await both();
        expect(routines.current.routines[0]).toMatchObject({ label: "Beber 2 L de água", time: "08:30", completedDates: ["2026-10-22"] });

        act(() => routines.current.deleteRoutine(routine.id));
        await both();
        expect(await phone.routines.get(routine.id)).toBeNull();
    });

    it("perfil: a última edição vale nos dois aparelhos", async () => {
        await phone.profile.update({ name: "Ana", email: "ana@exemplo.com" });
        await both();
        expect(desk.get("profile", "me")).toMatchObject({ name: "Ana", email: "ana@exemplo.com" });

        desk.write("profile", "me", { name: "Ana Souza", email: "ana@exemplo.com" });
        await both();
        expect(await phone.profile.get()).toEqual({ name: "Ana Souza", email: "ana@exemplo.com" });
    });

    it("tarefas: campos que só o desktop mostra sobrevivem a edições no celular", async () => {
        desk.write("task", "t1", {
            title: "Planejar sprint",
            projectId: "inbox",
            status: "todo",
            priority: "high",
            dueDate: "2026-10-23",
            dueTime: "14:30",
            tags: ["trabalho"],
            subtasks: [{ title: "Listar bugs", completed: true }],
            estimatedDuration: 45,
            reminder: "2026-10-23T17:00:00.000Z",
            assignee: { name: "Bia" },
        });
        await both();

        const onPhone = await phone.tasks.get("t1");
        expect(onPhone).toMatchObject({ title: "Planejar sprint", priority: "high", dueDate: "2026-10-23", dueTime: "14:30" });

        await phone.tasks.update("t1", { title: "Planejar sprint 42", priority: "urgent" });
        await phone.tasks.setDone("t1", true);
        await both();
        expect(desk.get("task", "t1")).toMatchObject({
            title: "Planejar sprint 42",
            priority: "urgent",
            status: "done",
            tags: ["trabalho"],
            subtasks: [{ title: "Listar bugs", completed: true }],
            estimatedDuration: 45,
            reminder: "2026-10-23T17:00:00.000Z",
            assignee: { name: "Bia" },
        });
        expect(desk.get("task", "t1").completedAt).toEqual(expect.any(String));
    });

    it("Ideias de Produto criado nos dois apps sem conexão vira um projeto só", async () => {
        // Desktop: ideia pela entrada rápida (o rótulo vira o projeto, com o id fixo).
        const deskIdeas = ensureProjectId(desk, "Ideias de Produto");
        desk.write("task", "ideia-desktop", { title: "Ideia do desktop", projectId: deskIdeas, status: "todo", priority: "medium" });
        // Celular: o mesmo que a tela Ideias de Produto faz quando o projeto não existe.
        const phoneIdeas = await phone.projects.create(kit.PRODUCT_IDEAS_PROJECT_NAME, { id: kit.PRODUCT_IDEAS_PROJECT_ID });
        await phone.tasks.create({ title: "Ideia do celular", projectId: phoneIdeas.id });
        await both();

        const roots = projectsToDesktop(desk.list("project")).filter((project) => project.label === "Ideias de Produto");
        expect(roots).toHaveLength(1);
        const byId = new Map(desk.list("project").map((project) => [project.id, project]));
        const ideasOnDesktop = desk.list("task").map((task) => taskToDesktop(task, byId)).filter((task) => task.project === "Ideias de Produto");
        expect(ideasOnDesktop.map((task) => task.title).sort()).toEqual(["Ideia do celular", "Ideia do desktop"]);

        const onPhone = kit.findProductIdeasProject(await phone.projects.list());
        const phoneTasks = (await phone.tasks.list()).filter((task) => task.projectId === onPhone.id).map((task) => task.title).sort();
        expect(phoneTasks).toEqual(["Ideia do celular", "Ideia do desktop"]);

        // Excluído no desktop e recriado no celular: o mesmo registro volta, sem colidir.
        const projects = hook(useProjects);
        act(() => projects.current.removeProject(deskIdeas));
        await both();
        const again = await phone.projects.create(kit.PRODUCT_IDEAS_PROJECT_NAME, { id: kit.PRODUCT_IDEAS_PROJECT_ID });
        await both();
        expect(again.id).toBe(deskIdeas);
        expect(desk.get("project", deskIdeas)).toMatchObject({ name: "Ideias de Produto" });
    });

    it("campos desconhecidos (de uma versão futura) sobrevivem em toda entidade", async () => {
        const project = await phone.projects.create("Futuro");
        const board = await phone.kanban.createBoard("Pasta");
        const detail = await phone.kanban.getBoard(board.id);
        const column = detail.columns[0];
        const card = await phone.kanban.addCard(column.id, "Cartão");
        const note = await phone.notes.create({ title: "Nota" });
        const routine = await phone.routines.create({ label: "Rotina", time: "07:00" });
        await phone.profile.update({ name: "Eu", email: "" });
        await both();

        const records = [
            ["project", project.id],
            ["kanban_board", board.id],
            ["kanban_column", column.id],
            ["kanban_card", card.id],
            ["note", note.id],
            ["routine", routine.id],
            ["profile", "me"],
        ];
        for (const [entity, id] of records) desk.write(entity, id, { futureField: `extra-${entity}` });
        await both();

        await phone.projects.update(project.id, { name: "Futuro 2" });
        await phone.kanban.updateBoard(board.id, { name: "Pasta 2" });
        await phone.kanban.renameColumn(column.id, "Coluna 2");
        await phone.kanban.updateCard(card.id, { title: "Cartão 2" });
        await phone.notes.update(note.id, { title: "Nota 2" });
        await phone.routines.update(routine.id, { label: "Rotina 2" });
        await phone.profile.update({ name: "Eu 2", email: "" });
        await both();

        for (const [entity, id] of records) {
            expect(desk.get(entity, id), entity).toMatchObject({ futureField: `extra-${entity}` });
        }
        expect(desk.get("project", project.id).name).toBe("Futuro 2");
        expect(desk.get("profile", "me").name).toBe("Eu 2");
    });

    describe("celular com o relógio 5 minutos atrasado", () => {
        const FIVE_MINUTES = 5 * 60 * 1000;

        beforeEach(async () => {
            await connect({ phoneOffsetMs: -FIVE_MINUTES });
        });

        // A regra é "a edição mais recente vence". Uma edição feita no celular
        // depois de receber a versão do desktop é mais recente que ela, mesmo
        // que o relógio do celular esteja atrasado: não pode ser descartada.
        it.each([
            ["task", async () => {
                desk.write("task", "x", { title: "Do desktop", projectId: "inbox", status: "todo", priority: "medium" });
                await both();
                await phone.tasks.update("x", { title: "Do celular" });
                return () => desk.get("task", "x").title;
            }],
            ["project", async () => {
                desk.write("project", "p", { name: "Do desktop", color: null, parentId: null, position: 1 });
                await both();
                await phone.projects.update("p", { name: "Do celular" });
                return () => desk.get("project", "p").name;
            }],
            ["kanban_board", async () => {
                desk.write("kanban_board", "b", { name: "Do desktop", color: null, position: 1 });
                await both();
                await phone.kanban.updateBoard("b", { name: "Do celular" });
                return () => desk.get("kanban_board", "b").name;
            }],
            ["kanban_column", async () => {
                desk.write("kanban_board", "b", { name: "Pasta", color: null, position: 1 });
                desk.write("kanban_column", "c", { boardId: "b", title: "Do desktop", position: 1 });
                await both();
                await phone.kanban.renameColumn("c", "Do celular");
                return () => desk.get("kanban_column", "c").title;
            }],
            ["kanban_card", async () => {
                desk.write("kanban_board", "b", { name: "Pasta", color: null, position: 1 });
                desk.write("kanban_column", "c", { boardId: "b", title: "Coluna", position: 1 });
                desk.write("kanban_card", "k", { boardId: "b", columnId: "c", title: "Do desktop", description: "", color: null, position: 1 });
                await both();
                await phone.kanban.updateCard("k", { title: "Do celular" });
                return () => desk.get("kanban_card", "k").title;
            }],
            ["note", async () => {
                desk.write("note", "n", { title: "Do desktop", content: "", color: "gray", completed: false, parentId: null, position: 1 });
                await both();
                await phone.notes.update("n", { title: "Do celular" });
                return () => desk.get("note", "n").title;
            }],
            ["routine", async () => {
                desk.write("routine", "r", { label: "Do desktop", time: "08:00", icon: "Sun", color: "text-amber-400", streak: 0, aiAdjusted: false, completedDates: [] });
                await both();
                await phone.routines.update("r", { label: "Do celular" });
                return () => desk.get("routine", "r").label;
            }],
            ["profile", async () => {
                desk.write("profile", "me", { name: "Do desktop", email: "" });
                await both();
                await phone.profile.update({ name: "Do celular", email: "" });
                return () => desk.get("profile", "me").name;
            }],
        ])("%s: a edição feita depois no celular vence", async (_entity, scenario) => {
            const readOnDesktop = await scenario();
            await both();
            expect(readOnDesktop()).toBe("Do celular");
        });

        it("excluir no celular depois de receber a edição do desktop não ressuscita o registro", async () => {
            desk.write("note", "n", { title: "Do desktop", content: "", color: "gray", completed: false, parentId: null, position: 1 });
            await both();
            await phone.notes.remove("n");
            await both();
            expect(desk.get("note", "n")).toBeNull();
            expect(await phone.notes.get("n")).toBeNull();
        });
    });
});
