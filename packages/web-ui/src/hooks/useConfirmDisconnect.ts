import {useCallback, useContext} from 'react';
import {useTranslation} from 'react-i18next';
import type {DisconnectScope, TypedCommandCaller} from '@/api/contract';
import {EditorStoreContext, type EditorStore} from '@/contexts/EditorContext';
import {confirmPlatformDialog} from '@/platform/dialogs';
import {hasPendingTableEdits} from '@/utils/autoRefresh';
import {usePlatformCapabilities} from './usePlatformCapabilities';
import {useTabularisClient} from './useTabularisClient';
import {useTransactionGuard} from './useTransactionGuard';

function holdsTableEdits(store: EditorStore | undefined, connectionId: string): boolean {
    const tabs = store?.tabsRef.current ?? [];
    return tabs.some((tab) => tab.connectionId === connectionId && hasPendingTableEdits(tab));
}

// Only the other window knows whether it holds edits, so a failed check asks too.
function isOpenElsewhere(client: TypedCommandCaller, connectionId: string): Promise<boolean> {
    return client.call('is_open_elsewhere', {connectionId}).catch((error: unknown) => {
        console.error('Failed to check the other windows of a connection:', error);
        return true;
    });
}

/**
 * Asks about a connection's unsaved table edits and its Manual commit
 * transactions before it disconnects. Resolves `false` to keep it open.
 */
export function useConfirmDisconnect() {
    const {t} = useTranslation();
    const client = useTabularisClient();
    const platform = usePlatformCapabilities();
    const store = useContext(EditorStoreContext);
    const {guardConnection} = useTransactionGuard();
    return useCallback(
        async (connectionId: string, scope?: DisconnectScope) => {
            const warnings: string[] = [];
            if (holdsTableEdits(store, connectionId)) {
                warnings.push(t('editor.discardEditsOnCloseMessage'));
            }
            if (scope?.allWindows && (await isOpenElsewhere(client, connectionId))) {
                warnings.push(t('editor.discardEditsElsewhereMessage'));
            }
            if (
                warnings.length > 0 &&
                !(await confirmPlatformDialog(platform, warnings.join('\n\n'), {
                    title: t('editor.discardTableEditsTitle'),
                    kind: 'warning',
                }))
            ) {
                return false;
            }
            return new Promise<boolean>((resolve) => {
                guardConnection(
                    connectionId,
                    () => resolve(true),
                    () => resolve(false),
                    scope,
                );
            });
        },
        [client, guardConnection, platform, store, t],
    );
}
