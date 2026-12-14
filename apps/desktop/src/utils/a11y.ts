import { useEffect, type KeyboardEvent as ReactKeyboardEvent, type RefObject } from 'react';

const FOCUSABLE_SELECTOR = [
  'a[href]',
  'button:not(:disabled)',
  'input:not(:disabled):not([type="hidden"])',
  'select:not(:disabled)',
  'textarea:not(:disabled)',
  '[tabindex]:not([tabindex="-1"])',
].join(', ');

function getFocusableElements(container: HTMLElement): HTMLElement[] {
  return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
    (el) => el.offsetParent !== null || el === document.activeElement,
  );
}

/**
 * Traps Tab/Shift+Tab keyboard focus inside a modal dialog container.
 */
export function trapFocusInContainer(container: HTMLElement | null, event: KeyboardEvent): void {
  if (event.key !== 'Tab' || !container) return;
  const focusable = getFocusableElements(container);
  if (focusable.length === 0) {
    event.preventDefault();
    return;
  }
  const first = focusable[0];
  const last = focusable[focusable.length - 1];
  const active = document.activeElement as HTMLElement | null;

  if (event.shiftKey) {
    if (!active || !container.contains(active) || active === first) {
      event.preventDefault();
      last.focus();
    }
  } else if (!active || !container.contains(active) || active === last) {
    event.preventDefault();
    first.focus();
  }
}

/**
 * Moves focus into an opened modal dialog and traps Tab navigation while open.
 */
export function useModalFocusTrap(
  isOpen: boolean,
  containerRef: RefObject<HTMLElement | null>,
  initialFocusRef?: RefObject<HTMLElement | null>,
): void {
  useEffect(() => {
    if (!isOpen) return;

    const rafId = requestAnimationFrame(() => {
      if (initialFocusRef?.current) {
        initialFocusRef.current.focus();
        return;
      }
      const container = containerRef.current;
      if (!container) return;
      const focusable = getFocusableElements(container);
      focusable[0]?.focus();
    });

    const onKeyDown = (event: KeyboardEvent) => {
      trapFocusInContainer(containerRef.current, event);
    };

    document.addEventListener('keydown', onKeyDown);
    return () => {
      cancelAnimationFrame(rafId);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [containerRef, initialFocusRef, isOpen]);
}

/**
 * Implements ARIA APG roving focus for horizontal role="tablist" containers.
 */
export function handleTablistKeyDown(event: ReactKeyboardEvent<HTMLElement>): void {
  const keys = ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End'];
  if (!keys.includes(event.key)) return;

  const tabs = Array.from(
    event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="tab"]:not(:disabled)'),
  );
  if (tabs.length === 0) return;

  const currentIndex = tabs.findIndex((tab) => tab === document.activeElement);
  const startIndex = currentIndex === -1 ? 0 : currentIndex;

  let nextIndex = startIndex;
  if (event.key === 'ArrowRight' || event.key === 'ArrowDown') {
    nextIndex = (startIndex + 1) % tabs.length;
  } else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') {
    nextIndex = (startIndex - 1 + tabs.length) % tabs.length;
  } else if (event.key === 'Home') {
    nextIndex = 0;
  } else if (event.key === 'End') {
    nextIndex = tabs.length - 1;
  }

  event.preventDefault();
  const nextTab = tabs[nextIndex];
  nextTab?.focus();
  nextTab?.click();
}
