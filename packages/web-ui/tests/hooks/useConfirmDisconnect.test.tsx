import type {ReactNode} from 'react';
import {renderHook} from '@testing-library/react';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import {EditorStoreContext, type EditorStore} from '@/contexts/EditorContext';
import {useConfirmDisconnect} from '@/hooks/useConfirmDisconnect';

const mocks = vi.hoisted(() => ({
    platform: {confirm: vi.fn()},
    client: {call: vi.fn()},
    guardConnection: vi.fn((_id: string, proceed: () => void) => proceed()),
}));
vi.mock('@/hooks/usePlatformCapabilities', () => ({usePlatformCapabilities: () => mocks.platform}));
vi.mock('@/hooks/useTabularisClient', () => ({useTabularisClient: () => mocks.client}));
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
        mocks.client.call.mockReset();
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

    describe('in every window', () => {
        const everywhere = {allWindows: true} as const;
        const asked = () =>
            mocks.platform.confirm.mock.calls.map(([{message}]) => message as string);

        it('keeps the connection when the edits of another window are to stay', async () => {
            mocks.client.call.mockResolvedValue(true);
            mocks.platform.confirm.mockResolvedValue(false);
            expect(await confirmDisconnect()('clean', everywhere)).toBe(false);
            expect(mocks.client.call).toHaveBeenCalledWith('is_open_elsewhere', {
                connectionId: 'clean',
            });
            expect(asked()).toEqual(['editor.discardEditsElsewhereMessage']);
            expect(mocks.guardConnection).not.toHaveBeenCalled();
        });

        it('asks once about the edits here and in another window', async () => {
            mocks.client.call.mockResolvedValue(true);
            mocks.platform.confirm.mockResolvedValue(true);
            expect(await confirmDisconnect()('edited', everywhere)).toBe(true);
            expect(asked()).toEqual([
                'editor.discardEditsOnCloseMessage\n\neditor.discardEditsElsewhereMessage',
            ]);
            expect(mocks.guardConnection).toHaveBeenCalledOnce();
        });

        it('asks nothing when no other window has the connection', async () => {
            mocks.client.call.mockResolvedValue(false);
            expect(await confirmDisconnect()('clean', everywhere)).toBe(true);
            expect(mocks.platform.confirm).not.toHaveBeenCalled();
        });

        it('asks when the other windows cannot be checked', async () => {
            const logged = vi.spyOn(console, 'error').mockImplementation(() => {});
            mocks.client.call.mockRejectedValue(new Error('no answer'));
            mocks.platform.confirm.mockResolvedValue(false);
            expect(await confirmDisconnect()('clean', everywhere)).toBe(false);
            expect(asked()).toEqual(['editor.discardEditsElsewhereMessage']);
            logged.mockRestore();
        });
    });

    it('does not mention other windows when only this one disconnects', async () => {
        mocks.client.call.mockResolvedValue(true);
        expect(await confirmDisconnect()('clean')).toBe(true);
        expect(mocks.client.call).not.toHaveBeenCalled();
        expect(mocks.platform.confirm).not.toHaveBeenCalled();
    });
});
