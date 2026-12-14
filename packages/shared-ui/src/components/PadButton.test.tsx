import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { PadButton } from './PadButton';

describe('PadButton', () => {
  afterEach(() => {
    cleanup();
  });

  it('applies hit flash on start event and alternates class on RESTART to replay flash', () => {
    const { rerender } = render(
      <PadButton
        id="pad-1"
        title="Airhorn"
        mode="Restart"
        lufs={-14.0}
        durationSec={1.4}
        isPlaying={false}
        triggerNonce={0}
      />,
    );

    const button = screen.getByRole('button', { name: /Airhorn/i });
    expect(button.getAttribute('data-hit-flash')).toBe('none');

    rerender(
      <PadButton
        id="pad-1"
        title="Airhorn"
        mode="Restart"
        lufs={-14.0}
        durationSec={1.4}
        isPlaying={true}
        startedAtMs={100}
        triggerNonce={1}
      />,
    );
    expect(button.getAttribute('data-hit-flash')).toBe('odd');
    expect(button.className).toContain('hitFlashOdd');

    rerender(
      <PadButton
        id="pad-1"
        title="Airhorn"
        mode="Restart"
        lufs={-14.0}
        durationSec={1.4}
        isPlaying={true}
        startedAtMs={300}
        triggerNonce={2}
      />,
    );
    expect(button.getAttribute('data-hit-flash')).toBe('even');
    expect(button.className).toContain('hitFlashEven');
  });

  it('shows neutral LUFS N/A on failed analysis and honors compensated lufsGainDb identically', () => {
    const { rerender } = render(
      <PadButton
        id="pad-silent"
        title="Silent Clip"
        mode="OneShot"
        lufs={-70.0}
        lufsGainDb={0}
        durationSec={1.0}
      />,
    );
    expect(screen.getByText('LUFS N/A')).toBeTruthy();

    rerender(
      <PadButton
        id="pad-normalized"
        title="Normalized Clip"
        mode="OneShot"
        lufs={-17.2}
        lufsGainDb={3.2}
        durationSec={1.0}
      />,
    );
    expect(screen.queryByText(/-17\.2 LUFS/i)).toBeNull();
    expect(screen.queryByText(/LUFS N\/A/i)).toBeNull();
  });
});
