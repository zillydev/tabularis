import {useCallback, useContext} from 'react';
import {useTranslation} from 'react-i18next';
import type {DisconnectScope} from '@/api/contract';
import {EditorStoreContext, type EditorStore} from '@/contexts/EditorContext';
import {confirmPlatformDialog} from '@/platform/dialogs';
import {hasPendingTableEdits} from '@/utils/autoRefresh';
import {usePlatformCapabilities} from './usePlatformCapabilities';
import {useTransactionGuard} from './useTransactionGuard';

function holdsTableEdits(store: EditorStore | undefined, connectionId: string): boolean {
    const tabs = store?.tabsRef.current ?? [];
    return tabs.some((tab) => tab.connectionId === connectionId && hasPendingTableEdits(tab));
}

/**
 * Asks about a connection's unsaved table edits in this window and its Manual
 * commit transactions before it disconnects. Resolves `false` to keep it open.
 */
export function useConfirmDisconnect() {
    const {t} = useTranslation();
    const platform = usePlatformCapabilities();
    const store = useContext(EditorStoreContext);
    const {guardConnection} = useTransactionGuard();
    return useCallback(
        async (connectionId: string, scope?: DisconnectScope) => {
            if (
                holdsTableEdits(store, connectionId) &&
                !(await confirmPlatformDialog(platform, t('editor.discardEditsOnCloseMessage'), {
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
        [guardConnection, platform, store, t],
    );
}
