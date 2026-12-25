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
    showAlert: vi.fn(),
    drivers: {allDrivers: [], installedPlugins: []},
    settings: {settings: {resultPageSize: 100}},
}));
const platform = vi.hoisted(() => ({
    negotiation: {environment: 'tauri'},
    supports: () => true,
    subscribeRouteEvent: async () => () => {},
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
vi.mock('@/hooks/useAlert', () => ({useAlert: () => ({showAlert: mocks.showAlert})}));
vi.mock('@/hooks/useToast', () => ({useToast: () => ({showToast: vi.fn()})}));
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

const client = {
    call: (command: string, args: Record<string, unknown>) => invoke(command, args),
    subscribe: async () => () => {},
};
const connection = (over: object) =>
    ({
        activeConnectionId: 'conn-1',
        openConnectionIds: ['conn-1'],
        connections: [{id: 'conn-1', name: 'Conn', params: {driver: 'postgres', database: 'app'}}],
        connectionDataMap: {},
        activeDriver: 'postgres',
        activeSchema: 'shop',
        activeCapabilities: {schemas: true, sql_dialect: 'postgres', identifier_quote: '"'},
        activeDatabaseName: 'app',
        tables: [],
        views: [],
        materializedViews: [],
        selectedDatabases: [],
        getConnectionData: () => undefined,
        ...over,
    }) as unknown as DatabaseContextType;

type Args = Record<string, unknown>;
type Answers = Record<string, (args: Args) => unknown>;
const answer = (over: Answers = {}) =>
    vi.mocked(invoke).mockImplementation(async (command, args) => {
        if (over[command]) return over[command](args as Args);
        if (command === 'execute_query') {
            const result: QueryResult = {
                columns: ['id', 'name'],
                rows: [[1, 'a']],
                affected_rows: 0,
            };
            return result;
        }
        if (command === 'get_columns') {
            return ['id', 'parent_id', 'name'].map((name) => ({
                name,
                data_type: 'text',
                is_pk: name === 'id',
                is_nullable: true,
                is_auto_increment: false,
            }));
        }
        if (command === 'update_record' || command === 'delete_record') return 1;
        return command === 'get_foreign_keys' ? [] : null;
    });
const calls = (command: string) =>
    vi
        .mocked(invoke)
        .mock.calls.filter(([name]) => name === command)
        .map(([, args]) => args as Args);

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 20))));
const save = async () => {
    await act(async () => void fireEvent.keyDown(document.body, {key: 'save_grid_changes'}));
    await settle();
};

/** The real Editor in the real EditorProvider, after running `query`. */
async function run(query: string, database = connection({})) {
    const holder = {} as {editor: EditorContextType};
    const Capture = () => {
        holder.editor = useEditor();
        return null;
    };
    const tree = (value: DatabaseContextType) => (
        <MemoryRouter>
            <TabularisClientContext.Provider value={client as never}>
                <DatabaseContext.Provider value={value}>
                    <ProductionGuardContext.Provider value={(async () => true) as never}>
                        <EditorProvider>
                            <Capture />
                            <Editor />
                        </EditorProvider>
                    </ProductionGuardContext.Provider>
                </DatabaseContext.Provider>
            </TabularisClientContext.Provider>
        </MemoryRouter>
    );
    const {rerender} = render(tree(database));
    await settle();
    const {id} = holder.editor.tabs[0];
    const editor = {
        tab: () => holder.editor.tabs.find((tab) => tab.id === id)!,
        update: (partial: Partial<Tab>) => act(async () => holder.editor.updateTab(id, partial)),
        switchTo: async (value: DatabaseContextType) => {
            await act(async () => rerender(tree(value)));
            await settle();
        },
        run: async (sql: string) => {
            await act(async () => holder.editor.updateTab(id, {query: sql}));
            await act(async () => void fireEvent.click(screen.getByTitle(/editor\.run/)));
            await settle();
        },
    };
    await editor.run(query);
    return editor;
}

const key = serializePkKey({id: 1});
const renamed = {[key]: {pkOriginalValue: {id: 1}, changes: {name: 'b'}}};

beforeEach(() => {
    vi.mocked(invoke).mockReset();
    mocks.showAlert.mockClear();
    answer();
});

describe('what a console result can be saved to', () => {
    it('writes an edit of plain columns to their table', async () => {
        const editor = await run('SELECT id, name FROM categories');
        await editor.update({pendingChanges: renamed});
        await save();
        expect(calls('update_record')).toMatchObject([
            {table: 'categories', pkMap: {id: 1}, colName: 'name', newVal: 'b'},
        ]);
    });

    it('is read-only when another column is shown under the name of the key', async () => {
        const editor = await run('SELECT parent_id AS id, name FROM categories');
        expect(editor.tab().activeTable).toBeNull();
        await editor.update({pendingChanges: renamed, pendingDeletions: {[key]: {id: 1}}});
        await save();
        expect(calls('update_record')).toEqual([]);
        expect(calls('delete_record')).toEqual([]);
    });

    it('is read-only when the columns of its table cannot be read', async () => {
        answer({get_columns: () => Promise.reject(new Error('timeout'))});
        const editor = await run('SELECT id, name FROM categories');
        expect(editor.tab().activeTable).toBeNull();
    });

    it.each([
        ['the table it names', 'shop', 'id', 'categories'],
        ['another database, after a typed USE', 'archive', 'id', null],
        ['another column under the name of the key', 'shop', 'parent_id', null],
    ])('trusts the origin the driver reports: %s', async (_name, schema, column, table) => {
        const source = (name: string) => ({schema, table: 'categories', column: name});
        answer({
            execute_query: () => ({
                columns: ['id', 'name'],
                rows: [[1, 'a']],
                affected_rows: 0,
                column_sources: [source(column), source('name')],
            }),
        });
        const editor = await run('SELECT id, name FROM categories');
        expect(editor.tab().activeTable).toBe(table);
    });

    it('goes to the schema it was read from after another one was clicked', async () => {
        const editor = await run('SELECT id, name FROM categories');
        await editor.switchTo(connection({activeSchema: 'archive'}));
        await editor.update({pendingChanges: renamed});
        await save();
        expect(calls('update_record')).toMatchObject([{table: 'categories', schema: 'shop'}]);
        await act(async () => mocks.grid.onCopyAllRows());
        const reads = calls('execute_query').map(({schema}) => schema);
        expect(reads.length).toBeGreaterThan(2);
        expect(new Set(reads)).toEqual(new Set(['shop']));

        await editor.run('SELECT id, name FROM categories');
        await editor.update({pendingChanges: renamed});
        await save();
        expect(calls('update_record').at(-1)).toMatchObject({schema: 'archive'});
    });

    it('goes to the database it was read from after another one was picked', async () => {
        const mysql = connection({
            activeSchema: null,
            activeDriver: 'mysql',
            activeCapabilities: {
                schemas: false,
                file_based: false,
                folder_based: false,
                sql_dialect: 'mysql',
            },
            activeDatabaseName: 'shop',
            selectedDatabases: ['shop', 'archive'],
        });
        const editor = await run('SELECT id, name FROM categories', mysql);
        await editor.update({schema: 'archive', pendingChanges: renamed});
        await save();
        expect(calls('update_record')).toMatchObject([{database: 'shop'}]);
    });

    it('keeps only what failed pending, so saving again repeats nothing', async () => {
        const insertion = (tempId: string, id: string) => ({
            [tempId]: {tempId, data: {id, name: 'n'}, displayIndex: 0},
        });
        const editor = await run('SELECT id, name FROM categories');
        answer({
            insert_record: (args) => {
                if ((args.data as Args).id === 'taken') throw new Error('duplicate key');
                return 1;
            },
        });
        await editor.update({
            pendingInsertions: {...insertion('a', 'free'), ...insertion('b', 'taken')},
            pendingChanges: renamed,
        });
        await save();
        expect(calls('insert_record')).toHaveLength(2);
        expect(calls('update_record')).toHaveLength(1);
        expect(Object.keys(editor.tab().pendingInsertions ?? {})).toEqual(['b']);
        expect(editor.tab().pendingChanges).toBeUndefined();
        expect(mocks.showAlert.mock.calls[0][0]).toContain('duplicate key');

        await save();
        const inserted = calls('insert_record').map(({data}) => (data as Args).id);
        expect(inserted.filter((id) => id === 'free')).toHaveLength(1);
    });

    it('sends a new row once when the save is asked for twice', async () => {
        const editor = await run('SELECT id, name FROM categories');
        let finish = (_affected: number) => {};
        answer({insert_record: () => new Promise<number>((resolve) => (finish = resolve))});
        const row = {tempId: 'a', data: {id: 'new', name: 'n'}, displayIndex: 0};
        await editor.update({pendingInsertions: {a: row}});
        await save();
        await save();
        expect(calls('insert_record')).toHaveLength(1);
        await act(async () => finish(1));
        await settle();
        expect(editor.tab().pendingInsertions).toBeUndefined();
    });

    it('keeps only the columns that were not written of a row', async () => {
        const editor = await run('SELECT id, name FROM categories');
        answer({
            update_record: ({colName}) => {
                if (colName === 'id') throw new Error('duplicate key');
                return 1;
            },
        });
        const changes = {id: 2, name: 'b'};
        await editor.update({pendingChanges: {[key]: {pkOriginalValue: {id: 1}, changes}}});
        await save();
        expect(editor.tab().pendingChanges?.[key].changes).toEqual({id: 2});
    });

    it('keeps an edit made while the save runs', async () => {
        const editor = await run('SELECT id, name FROM categories');
        let finish = (_affected: number) => {};
        answer({update_record: () => new Promise<number>((resolve) => (finish = resolve))});
        await editor.update({pendingChanges: renamed});
        await save();
        const later = {[key]: {pkOriginalValue: {id: 1}, changes: {name: 'c'}}};
        await editor.update({pendingChanges: later});
        await act(async () => finish(1));
        await settle();
        expect(editor.tab().pendingChanges).toEqual(later);
    });

    it('does not use the key of the previous statement while the next one loads', async () => {
        const editor = await run('SELECT id, name FROM categories');
        expect(editor.tab().pkColumns).toEqual(['id']);
        answer({get_columns: () => new Promise(() => {})});
        await editor.run('SELECT parent_id AS id, name FROM categories');
        await editor.update({pendingDeletions: {[key]: {id: 1}}});
        await save();
        expect(calls('delete_record')).toEqual([]);
    });
});
