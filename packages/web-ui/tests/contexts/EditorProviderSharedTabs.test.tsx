import type {ReactNode} from 'react';
import {act, render, renderHook} from '@testing-library/react';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import {DatabaseContext, type DatabaseContextType} from '@/contexts/DatabaseContext';
import {ConnectionEditorProvider, EditorProvider} from '@/contexts/EditorProvider';
import {useEditor} from '@/hooks/useEditor';
import {getNotebookState, loadNotebook} from '@/utils/notebookStore';

const {call} = vi.hoisted(() => ({call: vi.fn()}));
type Handler = (payload: {connectionId: string}) => void;
const handlers = vi.hoisted(() => new Map<string, Handler>());
const client = vi.hoisted(() => ({
    call: (...args: unknown[]) => call(...args),
    subscribe: (event: string, handler: Handler) => {
        handlers.set(event, handler);
        return Promise.resolve(() => undefined);
    },
}));
vi.mock('@/hooks/useTabularisClient', () => ({useTabularisClient: () => client}));

const storedTab = (id: string, query = '') => ({
    id,
    title: id,
    type: 'console',
    query,
    page: 1,
    activeTable: null,
    pkColumns: null,
    connectionId: 'conn-1',
});
type StoredTab = ReturnType<typeof storedTab> & {notebookId?: string};
let stored: StoredTab[];

const result = {columns: ['id'], rows: [[1]], affected_rows: 0};
const saves = () =>
    call.mock.calls
        .filter(([command]) => command === 'save_editor_preferences')
        .map(([, args]) => args as {connectionId: string; preferences: {tabs: StoredTab[]}});
const released = () =>
    call.mock.calls
        .filter(([command]) => command === 'release_query_session')
        .map(([, args]) => (args as {sessionId: string}).sessionId);

const databaseContext = (activeConnectionId: string | null, openConnectionIds: string[]) =>
    ({activeConnectionId, openConnectionIds}) as unknown as DatabaseContextType;

beforeEach(() => {
    call.mockReset();
    call.mockImplementation(async (command: string, args?: {connectionId?: string}) =>
        command === 'load_editor_preferences' && args?.connectionId === 'conn-1'
            ? {tabs: stored, active_tab_id: stored[0]?.id ?? null}
            : null,
    );
});

describe('EditorProvider when a connection is opened again', () => {
    function renderEditor() {
        let database = databaseContext(null, ['conn-1', 'conn-2']);
        const wrapper = ({children}: {children: ReactNode}) => (
            <DatabaseContext.Provider value={database}>
                <EditorProvider>{children}</EditorProvider>
            </DatabaseContext.Provider>
        );
        const editor = renderHook(() => useEditor(), {wrapper});
        return {
            result: editor.result,
            show: async (active: string | null, open = ['conn-1', 'conn-2']) => {
                database = databaseContext(active, open);
                await act(async () => editor.rerender());
            },
        };
    }

    it('saves a connection only once its tabs have loaded', async () => {
        stored = [storedTab('a')];
        const {result, show} = renderEditor();
        await show('conn-1');
        expect(result.current.tabs.map((t) => t.id)).toEqual(['a']);
        expect(saves().map((save) => save.preferences.tabs.length)).toEqual([1]);
    });

    it('loads the tabs again but keeps the results of unchanged ones', async () => {
        stored = [storedTab('a'), storedTab('b'), storedTab('c', 'SELECT 1')];
        const {result: editor, show} = renderEditor();
        await show('conn-1');
        act(() => editor.current.updateTab('c', {result}));

        await show('conn-2', ['conn-2']);
        stored = [storedTab('b', 'edited elsewhere'), storedTab('c', 'SELECT 1'), storedTab('d')];
        await show('conn-1', ['conn-2', 'conn-1']);

        expect(editor.current.tabs.map((t) => t.id)).toEqual(['b', 'c', 'd']);
        expect(editor.current.tabs[0].query).toBe('edited elsewhere');
        expect(editor.current.tabs[1].result).toEqual(result);
    });

    it('drops the results and staged edits of a connection closed in every window', async () => {
        stored = [storedTab('a', 'SELECT 1')];
        const {result: editor, show} = renderEditor();
        await show('conn-1');
        const pendingDeletions = {1: {id: 1}};
        act(() => editor.current.updateTab('a', {result, pendingDeletions}));

        await act(async () =>
            handlers.get('connection-closed-everywhere')!({connectionId: 'conn-1'}),
        );
        await show('conn-2', ['conn-2']);
        await show('conn-1', ['conn-2', 'conn-1']);

        expect(editor.current.tabs).toHaveLength(1);
        expect(editor.current.tabs[0]).toMatchObject({query: 'SELECT 1', result: null});
        expect(editor.current.tabs[0].pendingDeletions).toBeUndefined();
        expect(saves().every((save) => save.preferences.tabs.length === 1)).toBe(true);
    });

    it('keeps the tabs in memory when the file cannot be read', async () => {
        stored = [storedTab('a', 'SELECT 1')];
        const {result: editor, show} = renderEditor();
        await show('conn-1');
        await show('conn-2', ['conn-2']);

        const logged = vi.spyOn(console, 'error').mockImplementation(() => {});
        call.mockRejectedValue('Failed to parse preferences file');
        await show('conn-1', ['conn-2', 'conn-1']);
        logged.mockRestore();

        expect(editor.current.tabs.map((t) => t.query)).toEqual(['SELECT 1']);
    });

    it('releases a closed tab, but not the tabs of a connection that is gone', async () => {
        stored = [storedTab('a'), storedTab('b')];
        const {result: editor, show} = renderEditor();
        await show('conn-1', ['conn-1']);
        act(() => editor.current.closeTab('a'));
        expect(released()).toEqual(['a']);

        await show(null, []);
        expect(editor.current.tabs).toEqual([]);
        expect(released()).toEqual(['a']);
    });

    it('forgets the notebooks of a closed connection, which another window may edit', async () => {
        stored = [{...storedTab('a'), type: 'notebook', notebookId: 'nb-closed'}];
        const {show} = renderEditor();
        await show('conn-1');
        await act(async () => {
            await loadNotebook('nb-closed', 'conn-1', client as never);
        });

        await show('conn-2');
        expect(getNotebookState('nb-closed')).toBeDefined();
        await show('conn-2', ['conn-2']);
        expect(getNotebookState('nb-closed')).toBeUndefined();
    });

    it('opens a pending notebook only after the saved tabs have loaded', async () => {
        stored = [storedTab('a')];
        const {result: editor, show} = renderEditor();
        await show('conn-2');
        act(() => editor.current.openNotebook('conn-1', 'nb-1', 'Notes'));
        await show('conn-1');
        expect(editor.current.tabs.map((t) => t.notebookId ?? t.id)).toEqual(['a', 'nb-1']);
    });

    describe('when a tab is added before the saved tabs are read', () => {
        async function addTabWhileLoading(saved: StoredTab[]) {
            let finishLoad = () => {};
            call.mockReturnValueOnce(
                new Promise((resolve) => {
                    finishLoad = () => resolve({tabs: saved, active_tab_id: saved[0]?.id ?? null});
                }),
            );
            const {result: editor, show} = renderEditor();
            await show('conn-1');
            let id = '';
            act(() => {
                id = editor.current.addTab({query: 'SELECT 1'});
            });
            act(() => editor.current.updateTab(id, {query: 'SELECT 2'}));
            await act(async () => finishLoad());
            return {id, editor, show};
        }

        it('keeps it after the saved tabs and leaves it active', async () => {
            const {id, editor} = await addTabWhileLoading([storedTab('a')]);
            expect(editor.current.tabs.map((t) => [t.id, t.query])).toEqual([
                ['a', ''],
                [id, 'SELECT 2'],
            ]);
            expect(editor.current.activeTabId).toBe(id);
            expect(
                saves()
                    .at(-1)
                    ?.preferences.tabs.map((t) => t.id),
            ).toEqual(['a', id]);
        });

        it('does not open a blank tab next to it when none are saved', async () => {
            const {id, editor} = await addTabWhileLoading([]);
            expect(editor.current.tabs.map((t) => t.id)).toEqual([id]);
        });

        it('still drops it once it is gone from the file', async () => {
            const {editor, show} = await addTabWhileLoading([]);
            await show('conn-2', ['conn-2']);
            stored = [storedTab('b')];
            await show('conn-1', ['conn-2', 'conn-1']);
            expect(editor.current.tabs.map((t) => t.id)).toEqual(['b']);
        });
    });
});

describe('EditorProvider with a split pane', () => {
    /** The window's own editor, on the first open connection, and a pane on conn-1. */
    function renderSplit() {
        call.mockImplementation(
            async (
                command: string,
                args?: {connectionId?: string; preferences: {tabs: StoredTab[]}},
            ) => {
                if (args?.connectionId !== 'conn-1') return null;
                if (command === 'save_editor_preferences') stored = args.preferences.tabs;
                return command === 'load_editor_preferences'
                    ? {tabs: stored, active_tab_id: stored[0]?.id ?? null}
                    : null;
            },
        );
        const editors = {} as Record<'own' | 'pane', ReturnType<typeof useEditor>>;
        const Capture = ({name}: {name: 'own' | 'pane'}) => {
            editors[name] = useEditor();
            return null;
        };
        const tree = (open: string[], isSplit: boolean) => (
            <DatabaseContext.Provider value={databaseContext(open[0] ?? null, open)}>
                <EditorProvider>
                    <Capture name="own" />
                    {isSplit && (
                        <DatabaseContext.Provider value={databaseContext('conn-1', open)}>
                            <ConnectionEditorProvider>
                                <Capture name="pane" />
                            </ConnectionEditorProvider>
                        </DatabaseContext.Provider>
                    )}
                </EditorProvider>
            </DatabaseContext.Provider>
        );
        const {rerender} = render(<></>);
        return {
            editors,
            show: (open: string[], isSplit: boolean) =>
                act(async () => rerender(tree(open, isSplit))),
        };
    }

    it('shows the tabs and the active tab the pane had', async () => {
        stored = [storedTab('a'), storedTab('b'), storedTab('c')];
        const {editors, show} = renderSplit();
        await show(['conn-1'], false);
        await show(['conn-1'], true);
        await act(async () => editors.pane.closeTab('a'));
        await act(async () => editors.pane.updateTab('b', {query: 'SELECT 1', result}));
        await act(async () => editors.pane.setActiveTabId('c'));

        await show(['conn-1'], false);

        expect(editors.own.tabs.map((t) => [t.id, t.query, t.result])).toEqual([
            ['b', 'SELECT 1', result],
            ['c', '', null],
        ]);
        expect(editors.own.activeTabId).toBe('c');
        expect(stored.map((t) => t.id)).toEqual(['b', 'c']);
        expect(released()).toEqual(['a']);
    });

    it('shows a result that arrives after the pane closed', async () => {
        stored = [storedTab('a')];
        const {editors, show} = renderSplit();
        await show(['conn-1'], true);
        await act(async () => editors.pane.updateTab('a', {isLoading: true}));
        const {updateTab} = editors.pane;

        await show(['conn-1'], false);
        await act(async () => updateTab('a', {isLoading: false, result}));
        expect(editors.own.tabs[0]).toMatchObject({isLoading: false, result});
    });

    it('reopens in the window a tab closed in the pane', async () => {
        stored = [storedTab('a', 'SELECT 1'), storedTab('b')];
        const {editors, show} = renderSplit();
        await show(['conn-1'], true);
        await act(async () => editors.pane.closeTab('a'));
        await show(['conn-1'], false);
        await act(async () => void editors.own.reopenClosedTab());
        expect(editors.own.tabs.map((t) => t.query)).toEqual(['SELECT 1', '']);
    });

    it('saves a connection only the pane shows', async () => {
        stored = [storedTab('a')];
        const {editors, show} = renderSplit();
        await show(['conn-2', 'conn-1'], true);
        await act(async () => editors.pane.updateTab('a', {query: 'SELECT 1'}));
        expect(stored.map((t) => t.query)).toEqual(['SELECT 1']);
    });

    it('keeps and saves the tabs of the pane after the last connection dropped', async () => {
        stored = [storedTab('a')];
        const {editors, show} = renderSplit();
        await show(['conn-1'], true);
        await act(async () => editors.pane.updateTab('a', {result}));

        await show([], true);
        expect(editors.pane.tabs[0].result).toEqual(result);
        await act(async () => editors.pane.updateTab('a', {query: 'SELECT 1'}));
        expect(stored.map((t) => t.query)).toEqual(['SELECT 1']);

        await show([], false);
        expect(editors.own.tabs).toEqual([]);
    });

    it('keeps saving the pane after a load of its connection was cancelled', async () => {
        stored = [storedTab('a')];
        const {editors, show} = renderSplit();
        await show(['conn-2', 'conn-1'], true);
        await act(async () => editors.pane.closeTab('a'));

        let finishLoad = () => {};
        call.mockReturnValueOnce(new Promise((resolve) => (finishLoad = () => resolve(null))));
        await show(['conn-1', 'conn-2'], true);
        await show(['conn-2', 'conn-1'], true);
        await act(async () => finishLoad());
        await act(async () => void editors.pane.addTab({query: 'SELECT 1'}));

        expect(stored.map((t) => t.query)).toEqual(['SELECT 1']);
    });
});
