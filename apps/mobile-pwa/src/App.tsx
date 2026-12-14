import { useCallback, useEffect } from 'react';
import { applyTheme, getStoredTheme, type ViewPreviewState } from '@klipdeck/shared-ui';
import { useDeckSocket } from './hooks/useDeckSocket';
import { PadGrid } from './views/PadGrid';

function readPreviewState(): ViewPreviewState {
  const param = new URLSearchParams(window.location.search).get('preview');
  if (param === 'loading' || param === 'empty' || param === 'error') {
    return param;
  }
  return 'default';
}

export function App() {
  const previewState = readPreviewState();
  const socket = useDeckSocket({ enabled: previewState === 'default' });
  const { requestClipSnapshot } = socket;

  useEffect(() => {
    applyTheme(getStoredTheme());
  }, []);

  const handleRequestClip10s = useCallback(() => {
    requestClipSnapshot(10000);
  }, [requestClipSnapshot]);

  return (
    <PadGrid
      profiles={socket.profiles}
      activeProfileId={socket.activeProfileId}
      activeBoardId={socket.activeBoardId}
      busStates={socket.busStates}
      autoDuckingEnabled={socket.autoDuckingEnabled}
      padRuntime={socket.padRuntime}
      connectionStatus={socket.connectionStatus}
      isOffline={socket.isOffline}
      hasSyncedOnce={socket.hasSyncedOnce}
      audioHealth={socket.audioHealth}
      previewState={previewState}
      clipModalOpen={socket.clipModalOpen}
      clipPreview={socket.clipPreview}
      clipStatus={socket.clipStatus}
      clipError={socket.clipError}
      subscribeVuLevels={socket.subscribeVuLevels}
      onTriggerPad={socket.triggerPad}
      onReleasePad={socket.releasePad}
      onPlaybackComplete={socket.completeLocalPlayback}
      onPanicStop={socket.panicStopAll}
      onSetBusGain={socket.setBusGain}
      onRequestClipSnapshot={handleRequestClip10s}
      onSaveAndPlayClip={socket.saveAndPlayClip}
      onCloseClipper={socket.closeClipper}
      onReconnect={socket.reconnectNow}
    />
  );
}
