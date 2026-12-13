import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { PanicBar } from './PanicBar';

describe('PanicBar', () => {
  afterEach(() => {
    cleanup();
  });

  it('dispatches stop command synchronously before animation state changes', () => {
    const order: string[] = [];

    render(
      <PanicBar
        activeVoices={2}
        onPanicStop={() => order.push('stop')}
        onPanicAnimationStart={() => order.push('animate')}
      />,
    );

    const panicBtn = screen.getByRole('button', { name: /PANIC STOP ALL/i });
    fireEvent.click(panicBtn);

    expect(order).toEqual(['stop', 'animate']);
    expect(screen.getByRole('region', { name: /Emergency audio stop/i }).getAttribute('data-panicking')).toBe('true');
  });
});
