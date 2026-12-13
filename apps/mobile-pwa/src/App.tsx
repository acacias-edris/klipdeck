import type { ViewPreviewState } from '@klipdeck/shared-ui';
import {
  DECK_PROFILES,
  INITIAL_BUS_FADERS,
  INITIAL_BUS_METERS,
} from '../../desktop/src/mocks/deckFixtures';
import { PadGrid } from './views/PadGrid';

function readPreviewState(): ViewPreviewState {
  const param = new URLSearchParams(window.location.search).get('preview');
  if (param === 'loading' || param === 'empty' || param === 'error') {
    return param;
  }
  return 'default';
}

export function App() {
  return (
    <PadGrid
      profiles={DECK_PROFILES}
      initialFaders={INITIAL_BUS_FADERS}
      initialMeters={INITIAL_BUS_METERS}
      initialPreviewState={readPreviewState()}
    />
  );
}
