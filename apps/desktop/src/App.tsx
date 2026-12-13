import type { ViewPreviewState } from '@klipdeck/shared-ui';
import { INITIAL_BUS_FADERS, INITIAL_BUS_METERS, DECK_PROFILES } from './mocks/deckFixtures';
import { DeckStudio } from './views/DeckStudio';

function readPreviewState(): ViewPreviewState {
  const param = new URLSearchParams(window.location.search).get('preview');
  if (param === 'loading' || param === 'empty' || param === 'error') {
    return param;
  }
  return 'default';
}

export function App() {
  return (
    <DeckStudio
      profiles={DECK_PROFILES}
      initialFaders={INITIAL_BUS_FADERS}
      initialMeters={INITIAL_BUS_METERS}
      initialPreviewState={readPreviewState()}
    />
  );
}
