import type {ReactNode} from 'react';
import {renderHook} from '@testing-library/react';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import {EditorStoreContext, type EditorStore} from '@/contexts/EditorContext';
import {useConfirmDisconnect} from '@/hooks/useConfirmDisconnect';

const mocks = vi.hoisted(() => ({
    platform: {confirm: vi.fn()},
    guardConnection: vi.fn((_id: string, proceed: () => void) => proceed()),
}));
vi.mock('@/hooks/usePlatformCapabilities', () => ({usePlatformCapabilities: () => mocks.platform}));
vi.mock('@/hooks/useTransactionGuard', () => ({
    useTransactionGuard: () => ({guardConnection: mocks.guardConnection}),
}));
vi.mock('react-i18next', () => ({useTranslation: () => ({t: (key: string) => key})}));

const store = {
    tabsRef: {
        current: [
            {id: 'a', connectionId: 'edited', pendingDeletions: {1: {id: 1}}},
            {id: 'b', connectionId: 'clean', pendingChanges: {}},
        ],
    },
} as unknown as EditorStore;

const confirmDisconnect = () =>
    renderHook(() => useConfirmDisconnect(), {
        wrapper: ({children}: {children: ReactNode}) => (
            <EditorStoreContext.Provider value={store}>{children}</EditorStoreContext.Provider>
        ),
    }).result.current;

describe('useConfirmDisconnect', () => {
    beforeEach(() => {
        mocks.platform.confirm.mockReset();
        mocks.guardConnection.mockClear();
    });

    it('keeps the connection when its unsaved edits are to stay', async () => {
        mocks.platform.confirm.mockResolvedValue(false);
        expect(await confirmDisconnect()('edited')).toBe(false);
        expect(mocks.guardConnection).not.toHaveBeenCalled();
    });

    it('goes on to the transactions once the edits may go', async () => {
        mocks.platform.confirm.mockResolvedValue(true);
        expect(await confirmDisconnect()('edited')).toBe(true);
        expect(mocks.guardConnection).toHaveBeenCalledOnce();
    });

    it('asks nothing about edits on another connection', async () => {
        expect(await confirmDisconnect()('clean')).toBe(true);
        expect(mocks.platform.confirm).not.toHaveBeenCalled();
    });
});
