import {act, fireEvent, render, screen} from '@testing-library/react';
import {invoke} from '@tauri-apps/api/core';
import {MemoryRouter} from 'react-router-dom';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import {DatabaseContext, type DatabaseContextType} from '@/contexts/DatabaseContext';
import type {EditorContextType} from '@/contexts/EditorContext';
import {EditorProvider} from '@/contexts/EditorProvider';
import {TabularisClientContext} from '@/contexts/TabularisClientContext';
import {useEditor} from '@/hooks/useEditor';
import {ProductionGuardContext} from '@/hooks/useProductionGuard';
import {Editor} from '@/pages/Editor';
import type {QueryResult, Tab} from '@/types/editor';
import {serializePkKey} from '@/utils/dataGrid';

const mocks = vi.hoisted(() => ({
    grid: {} as {onCopyAllRows: () => Promise<void>},
    handlers: new Map<string, Set<(payload: unknown) => void>>(),
    showToast: vi.fn(),
    askProduction: vi.fn(async () => true),
    openRoute: vi.fn(async (_request: {route: string}) => {}),
    drivers: {allDrivers: [], installedPlugins: []},
    settings: {settings: {resultPageSize: 1}},
}));
const platform = vi.hoisted(() => ({
    negotiation: {environment: 'tauri'},
    supports: () => true,
    chooseSaveTarget: async () => ({kind: 'path', reference: '/tmp/result.csv'}),
    openRoute: mocks.openRoute,
    closeRoute: async () => {},
    subscribeRouteEvent: async (event: string, handler: (payload: unknown) => void) => {
        const handlers = mocks.handlers.get(event) ?? new Set();
        mocks.handlers.set(event, handlers.add(handler));
        return () => void handlers.delete(handler);
    },
    publishRouteEvent: async () => {},
}));
vi.mock('lucide-react', async (importOriginal) => await importOriginal());
vi.mock('@/hooks/usePlatformCapabilities', () => ({usePlatformCapabilities: () => platform}));
vi.mock('@/hooks/useDrivers', () => ({useDrivers: () => mocks.drivers}));
vi.mock('@/hooks/useConnectionLayoutContext', () => ({
    useConnectionLayoutContext: () => ({explorerConnectionId: null}),
}));
vi.mock('@/hooks/useSettings', () => ({useSettings: () => mocks.settings}));
vi.mock('@/hooks/useSavedQueries', () => ({useSavedQueries: () => ({saveQuery: vi.fn()})}));
vi.mock('@/hooks/useQueryHistory', () => ({useQueryHistory: () => ({addEntry: vi.fn()})}));
vi.mock('@/hooks/useKeybindings', () => ({
    useKeybindings: () => ({
        matchesShortcut: (e: KeyboardEvent, id: string) => e.key === id,
        isMac: true,
    }),
}));
vi.mock('@/hooks/useAlert', () => ({useAlert: () => ({showAlert: vi.fn()})}));
vi.mock('@/hooks/useToast', () => ({useToast: () => ({showToast: mocks.showToast})}));
vi.mock('@/hooks/useSqlAutocompleteRegistration', () => ({
    useSqlAutocompleteRegistration: vi.fn(),
}));
vi.mock('@/hooks/useEditorTheme', () => ({useEditorTheme: () => ({id: 'test'})}));
vi.mock('@/utils/queryNotification', () => ({notifyQueryFinished: vi.fn()}));
vi.mock('@/components/layout/CommandPaletteScopeBridge', () => ({
    CommandPaletteScopeBridge: () => null,
}));
vi.mock('@/components/ui/SqlEditorWrapper', () => ({SqlEditorWrapper: () => null}));
vi.mock('@/components/ui/DataGrid', () => ({
    DataGrid: (props: {onCopyAllRows: () => Promise<void>}) => {
        Object.assign(mocks.grid, props);
        return null;
    },
}));
vi.mock('@/components/modals/QuerySelectionModal', () => ({
    QuerySelectionModal: (props: {
        isOpen: boolean;
        queries: string[];
        onSelect: (query: string) => void;
        onRunAll: (queries: string[]) => void;
    }) =>
        props.isOpen ? (
            <>
                <button onClick={() => props.onRunAll(props.queries)}>Pick all</button>
                {props.queries.map((q) => (
                    <button key={q} onClick={() => props.onSelect(q)}>{`Pick ${q}`}</button>
                ))}
            </>
        ) : null,
}));

const READ = 'SELECT * FROM users';
const WRITE = 'DELETE FROM logs WHERE id < 9';
const RETURNING = 'DELETE FROM users WHERE id < 9 RETURNING *';

const client = {
    call: (command: string, args: Record<string, unknown>) => invoke(command, args),
    subscribe: async () => () => {},
};
const database = {
    activeConnectionId: 'conn-1',
    openConnectionIds: ['conn-1'],
    connections: [{id: 'conn-1', name: 'Conn', params: {driver: 'postgres', database: 'shop'}}],
    connectionDataMap: {},
    activeDriver: 'postgres',
    activeSchema: 'public',
    activeCapabilities: {schemas: true, sql_dialect: 'postgres', identifier_quote: '"'},
    activeDatabaseName: 'shop',
    tables: [],
    views: [],
    materializedViews: [],
    selectedDatabases: [],
    getConnectionData: () => undefined,
} as unknown as DatabaseContextType;

const page = (values: unknown[], number = 1, total: number | null = 9) =>
    ({
        columns: ['id'],
        rows: values.map((value) => [value]),
        affected_rows: 0,
        pagination: {page: number, page_size: 1, total_rows: total, has_more: number < 3},
    }) as QueryResult;

type Answers = Record<string, (args: Record<string, unknown>) => unknown>;
const answer = (over: Answers = {}) =>
    vi.mocked(invoke).mockImplementation(async (command, args) => {
        const request = args as Record<string, unknown>;
        if (over[command]) return over[command](request);
        if (command === 'execute_query') return page([1], request.page as number);
        if (command === 'get_columns' || command === 'get_foreign_keys') return [];
        return command === 'count_query' ? 1 : null;
    });

/** Every statement sent to the backend. */
const sent = () =>
    vi
        .mocked(invoke)
        .mock.calls.flatMap(([command, args]) =>
            command === 'add_query_history_entry'
                ? []
                : ((args as {query?: string} | undefined)?.query ?? []),
        );
const toasts = () => mocks.showToast.mock.calls.map(([message]) => message);

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 20))));
const click = (element: HTMLElement) => act(async () => void fireEvent.click(element));
const press = async (key: string) => {
    await act(async () => void fireEvent.keyDown(document.body, {key}));
    await settle();
};

/** The real Editor in the real EditorProvider; it can be left and reopened. */
async function openEditor(query: string) {
    const holder = {} as {editor: EditorContextType};
    const Capture = () => {
        holder.editor = useEditor();
        return null;
    };
    const tree = (isShown: boolean) => (
        <MemoryRouter>
            <TabularisClientContext.Provider value={client as never}>
                <DatabaseContext.Provider value={database}>
                    <ProductionGuardContext.Provider value={mocks.askProduction as never}>
                        <EditorProvider>
                            <Capture />
                            {isShown && <Editor />}
                        </EditorProvider>
                    </ProductionGuardContext.Provider>
                </DatabaseContext.Provider>
            </TabularisClientContext.Provider>
        </MemoryRouter>
    );
    const {rerender} = render(tree(false));
    await settle();
    const {id} = holder.editor.tabs[0];
    await act(async () => holder.editor.updateTab(id, {query}));
    await act(async () => rerender(tree(true)));
    await settle();
    return {
        tab: () => holder.editor.tabs.find((tab) => tab.id === id)!,
        update: (partial: Partial<Tab>) => act(async () => holder.editor.updateTab(id, partial)),
        leave: () => act(async () => rerender(tree(false))),
        reopen: async () => {
            await act(async () => rerender(tree(true)));
            await settle();
        },
    };
}

async function run(query: string, pick?: string) {
    const editor = await openEditor(query);
    await click(screen.getByTitle(/editor\.run/));
    if (pick) await click(screen.getByText(pick));
    await settle();
    vi.mocked(invoke).mockClear();
    mocks.showToast.mockClear();
    return editor;
}

const detachedWindow = async () => {
    await click(screen.getByTitle('editor.results.detach'));
    const {route} = mocks.openRoute.mock.calls[0][0];
    const sessionId = new URL(route, 'http://x').searchParams.get('session')!;
    const event = [...mocks.handlers.keys()].find((name) => name.includes('action'))!;
    return async (action: unknown) => {
        await act(async () => mocks.handlers.get(event)?.forEach((h) => h({sessionId, action})));
        await settle();
    };
};

const repeats: [string, () => Promise<unknown>][] = [
    ['Cmd+R', () => press('refresh_table')],
    ['the next page', () => press('next_page')],
    ['copying all rows', () => act(async () => mocks.grid.onCopyAllRows())],
    [
        'an export',
        async () => {
            await click(screen.getByTitle('editor.export'));
            await click(screen.getByRole('menuitem', {name: /CSV/}));
            await settle();
        },
    ],
];

beforeEach(() => {
    mocks.handlers.clear();
    mocks.openRoute.mockClear();
    mocks.showToast.mockClear();
    vi.mocked(invoke).mockReset();
    answer();
});

describe('Editor repeating a result', () => {
    it.each(repeats)('sends only the statement that was run for %s', async (_name, repeat) => {
        await run(`${WRITE}; ${READ}`, `Pick ${READ}`);
        await repeat();
        expect(new Set(sent())).toEqual(new Set([READ]));
    });

    it.each(repeats)('still knows it after the editor was left for %s', async (_name, repeat) => {
        const editor = await run(`${WRITE}; ${READ}`, `Pick ${READ}`);
        await editor.leave();
        await editor.reopen();
        vi.mocked(invoke).mockClear();
        await repeat();
        expect(new Set(sent())).toEqual(new Set([READ]));
    });

    it.each(repeats)('never repeats a write for %s', async (_name, repeat) => {
        const editor = await run(RETURNING);
        // Cmd+R acts on results that show a table.
        await editor.update({activeTable: 'users'});
        await repeat();
        expect(sent()).toEqual([]);
        expect(toasts()).toEqual(['editor.notRepeated']);
    });

    it('counts the rows of the statement that was run', async () => {
        answer({execute_query: () => page([1], 1, null)});
        const editor = await run(`${WRITE}; ${READ}`, `Pick ${READ}`);
        await editor.leave();
        await editor.reopen();
        vi.mocked(invoke).mockClear();
        await click(screen.getByTitle('editor.loadRowCount'));
        expect(sent()).toEqual([READ]);
    });

    it('pages a detached window with the statement that was run', async () => {
        await run(`${WRITE}; ${READ}`, `Pick ${READ}`);
        const send = await detachedWindow();
        await send({type: 'run-query-page', page: 2});
        expect(sent()).toEqual([READ]);
    });

    it('does not save an edit twice when its refresh is refused', async () => {
        const editor = await run(RETURNING);
        answer({update_record: () => 1});
        const key = serializePkKey({id: 1});
        await editor.update({
            activeTable: 'users',
            pkColumns: ['id'],
            pendingChanges: {[key]: {pkOriginalValue: {id: 1}, changes: {name: 'x'}}},
        });
        await press('save_grid_changes');
        const updates = () =>
            vi.mocked(invoke).mock.calls.filter(([command]) => /update_record/.test(command));
        expect(updates()).toHaveLength(1);
        expect(sent()).not.toContain(RETURNING);
        expect(editor.tab().isLoading).toBe(false);
        expect(editor.tab().pendingChanges).toBeUndefined();

        await press('save_grid_changes');
        expect(updates()).toHaveLength(1);
    });

    it('asks for a new run after a statement of a script failed', async () => {
        const missing = 'SELECT * FROM missing';
        await run(`${READ}; ${missing}; ${WRITE}`, `Pick ${READ}`);
        answer({execute_query: () => Promise.reject(new Error('no such table'))});
        await click(screen.getByTitle(/editor\.run/));
        await click(screen.getByText(`Pick ${missing}`));
        await settle();
        vi.mocked(invoke).mockClear();
        await press('refresh_table');
        expect(sent()).toEqual([]);
        expect(toasts()).toEqual(['editor.runAgainFirst']);
    });
});

describe('Editor results of a script', () => {
    /** Without the rows saved with a result, its pages have to be fetched. */
    const script = async (queries: string[]) => {
        answer({
            execute_query_batch: () =>
                queries.map((query) => ({
                    result: page([query]),
                    error: null,
                    execution_time_ms: 1,
                })),
        });
        const editor = await run(queries.join('; '), 'Pick all');
        await editor.update({
            results: editor.tab().results!.map((entry) => ({...entry, snapshot: undefined})),
        });
        return editor;
    };

    it('does not page a result by repeating a write', async () => {
        const editor = await script([READ, RETURNING]);
        const [, write] = editor.tab().results!;
        const send = await detachedWindow();
        vi.mocked(invoke).mockClear();
        await send({type: 'page-change', entryId: write.id, page: 2});
        expect(sent()).toEqual([]);
        expect(toasts()).toEqual(['editor.notRepeated']);
    });

    it('asks before Re-run repeats a write on production', async () => {
        const [connection] = database.connections;
        connection.environment = 'production';
        const editor = await script([READ, WRITE]);
        const [, write] = editor.tab().results!;
        const send = await detachedWindow();
        vi.mocked(invoke).mockClear();
        mocks.askProduction.mockClear();

        mocks.askProduction.mockResolvedValueOnce(false);
        await send({type: 'rerun-entry', entryId: write.id});
        expect(mocks.askProduction).toHaveBeenCalledOnce();
        expect(sent()).toEqual([]);

        await send({type: 'rerun-entry', entryId: write.id});
        expect(sent()).toEqual([WRITE]);
        delete connection.environment;
    });

    it('changes only its own result when it arrives after the editor was left', async () => {
        const editor = await script(['SELECT 1', 'SELECT 2']);
        let finish = (_: QueryResult) => {};
        answer({execute_query: () => new Promise((resolve) => (finish = resolve as never))});
        await editor.update({activeResultId: editor.tab().results![1].id});
        await click(screen.getAllByTitle('editor.multiResult.rerun')[1]);
        await editor.leave();
        await editor.update({
            results: editor
                .tab()
                .results!.map((entry, i) => (i === 0 ? {...entry, label: 'renamed'} : entry)),
        });

        await act(async () => finish(page(['late'])));
        await settle();

        expect(editor.tab().results!.map((r) => [r.label, r.result?.rows])).toEqual([
            ['renamed', [['SELECT 1']]],
            [undefined, [['late']]],
        ]);
    });
});

it('keeps newer rows when a row count arrives after the editor was left', async () => {
    let finish = (_: number) => {};
    answer({
        execute_query: () => page([1], 1, null),
        count_query: () => new Promise((resolve) => (finish = resolve as never)),
    });
    const editor = await run(READ);
    await click(screen.getByTitle('editor.loadRowCount'));
    await editor.leave();
    await editor.update({result: page(['newer'], 1, null)});
    await act(async () => finish(42));
    await settle();
    expect(editor.tab().result?.rows).toEqual([['newer']]);
    expect(editor.tab().result?.pagination?.total_rows).toBe(42);
});
