import {
    useState,
    useEffect,
    useLayoutEffect,
    useMemo,
    useCallback,
    useContext,
    useRef,
} from 'react';
import type {ReactNode} from 'react';
import type {Tab, SchemaCache, TableSchema, QueryResultEntry} from '@/types/editor';
import {
    EditorContext,
    EditorStoreContext,
    type AddTabOptions,
    type EditorStore,
} from './EditorContext';
import {useDatabase} from '@/hooks/useDatabase';
import {useTabularisClient} from '@/hooks/useTabularisClient';
import {forgetResultChartStates} from '@/hooks/useResultChartState';
import {forgetHiddenColumns} from '@/hooks/useHiddenColumns';
import {forgetColumnOrders} from '@/hooks/useColumnOrder';
import {forgetPinnedResults, forgetPinnedResultsOutside} from '@/hooks/usePinnedResult';
import {forgetSqlBookmarks} from '@/utils/sqlEditorBookmarks';
import {forgetDateTimeColumns} from '@/hooks/useDateTimeColumns';
import {
    generateTabId,
    loadEditorPreferences,
    saveTabsToStorage,
    createInitialTabState,
    generateTabTitle,
    findExistingTableTab,
    insertTabAfter,
    getConnectionTabs,
    getActiveTab,
    closeTabWithState,
    closeAllTabsForConnection,
    closeOtherTabsForConnection,
    closeTabsToLeft,
    closeTabsToRight,
    updateTabInList,
    shouldUseCachedSchema,
    createSchemaCacheEntry,
    dropSchemaCacheForConnection,
    mergeStoredTabs,
} from '@/utils/editor';
import {resetConnectionTabs} from '@/utils/tabCleaner';
import {moveTab} from '@/utils/tabDnd';
import {
    getBulkClosedTabIds,
    keepPinnedTabsFirst,
    setTabPinned,
    type BulkTabCloseAction,
} from '@/utils/tabPins';
import {getRecentTabIds as orderRecentTabs} from '@/utils/tabScroll';
import {createAutoRefreshSchedule, type AutoRefreshSchedule} from '@/utils/autoRefresh';
import {
    pushClosedTabs,
    popClosedTab,
    insertReopenedTab,
    type ClosedTabsByConnection,
} from '@/utils/closedTabs';
import {createNotebookFromState, evictFromCache, flushAllPendingSaves} from '@/utils/notebookStore';
import {flushPendingEditorChanges} from '@/utils/pendingEditorChanges';
import {useTransactionGuard} from '@/hooks/useTransactionGuard';

/** Holds the window's tabs, which it shares with its split panes. */
export const EditorProvider = ({children}: {children: ReactNode}) => {
    const client = useTabularisClient();
    const {openConnectionIds} = useDatabase();
    const [tabs, setTabs] = useState<Tab[]>([]);
    const [activeTabIds, setActiveTabIds] = useState<Record<string, string>>({});
    const [shownConnectionIds, setShownConnectionIds] = useState<string[]>([]);
    const tabsRef = useRef<Tab[]>([]);
    const loadedConnectionsRef: EditorStore['loadedConnectionsRef'] = useRef(new Map());
    const addedBeforeLoadRef = useRef(new Map<string, Set<string>>());
    const storedTabsRef = useRef(new Map<string, Tab[]>());
    const runningSavesRef = useRef(new Map<string, Promise<void>>());
    const recentTabs = useRef<Record<string, string[]>>({});
    const previewTabs = useRef<Record<string, string | null>>({});

    // Closed tabs per connection, for "reopen closed tab". The state mirrors
    // closedTabsRef (kept in sync immediately) so consumers re-render on
    // canReopenClosedTab while reads stay synchronous across quick presses.
    const [closedTabs, setClosedTabs] = useState<ClosedTabsByConnection>({});
    const closedTabsRef = useRef<ClosedTabsByConnection>({});

    // A layout effect, because the effects of the providers below read the ref.
    useLayoutEffect(() => {
        tabsRef.current = tabs;
    }, [tabs]);

    const showConnection = useCallback((connectionId: string) => {
        setShownConnectionIds((prev) => [...prev, connectionId]);
        return () =>
            setShownConnectionIds((prev) => {
                const index = prev.indexOf(connectionId);
                return prev.filter((_, i) => i !== index);
            });
    }, []);

    const refreshSchedules = useRef(new Map<string, AutoRefreshSchedule>());
    const getAutoRefreshSchedule = useCallback((tabId: string) => {
        let schedule = refreshSchedules.current.get(tabId);
        if (!schedule) {
            schedule = createAutoRefreshSchedule();
            refreshSchedules.current.set(tabId, schedule);
        }
        return schedule;
    }, []);

    useEffect(() => {
        const open = new Set(tabs.map((tab) => tab.id));
        for (const [id, schedule] of refreshSchedules.current) {
            if (!open.has(id)) {
                schedule.invalidate();
                refreshSchedules.current.delete(id);
            }
        }
    }, [tabs]);

    // Every tab close ends here, so a tab leaving the list releases its pinned
    // connection, rolling back any transaction it left open, and drops its result
    // chart views, hidden columns and SQL bookmarks. Tabs cleared because their
    // connection left the screen are skipped: disconnect and a failed health check
    // release in the backend, and a detached window reopens the same tabs and
    // continues them. Column orders, pinned results and bookmarks go with the tabs
    // in that case too: they belong to this window, which the saved tabs do not
    // keep, and nothing else would drop them.
    const releasedFromTabsRef = useRef<Tab[]>([]);
    useEffect(() => {
        const previous = releasedFromTabsRef.current;
        releasedFromTabsRef.current = tabs;
        const open = new Set(tabs.map((t) => t.id));
        const removed = previous.filter((tab) => !open.has(tab.id));
        forgetColumnOrders(removed.map((tab) => tab.id));
        forgetPinnedResults(removed.map((tab) => tab.id));
        forgetSqlBookmarks(removed.map((tab) => tab.id));
        const closed = removed.filter((tab) => shownConnectionIds.includes(tab.connectionId));
        forgetResultChartStates(closed.map((tab) => tab.id));
        forgetHiddenColumns(closed.map((tab) => tab.id));
        forgetDateTimeColumns(closed.map((tab) => tab.id));
        for (const tab of closed) {
            void client
                .call('release_query_session', {
                    connectionId: tab.connectionId,
                    sessionId: tab.id,
                })
                .catch(() => {
                    // The tab is already gone; nothing useful to surface.
                });
        }
    }, [tabs, shownConnectionIds, client]);

    // A disconnected connection keeps its tabs while another one is active, but
    // not the results pinned on them.
    useEffect(() => {
        forgetPinnedResultsOutside(openConnectionIds);
    }, [openConnectionIds]);

    // The tabs stay in memory while another connection is active, and reopening
    // this one must not save their edits to the server it points at by then.
    useEffect(() => {
        const unlisten = client
            .subscribe('connection-closed-everywhere', ({connectionId}) =>
                setTabs((prev) => resetConnectionTabs(prev, connectionId)),
            )
            .catch(() => undefined);
        return () => {
            void unlisten.then((stop) => stop?.());
        };
    }, [client]);

    // Save and forget notebooks whose tab or connection closed, so reopening one
    // reads the file, which another window may have changed.
    const openNotebookIdsRef = useRef(new Set<string>());
    useEffect(() => {
        const isShown = (id: string) =>
            shownConnectionIds.includes(id) || openConnectionIds.includes(id);
        const openIds = new Set(
            tabs.flatMap((t) => (t.notebookId && isShown(t.connectionId) ? t.notebookId : [])),
        );
        for (const id of openNotebookIdsRef.current) {
            if (openIds.has(id)) continue;
            evictFromCache(id).catch((e) =>
                console.error(`Failed to save closed notebook ${id}:`, e),
            );
        }
        openNotebookIdsRef.current = openIds;
    }, [tabs, shownConnectionIds, openConnectionIds]);

    // Flush all pending notebook saves on app close
    useEffect(() => {
        const handleBeforeUnload = () => {
            flushAllPendingSaves();
        };
        window.addEventListener('beforeunload', handleBeforeUnload);
        return () => window.removeEventListener('beforeunload', handleBeforeUnload);
    }, []);

    // Save tabs to file storage when they change
    useEffect(() => {
        for (const connectionId of new Set(shownConnectionIds)) {
            const lastSaved = loadedConnectionsRef.current.get(connectionId);
            if (lastSaved === undefined) continue;

            const connectionTabs = tabs.filter((t) => t.connectionId === connectionId);
            const activeTabId = activeTabIds[connectionId] || null;
            const isSaved =
                lastSaved?.activeTabId === activeTabId &&
                lastSaved.tabs.length === connectionTabs.length &&
                lastSaved.tabs.every((tab, i) => tab === connectionTabs[i]);
            if (isSaved) continue;

            loadedConnectionsRef.current.set(connectionId, {tabs: connectionTabs, activeTabId});
            const save = saveTabsToStorage(client, connectionId, connectionTabs, activeTabId).then(
                (saved) => {
                    if (saved) storedTabsRef.current.set(connectionId, connectionTabs);
                    if (runningSavesRef.current.get(connectionId) === save) {
                        runningSavesRef.current.delete(connectionId);
                    }
                },
            );
            runningSavesRef.current.set(connectionId, save);
        }
    }, [client, tabs, activeTabIds, shownConnectionIds, loadedConnectionsRef]);

    const store = useMemo(
        () => ({
            tabs,
            setTabs,
            tabsRef,
            activeTabIds,
            setActiveTabIds,
            closedTabs,
            setClosedTabs,
            closedTabsRef,
            recentTabs,
            previewTabs,
            getAutoRefreshSchedule,
            loadedConnectionsRef,
            addedBeforeLoadRef,
            storedTabsRef,
            runningSavesRef,
            shownConnectionIds,
            showConnection,
        }),
        [
            tabs,
            activeTabIds,
            closedTabs,
            getAutoRefreshSchedule,
            loadedConnectionsRef,
            shownConnectionIds,
            showConnection,
        ],
    );

    return (
        <EditorStoreContext.Provider value={store}>
            <ConnectionEditorProvider>{children}</ConnectionEditorProvider>
        </EditorStoreContext.Provider>
    );
};

/** Edits the window's tabs of the active connection, which in a split pane is the pane's. */
export const ConnectionEditorProvider = ({children}: {children: ReactNode}) => {
    const client = useTabularisClient();
    const {activeConnectionId, openConnectionIds} = useDatabase();
    const {guardTabs} = useTransactionGuard();
    const store = useContext(EditorStoreContext);
    if (!store) {
        throw new Error('ConnectionEditorProvider must be used within an EditorProvider');
    }
    const {
        tabs,
        setTabs,
        tabsRef,
        activeTabIds,
        setActiveTabIds,
        closedTabs,
        setClosedTabs,
        closedTabsRef,
        recentTabs,
        previewTabs,
        getAutoRefreshSchedule,
        loadedConnectionsRef,
        addedBeforeLoadRef,
        storedTabsRef,
        runningSavesRef,
        shownConnectionIds,
        showConnection,
    } = store;
    const [isLoading, setIsLoading] = useState(true);
    const [loadedConnectionId, setLoadedConnectionId] = useState<string | null>(null);
    const historySnapshot = useRef<{
        tabKey: string;
        activeIds: Record<string, string>;
        connectionId: string | null;
    } | null>(null);

    // History is runtime-only and belongs to the connection, not an editor pane.
    useEffect(() => {
        const tabKey = JSON.stringify(tabs.map((tab) => [tab.connectionId, tab.id]));
        const previous = historySnapshot.current;
        const tabsChanged = previous?.tabKey !== tabKey;
        if (
            !tabsChanged &&
            previous?.activeIds === activeTabIds &&
            previous.connectionId === activeConnectionId
        )
            return;
        historySnapshot.current = {
            tabKey,
            activeIds: activeTabIds,
            connectionId: activeConnectionId,
        };
        // Result updates do not affect history. Prune all connections only when
        // the open tabs change, including tabs removed from an inactive connection.
        if (tabsChanged) {
            for (const connectionId of Object.keys(recentTabs.current)) {
                if (connectionId === activeConnectionId) continue;
                const open = tabs.filter((tab) => tab.connectionId === connectionId);
                recentTabs.current[connectionId] = orderRecentTabs(
                    open,
                    recentTabs.current[connectionId],
                );
            }
        }
        if (!activeConnectionId) return;
        const open = tabs.filter((tab) => tab.connectionId === activeConnectionId);
        const activeId = activeTabIds[activeConnectionId];
        const history = recentTabs.current[activeConnectionId] ?? [];
        const committed =
            activeId && previewTabs.current[activeConnectionId] !== activeId
                ? [activeId, ...history]
                : history;
        recentTabs.current[activeConnectionId] = orderRecentTabs(open, committed);
    }, [tabs, activeTabIds, activeConnectionId, previewTabs, recentTabs]);

    const schemaCacheRef = useRef<Record<string, SchemaCache>>({});
    // Counts the schema changes seen per connection. A snapshot read that began
    // before one finishes with old data, and must not be cached over the drop.
    const schemaGenerationRef = useRef<Record<string, number>>({});
    // The diagram reads this cache for up to five minutes. DDL from a console
    // outdates it at once (#1787). If the subscription cannot be made, the cache
    // simply keeps its five-minute expiry.
    useEffect(() => {
        const unlisten = client
            .subscribe('schema-changed', ({connectionId}) => {
                schemaGenerationRef.current[connectionId] =
                    (schemaGenerationRef.current[connectionId] ?? 0) + 1;
                schemaCacheRef.current = dropSchemaCacheForConnection(
                    schemaCacheRef.current,
                    connectionId,
                );
            })
            .catch(() => undefined);
        return () => {
            void unlisten.then((stop) => stop?.());
        };
    }, [client]);
    // A notebook the user asked to open from a different connection. Resolved
    // once that connection's tabs have finished loading (see effect below), so
    // the freshly-added tab isn't wiped by the in-flight preference load.
    const pendingNotebookRef = useRef<{
        connectionId: string;
        notebookId: string;
        title: string;
    } | null>(null);

    useEffect(
        () => (activeConnectionId ? showConnection(activeConnectionId) : undefined),
        [activeConnectionId, showConnection],
    );

    // Without an active connection only split panes can still show tabs.
    useEffect(() => {
        if (activeConnectionId) return;
        const loadedConnections = loadedConnectionsRef.current;
        for (const id of [...loadedConnections.keys()]) {
            if (!shownConnectionIds.includes(id)) loadedConnections.delete(id);
        }
        setTabs((prev) => {
            const shown = prev.filter((t) => shownConnectionIds.includes(t.connectionId));
            return shown.length === prev.length ? prev : shown;
        });
    }, [activeConnectionId, shownConnectionIds, loadedConnectionsRef, setTabs]);

    // Another window may take or change the saved tabs of a connection while it is
    // closed here, so reopening it has to load them again.
    const isActiveOpen = !!activeConnectionId && openConnectionIds.includes(activeConnectionId);
    const previousOpenIdsRef = useRef(openConnectionIds);
    useEffect(() => {
        for (const id of openConnectionIds) {
            if (!previousOpenIdsRef.current.includes(id)) loadedConnectionsRef.current.delete(id);
        }
        previousOpenIdsRef.current = openConnectionIds;
    }, [openConnectionIds, loadedConnectionsRef]);

    // Load tabs from file storage when connection changes
    useEffect(() => {
        const loadedConnections = loadedConnectionsRef.current;
        const addedBeforeLoad = addedBeforeLoadRef.current;
        setLoadedConnectionId(null);
        if (!activeConnectionId) {
            setIsLoading(false);
            return;
        }

        // This connection's tabs are already live in memory. Storage copies are
        // saved result-stripped, so reloading them here would wipe the query
        // results of every tab whenever the user switches connections (#292).
        if (
            loadedConnections.has(activeConnectionId) &&
            tabsRef.current.some((t) => t.connectionId === activeConnectionId)
        ) {
            setLoadedConnectionId(activeConnectionId);
            setIsLoading(false);
            return;
        }

        let cancelled = false;
        // A split pane and the window can load the same connection at once.
        const isObsolete = () => cancelled || loadedConnections.has(activeConnectionId);
        // Without a readable copy the tabs in memory are all there is, so save them again.
        const keepHeldTabs = () => {
            if (!tabsRef.current.some((t) => t.connectionId === activeConnectionId)) return false;
            loadedConnections.set(activeConnectionId, null);
            addedBeforeLoad.delete(activeConnectionId);
            setTabs((prev) => [...prev]);
            return true;
        };
        const loadPreferences = async () => {
            setIsLoading(true);
            try {
                // What is read has to be compared with the last save, so let it finish.
                const runningSave = runningSavesRef.current.get(activeConnectionId);
                if (runningSave) await runningSave;
                if (isObsolete()) return;
                let nothingRead = false;
                const {tabs: loadedTabs, activeTabId: loadedActiveTabId} =
                    await loadEditorPreferences(client, activeConnectionId, () => {
                        nothingRead = true;
                    });
                if (isObsolete()) return;
                if (nothingRead && keepHeldTabs()) return;

                // Migrate old notebook tabs: notebookState → notebookId
                for (const tab of loadedTabs) {
                    if (tab.type === 'notebook' && tab.notebookState && !tab.notebookId) {
                        try {
                            const {notebookId} = await createNotebookFromState(
                                tab.title,
                                tab.notebookState,
                                activeConnectionId,
                                client,
                            );
                            tab.notebookId = notebookId;
                            tab.notebookState = undefined;
                        } catch (e) {
                            console.error('Failed to migrate notebook tab:', e);
                        }
                    }
                }

                if (isObsolete()) return;
                loadedConnections.set(activeConnectionId, null);
                const addedIds = addedBeforeLoad.get(activeConnectionId) ?? new Set<string>();
                addedBeforeLoad.delete(activeConnectionId);
                const lastStored = storedTabsRef.current.get(activeConnectionId) ?? [];
                storedTabsRef.current.set(activeConnectionId, loadedTabs);
                const merge = (all: Tab[]) => {
                    const held = all.filter((t) => t.connectionId === activeConnectionId);
                    return [
                        ...mergeStoredTabs(
                            held.filter((t) => !addedIds.has(t.id)),
                            loadedTabs,
                            lastStored,
                        ),
                        ...held.filter((t) => addedIds.has(t.id)),
                    ];
                };
                const initialTab = createInitialTabState(activeConnectionId);
                // Decided in the updater, because an added tab may not have rendered yet.
                setTabs((prev) => {
                    const openTabs = merge(prev);
                    return keepPinnedTabsFirst(
                        [
                            ...prev.filter((t) => t.connectionId !== activeConnectionId),
                            ...(openTabs.length > 0 ? openTabs : [initialTab]),
                        ],
                        activeConnectionId,
                    );
                });
                const ids = merge(tabsRef.current).map((t) => t.id);
                // The stored selection may be a tab that was closed here since.
                setActiveTabIds((prev) =>
                    addedIds.has(prev[activeConnectionId])
                        ? prev
                        : {
                              ...prev,
                              [activeConnectionId]:
                                  [loadedActiveTabId, prev[activeConnectionId]].find(
                                      (id) => id && ids.includes(id),
                                  ) ??
                                  ids[0] ??
                                  initialTab.id,
                          },
                );
            } catch (e) {
                if (isObsolete()) return;
                console.error('Failed to load preferences:', e);
                if (keepHeldTabs()) return;
                loadedConnections.set(activeConnectionId, null);
                addedBeforeLoad.delete(activeConnectionId);
                // Fallback: create initial tab, preserving other connections' tabs
                const initialTab = createInitialTabState(activeConnectionId);
                setTabs((prev) => {
                    const tabsFromOtherConnections = prev.filter(
                        (t) => t.connectionId !== activeConnectionId,
                    );
                    return [...tabsFromOtherConnections, initialTab];
                });
                setActiveTabIds((prev) => ({
                    ...prev,
                    [activeConnectionId]: initialTab.id,
                }));
            } finally {
                if (!cancelled) {
                    setLoadedConnectionId(activeConnectionId);
                    setIsLoading(false);
                }
            }
        };

        const lastSaved = loadedConnections.get(activeConnectionId);
        loadedConnections.delete(activeConnectionId);
        void loadPreferences();
        return () => {
            cancelled = true;
            // A split pane may still show the connection this load was cancelled for.
            if (lastSaved !== undefined && !loadedConnections.has(activeConnectionId)) {
                loadedConnections.set(activeConnectionId, lastSaved);
                addedBeforeLoad.delete(activeConnectionId);
            }
        };
    }, [
        activeConnectionId,
        isActiveOpen,
        client,
        loadedConnectionsRef,
        addedBeforeLoadRef,
        storedTabsRef,
        runningSavesRef,
        setActiveTabIds,
        setTabs,
        tabsRef,
    ]);

    const createInitialTab = useCallback(
        (partial?: Partial<Tab>): Tab => {
            return createInitialTabState(activeConnectionId, partial);
        },
        [activeConnectionId],
    );

    const activeTabId = activeConnectionId ? activeTabIds[activeConnectionId] || null : null;
    const tabsLoaded = activeConnectionId !== null && loadedConnectionId === activeConnectionId;

    const setActiveTabId = useCallback(
        (id: string, options?: {preview?: boolean}) => {
            if (activeConnectionId && id) {
                previewTabs.current[activeConnectionId] = options?.preview ? id : null;
                if (!options?.preview) {
                    const history = recentTabs.current[activeConnectionId] ?? [];
                    recentTabs.current[activeConnectionId] = [
                        id,
                        ...history.filter((entry) => entry !== id),
                    ];
                }
                setActiveTabIds((prev) => ({...prev, [activeConnectionId]: id}));
            }
        },
        [activeConnectionId, previewTabs, recentTabs, setActiveTabIds],
    );

    const getRecentTabIds = useCallback(() => {
        if (!activeConnectionId) return [];
        return orderRecentTabs(
            tabsRef.current.filter((tab) => tab.connectionId === activeConnectionId),
            recentTabs.current[activeConnectionId] ?? [],
        );
    }, [activeConnectionId, recentTabs, tabsRef]);

    const keepDuringLoad = useCallback(
        (tabId: string) => {
            if (!activeConnectionId || loadedConnectionsRef.current.has(activeConnectionId)) return;
            const added = addedBeforeLoadRef.current.get(activeConnectionId) ?? new Set();
            addedBeforeLoadRef.current.set(activeConnectionId, added.add(tabId));
        },
        [activeConnectionId, addedBeforeLoadRef, loadedConnectionsRef],
    );

    const addTab = useCallback(
        (partial?: Partial<Tab>, options?: AddTabOptions) => {
            if (!activeConnectionId) return '';

            if (partial?.type === 'plugin-workspace') {
                // Explorer slots can have a different database scope than this editor.
                if (
                    !partial.pluginId ||
                    !partial.workspaceId ||
                    (partial.connectionId && partial.connectionId !== activeConnectionId)
                )
                    return '';
                const existing = tabsRef.current.find(
                    (tab) =>
                        tab.type === 'plugin-workspace' &&
                        tab.connectionId === activeConnectionId &&
                        tab.pluginId === partial.pluginId &&
                        tab.workspaceId === partial.workspaceId,
                );
                if (existing) {
                    setActiveTabId(existing.id);
                    return existing.id;
                }
                const tab = createInitialTab({
                    ...partial,
                    id: generateTabId(),
                    connectionId: activeConnectionId,
                    title: partial.title || 'Workspace',
                    query: '',
                    activeTable: null,
                    readOnly: true,
                });
                // Reserve immediately so repeated opens before React renders still focus one tab.
                tabsRef.current = [...tabsRef.current, tab];
                setTabs((prev) => [...prev, tab]);
                keepDuringLoad(tab.id);
                setActiveTabId(tab.id);
                return tab.id;
            }

            if (!options?.forceNew) {
                const existing = findExistingTableTab(
                    tabsRef.current,
                    activeConnectionId,
                    partial?.activeTable || undefined,
                    partial?.schema,
                    partial?.database,
                );
                if (existing) {
                    setActiveTabId(existing.id);
                    return existing.id;
                }
            }

            const id = generateTabId();
            setTabs((prev) => {
                const title = generateTabTitle(prev, activeConnectionId, partial);
                const newTab = createInitialTab({
                    id,
                    title,
                    connectionId: activeConnectionId,
                    ...partial,
                });
                // A tab inserted after a pinned tab still lands after every pinned tab.
                return keepPinnedTabsFirst(
                    options?.insertAfterId
                        ? insertTabAfter(prev, options.insertAfterId, newTab)
                        : [...prev, newTab],
                    activeConnectionId,
                );
            });
            keepDuringLoad(id);
            setActiveTabId(id);
            return id;
        },
        [createInitialTab, activeConnectionId, keepDuringLoad, setActiveTabId, setTabs, tabsRef],
    );

    // Open (or focus) a notebook tab, possibly belonging to another connection.
    // For the active connection it resolves immediately; otherwise it records the
    // intent and lets the effect below complete it after the target connection's
    // tabs have loaded (the caller is expected to call switchConnection too).
    const resolvePendingNotebook = useCallback(() => {
        const pending = pendingNotebookRef.current;
        if (!pending) return;
        if (isLoading || pending.connectionId !== activeConnectionId) return;
        if (!loadedConnectionsRef.current.has(activeConnectionId)) return;
        pendingNotebookRef.current = null;
        const existing = tabsRef.current.find((t) => t.notebookId === pending.notebookId);
        if (existing) {
            setActiveTabId(existing.id);
        } else {
            addTab({type: 'notebook', notebookId: pending.notebookId, title: pending.title});
        }
    }, [isLoading, activeConnectionId, addTab, setActiveTabId, loadedConnectionsRef, tabsRef]);

    const openNotebook = useCallback(
        (connectionId: string, notebookId: string, title: string) => {
            pendingNotebookRef.current = {connectionId, notebookId, title};
            resolvePendingNotebook();
        },
        [resolvePendingNotebook],
    );

    // Complete a deferred cross-connection notebook open once the connection's
    // tabs have settled (isLoading false + activeConnectionId matches).
    useEffect(() => {
        resolvePendingNotebook();
    }, [resolvePendingNotebook]);

    // Record tabs closed by the close actions below on their connection's
    // reopen stack. Runs outside the setTabs updater so React strict mode's
    // double invocation cannot push an entry twice.
    const rememberClosedTabs = useCallback(
        (closedIds: string[]) => {
            // A notebook editor discards its debounce on unmount. Hand the last
            // keystroke to the document before either a single or a bulk close.
            const closing = new Set(closedIds);
            if (tabsRef.current.some((tab) => tab.notebookId && closing.has(tab.id))) {
                flushPendingEditorChanges();
            }
            const next = pushClosedTabs(closedTabsRef.current, tabsRef.current, closedIds);
            closedTabsRef.current = next;
            setClosedTabs(next);
        },
        [closedTabsRef, setClosedTabs, tabsRef],
    );

    // The guard can wait on the backend and on the user: a close applies to
    // the connection it started on, with that connection's selection when it
    // runs, not the one of the click.
    const activeTabIdsRef = useRef(activeTabIds);
    useLayoutEffect(() => {
        activeTabIdsRef.current = activeTabIds;
    }, [activeTabIds]);
    const selectedTabOf = useCallback(
        (connectionId: string) => activeTabIdsRef.current[connectionId] || null,
        [],
    );
    const selectTab = useCallback(
        (connectionId: string, tabId: string | null) =>
            setActiveTabIds((prevIds) => ({...prevIds, [connectionId]: tabId || ''})),
        [setActiveTabIds],
    );

    const closeTab = useCallback(
        (connectionId: string, id: string) => {
            rememberClosedTabs([id]);
            setTabs((prev) => {
                const activeId = selectedTabOf(connectionId);
                const {newTabs, newActiveTabId} = closeTabWithState(
                    prev,
                    connectionId,
                    activeId,
                    id,
                );
                if (newActiveTabId !== activeId) selectTab(connectionId, newActiveTabId);
                return newTabs;
            });
        },
        [rememberClosedTabs, selectedTabOf, selectTab, setTabs],
    );

    // The bulk closes take the tabs to close, computed once before the
    // transaction guard checked them, so a tab opened meanwhile stays open.
    const closeAllTabs = useCallback(
        (connectionId: string, closedIds: string[]) => {
            rememberClosedTabs(closedIds);
            setTabs((prev) => {
                const {newTabs, newActiveTabId} = closeAllTabsForConnection(
                    prev,
                    connectionId,
                    selectedTabOf(connectionId),
                    closedIds,
                );
                selectTab(connectionId, newActiveTabId);
                return newTabs;
            });
        },
        [rememberClosedTabs, selectedTabOf, selectTab, setTabs],
    );

    const closeOtherTabs = useCallback(
        (connectionId: string, id: string, closedIds: string[]) => {
            rememberClosedTabs(closedIds);
            setTabs((prev) => {
                const newTabs = closeOtherTabsForConnection(prev, connectionId, id, closedIds);
                // A pinned tab the user selected meanwhile stays open and selected.
                const selected = selectedTabOf(connectionId);
                if (!newTabs.some((tab) => tab.id === selected)) selectTab(connectionId, id);
                return newTabs;
            });
        },
        [rememberClosedTabs, selectedTabOf, selectTab, setTabs],
    );

    const closeTabsToSide = useCallback(
        (side: typeof closeTabsToLeft, connectionId: string, id: string, closedIds: string[]) => {
            rememberClosedTabs(closedIds);
            setTabs((prev) => {
                const activeId = selectedTabOf(connectionId);
                const {newTabs, newActiveTabId} = side(prev, connectionId, id, activeId, closedIds);
                if (newActiveTabId && newActiveTabId !== activeId) {
                    selectTab(connectionId, newActiveTabId);
                }
                return newTabs;
            });
        },
        [rememberClosedTabs, selectedTabOf, selectTab, setTabs],
    );

    // Reopen the most recently closed tab of the active connection at its
    // previous position and activate it. Reads both mirrors through refs so
    // two quick presses restore two different tabs (LIFO).
    const reopenClosedTab = useCallback((): string | null => {
        if (!activeConnectionId) return null;
        const {entry, stacks} = popClosedTab(closedTabsRef.current, activeConnectionId);
        if (!entry) return null;
        closedTabsRef.current = stacks;
        setClosedTabs(stacks);

        const {newTabs, tab} = insertReopenedTab(tabsRef.current, activeConnectionId, entry);
        setTabs(keepPinnedTabsFirst(newTabs, activeConnectionId));
        setActiveTabId(tab.id);
        return tab.id;
    }, [activeConnectionId, closedTabsRef, setActiveTabId, setClosedTabs, setTabs, tabsRef]);

    const updateTab = useCallback(
        (id: string, partial: Partial<Tab> | ((tab: Tab) => Partial<Tab>)) => {
            setTabs((prev) => updateTabInList(prev, id, partial));
        },
        [setTabs],
    );

    const reorderTab = useCallback(
        (fromTabId: string, insertAt: number) => {
            if (!activeConnectionId) return;
            setTabs((prev) => moveTab(prev, activeConnectionId, fromTabId, insertAt));
        },
        [activeConnectionId, setTabs],
    );

    const pinTab = useCallback(
        (id: string, pinned: boolean) => {
            setTabs((prev) => setTabPinned(prev, id, pinned));
        },
        [setTabs],
    );

    const updateResultEntry = useCallback(
        (tabId: string, entryId: string, partial: Partial<QueryResultEntry>) => {
            setTabs((prev) =>
                prev.map((t) =>
                    t.id === tabId && t.results
                        ? {
                              ...t,
                              results: t.results.map((r) =>
                                  r.id === entryId ? {...r, ...partial} : r,
                              ),
                          }
                        : t,
                ),
            );
        },
        [setTabs],
    );

    const getSchema = useCallback(
        async (
            connectionId: string,
            schemaVersion?: number,
            schema?: string,
            database?: string,
        ): Promise<TableSchema[]> => {
            const cacheKey = [connectionId, database, schema].filter(Boolean).join(':');
            const cached = schemaCacheRef.current[cacheKey];

            if (shouldUseCachedSchema(cached, schemaVersion)) {
                return cached!.data;
            }

            const generation = schemaGenerationRef.current[connectionId] ?? 0;
            const data = await client.call('get_schema_snapshot', {
                connectionId,
                ...(schema ? {schema} : {}),
                ...(database ? {database} : {}),
            });

            // Update cache in ref (no state update = no re-render). A schema change
            // during the read means the data may predate it: hand it to the caller
            // but leave the cache empty so the next read starts fresh.
            if ((schemaGenerationRef.current[connectionId] ?? 0) === generation) {
                schemaCacheRef.current = {
                    ...schemaCacheRef.current,
                    [cacheKey]: createSchemaCacheEntry(data, schemaVersion || 0),
                };
            }

            return data;
        },
        [client],
    );

    const activeTab = useMemo(() => {
        return getActiveTab(tabs, activeConnectionId, activeTabId);
    }, [tabs, activeTabId, activeConnectionId]);

    const connectionTabs = useMemo(() => {
        return getConnectionTabs(tabs, activeConnectionId);
    }, [tabs, activeConnectionId]);

    const canReopenClosedTab =
        !!activeConnectionId && (closedTabs[activeConnectionId]?.length ?? 0) > 0;

    // Closing a Manual commit console whose transaction holds changes asks
    // first (see TransactionGuardProvider). Other tabs close at once.
    const closingTabIds = useCallback(
        (action: BulkTabCloseAction, tabId?: string) =>
            getBulkClosedTabIds(
                tabsRef.current.filter((tab) => tab.connectionId === activeConnectionId),
                action,
                tabId,
            ),
        [activeConnectionId, tabsRef],
    );
    const guardedClose = useMemo(() => {
        const guard = (closedIds: string[], close: () => void) =>
            guardTabs(
                tabsRef.current.filter((tab) => closedIds.includes(tab.id)),
                close,
            );
        const guardBulk = (
            action: BulkTabCloseAction,
            tabId: string | undefined,
            close: (connectionId: string, ids: string[]) => void,
        ) => {
            if (!activeConnectionId) return;
            const connectionId = activeConnectionId;
            const closedIds = closingTabIds(action, tabId);
            guard(closedIds, () => close(connectionId, closedIds));
        };
        return {
            closeTab: (id: string) => {
                const connectionId =
                    tabsRef.current.find((tab) => tab.id === id)?.connectionId ??
                    activeConnectionId ??
                    '';
                guard([id], () => closeTab(connectionId, id));
            },
            closeAllTabs: () => guardBulk('all', undefined, closeAllTabs),
            closeOtherTabs: (id: string) =>
                guardBulk('others', id, (connectionId, ids) =>
                    closeOtherTabs(connectionId, id, ids),
                ),
            closeTabsToLeft: (id: string) =>
                guardBulk('left', id, (connectionId, ids) =>
                    closeTabsToSide(closeTabsToLeft, connectionId, id, ids),
                ),
            closeTabsToRight: (id: string) =>
                guardBulk('right', id, (connectionId, ids) =>
                    closeTabsToSide(closeTabsToRight, connectionId, id, ids),
                ),
        };
    }, [
        guardTabs,
        tabsRef,
        closingTabIds,
        activeConnectionId,
        closeTab,
        closeAllTabs,
        closeOtherTabs,
        closeTabsToSide,
    ]);

    const contextValue = useMemo(
        () => ({
            tabs: connectionTabs,
            activeTabId,
            activeTab,
            addTab,
            openNotebook,
            ...guardedClose,
            updateTab,
            reorderTab,
            setTabPinned: pinTab,
            updateResultEntry,
            setActiveTabId,
            getRecentTabIds,
            tabsLoaded,
            reopenClosedTab,
            canReopenClosedTab,
            getSchema,
            getAutoRefreshSchedule,
        }),
        [
            connectionTabs,
            activeTabId,
            activeTab,
            addTab,
            openNotebook,
            guardedClose,
            updateTab,
            reorderTab,
            pinTab,
            updateResultEntry,
            setActiveTabId,
            getRecentTabIds,
            tabsLoaded,
            reopenClosedTab,
            canReopenClosedTab,
            getSchema,
            getAutoRefreshSchedule,
        ],
    );

    return <EditorContext.Provider value={contextValue}>{children}</EditorContext.Provider>;
};
