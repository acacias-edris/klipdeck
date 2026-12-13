import { memo } from 'react';

export interface KlipDeckLogoProps {
  size?: number;
}

export const KlipDeckLogo = memo(function KlipDeckLogo({ size = 28 }: KlipDeckLogoProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 28 28"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
    >
      <rect
        x="1"
        y="1"
        width="26"
        height="26"
        rx="6"
        fill="var(--bg-canvas)"
        stroke="var(--border-default)"
        strokeWidth="1.5"
      />
      <rect x="6" y="7" width="3" height="14" rx="1.5" fill="var(--text-primary)" />
      <path
        d="M11 14L16.5 7.5"
        stroke="var(--accent-primary)"
        strokeWidth="2.4"
        strokeLinecap="round"
      />
      <path
        d="M11 14L16.5 20.5"
        stroke="var(--accent-primary)"
        strokeWidth="2.4"
        strokeLinecap="round"
      />
      <rect x="19" y="10" width="2.5" height="8" rx="1.25" fill="var(--accent-primary)" />
      <rect x="19" y="6.5" width="2.5" height="2" rx="1" fill="var(--text-secondary)" />
    </svg>
  );
});
