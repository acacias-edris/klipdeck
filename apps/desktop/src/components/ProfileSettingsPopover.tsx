import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  HotkeyRecorder,
  formatShortcutBadge,
  type BoardProfile,
} from '@klipdeck/shared-ui';
import type { AutoProfileRule, PttConfig, ShortcutSettings } from '../types/ipc';
import { useModalFocusTrap } from '../utils/a11y';
import styles from './ProfileSettingsPopover.module.css';

export interface ProfileSettingsPopoverProps {
  isOpen: boolean;
  activeProfile?: BoardProfile;
  profiles: BoardProfile[];
  shortcutSettings: ShortcutSettings;
  shortcutUpdateError: string | null;
  pttConfig: PttConfig;
  autoProfileRules: AutoProfileRule[];
  onClose: () => void;
  onChangeToggleShortcut: (next: string | null) => void;
  onToggleChime: (enabled: boolean) => void;
  onRecordingChange: (recording: boolean) => void;
  onClearShortcutError: () => void;
  onToggleProfilePtt: () => void;
  onChangePttKey: (next: string | null) => void;
  onChangePttTailMs: (tailMs: number) => void;
  onToggleAutoRule: (ruleId: string) => void;
  onChangeRuleTargetProfile: (ruleId: string, targetProfileId: string) => void;
  onOpenQrPairing: () => void;
}

const TAIL_MS_OPTIONS = [50, 100, 150, 250] as const;

export const ProfileSettingsPopover = memo(function ProfileSettingsPopover({
  isOpen,
  activeProfile,
  profiles,
  shortcutSettings,
  shortcutUpdateError,
  pttConfig,
  autoProfileRules,
  onClose,
  onChangeToggleShortcut,
  onToggleChime,
  onRecordingChange,
  onClearShortcutError,
  onToggleProfilePtt,
  onChangePttKey,
  onChangePttTailMs,
  onToggleAutoRule,
  onChangeRuleTargetProfile,
  onOpenQrPairing,
}: ProfileSettingsPopoverProps) {
  const panelRef = useRef<HTMLDivElement>(null);
  const closeBtnRef = useRef<HTMLButtonElement>(null);
  const [isRecordingAnyKey, setIsRecordingAnyKey] = useState(false);

  useModalFocusTrap(isOpen, panelRef, closeBtnRef);

  const handleRecordingChange = useCallback(
    (recording: boolean) => {
      setIsRecordingAnyKey(recording);
      onRecordingChange(recording);
    },
    [onRecordingChange],
  );

  useEffect(() => {
    if (!isOpen) {
      setIsRecordingAnyKey(false);
    }
  }, [isOpen]);

  useEffect(() => {
    if (!isOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.shiftKey && !isRecordingAnyKey && !event.defaultPrevented) {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [isOpen, isRecordingAnyKey, onClose]);

  const padReservedShortcuts = useMemo(() => {
    const reserved: Array<{ shortcut: string; reason: string }> = [];
    for (const profile of profiles) {
      for (const board of profile.boards) {
        for (const pad of board.pads) {
          if (pad.hotkey && pad.hotkey.trim()) {
            reserved.push({
              shortcut: pad.hotkey,
              reason: `Already bound to pad “${pad.title}” (${profile.name}).`,
            });
          }
        }
      }
    }
    return reserved;
  }, [profiles]);

  if (!isOpen) return null;

  const isProfilePttEnabled = Boolean(
    activeProfile &&
      pttConfig.enabled &&
      pttConfig.enabled_profile_ids.includes(activeProfile.id),
  );
  const enabledRulesCount = autoProfileRules.filter((r) => r.enabled).length;
  const hasOsIssues =
    !shortcutSettings.os_supported || shortcutSettings.registration_errors.length > 0;

  return (
    <div
      className={styles.backdrop}
      role="presentation"
      onClick={(event) => {
        if (event.target === event.currentTarget) {
          onClose();
        }
      }}
    >
      <div
        ref={panelRef}
        id="profile-settings-popover"
        className={styles.panel}
        role="dialog"
        aria-modal="true"
        aria-label="Global shortcut and profile settings"
      >
        <header className={styles.header}>
          <div className={styles.headerTitleGroup}>
            <h2 className={styles.title}>Profile &amp; Shortcut Settings</h2>
            <span className={styles.subtitle}>
              Active profile: <strong>{activeProfile?.name ?? 'Default'}</strong>
            </span>
          </div>
          <button
            ref={closeBtnRef}
            type="button"
            className={styles.closeBtn}
            onClick={onClose}
          >
            Done
          </button>
        </header>

        <section className={styles.section} aria-label="Global shortcuts">
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>Global Shortcuts</h3>
            <span className={styles.panicMeta}>
              Panic Stop:{' '}
              <kbd className={styles.kbd}>
                {formatShortcutBadge(shortcutSettings.panic_shortcut)}
              </kbd>
            </span>
          </div>

          <HotkeyRecorder
            label="Master Toggle Hotkeys Shortcut"
            value={shortcutSettings.toggle_hotkeys_shortcut}
            panicShortcut={shortcutSettings.panic_shortcut}
            reservedShortcuts={padReservedShortcuts}
            externalError={shortcutUpdateError}
            compact
            onRecordingChange={handleRecordingChange}
            onChange={(next) => {
              onClearShortcutError();
              onChangeToggleShortcut(next);
            }}
          />

          <label className={styles.switchRow}>
            <input
              type="checkbox"
              className={styles.checkbox}
              checked={shortcutSettings.hotkey_toggle_chime_enabled}
              onChange={(event) => onToggleChime(event.target.checked)}
            />
            <span className={styles.switchCopy}>
              <span className={styles.switchTitle}>Monitor-only toggle chime</span>
              <span className={styles.switchDesc}>
                Plays a soft headphone-only tone when pausing/resuming hotkeys (never sent to
                Virtual Mic / Discord).
              </span>
            </span>
          </label>

          <div
            className={`${styles.osNoteBox} ${hasOsIssues ? styles.osNoteBoxWarn : ''}`}
            role={hasOsIssues ? 'status' : undefined}
          >
            <div className={styles.osNoteHeader}>
              <strong className={styles.osNoteTitle}>
                {!shortcutSettings.os_supported
                  ? 'Wayland / Headless Hook Limitation'
                  : shortcutSettings.registration_errors.length > 0
                    ? `${shortcutSettings.registration_errors.length} Shortcut Registration Warning(s)`
                    : 'Elevated Games & Wayland Note'}
              </strong>
              <button type="button" className={styles.qrFallbackBtn} onClick={() => {
                onClose();
                onOpenQrPairing();
              }}>
                Open QR Phone PWA
              </button>
            </div>
            <p className={styles.osNoteText}>
              {!shortcutSettings.os_supported
                ? 'OS global shortcuts are restricted in this Wayland/headless session. Pair your phone over LAN or USB ADB for zero-restriction instant pad triggers.'
                : shortcutSettings.registration_errors.length > 0
                  ? shortcutSettings.registration_errors[0].message
                  : 'On Linux Wayland or Windows games running as Administrator (UIPI), OS keyboard hooks may be blocked. Use Pair Phone (QR PWA) as your reliable sidecar trigger surface.'}
            </p>
          </div>
        </section>

        <section className={styles.section} aria-label="Profile Auto Push-to-Talk">
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>Opt-In Auto Push-to-Talk</h3>
            <button
              type="button"
              className={`${styles.pttToggleBtn} ${
                isProfilePttEnabled ? styles.pttToggleBtnActive : ''
              }`}
              aria-pressed={isProfilePttEnabled}
              disabled={!activeProfile}
              onClick={onToggleProfilePtt}
            >
              <span className={styles.pttIndicator} aria-hidden="true" />
              <span>{isProfilePttEnabled ? 'ON for Profile' : 'OFF'}</span>
            </button>
          </div>

          <p className={styles.plainExplain}>
            Automatically holds your Discord or game Push-to-Talk key while soundboard SFX play so
            teammates hear clips cleanly without switching to Open Mic.
          </p>

          <div className={styles.pttGrid}>
            <div className={styles.pttKeyCell}>
              <HotkeyRecorder
                label="Auto-PTT Key"
                variant="ptt"
                value={pttConfig.ptt_key}
                placeholder="Click to bind V / Mouse4…"
                compact
                onRecordingChange={handleRecordingChange}
                onChange={onChangePttKey}
              />
            </div>

            <div className={styles.tailField}>
              <span className={styles.tailLabel}>Release Tail</span>
              <div className={styles.tailPills} role="group" aria-label="PTT release tail duration">
                {TAIL_MS_OPTIONS.map((ms) => {
                  const selected = pttConfig.release_tail_ms === ms;
                  return (
                    <button
                      key={ms}
                      type="button"
                      className={`${styles.tailPill} ${selected ? styles.tailPillActive : ''}`}
                      aria-pressed={selected}
                      onClick={() => onChangePttTailMs(ms)}
                    >
                      {ms}ms
                    </button>
                  );
                })}
              </div>
            </div>
          </div>

          <div
            className={`${styles.antiCheatBanner} ${
              isProfilePttEnabled ? styles.antiCheatBannerActive : ''
            }`}
            role={isProfilePttEnabled ? 'alert' : undefined}
          >
            <div className={styles.antiCheatHeader}>
              <strong className={styles.antiCheatTitle}>
                Anti-Cheat &amp; UIPI Notice (Riot Vanguard, Faceit, EAC, BattlEye)
              </strong>
              {isProfilePttEnabled ? (
                <button
                  type="button"
                  className={styles.antiCheatDisableBtn}
                  onClick={onToggleProfilePtt}
                >
                  Disable Auto-PTT
                </button>
              ) : null}
            </div>
            <p className={styles.antiCheatCopy}>
              Uses standard OS key events only (never injects DLLs or hooks game processes).
              Strict kernel anti-cheat systems may block synthetic PTT keys — keep Auto-PTT OFF
              for protected titles and use the QR Phone PWA instead.
            </p>
          </div>
        </section>

        <section className={styles.section} aria-label="Foreground Auto-Profile Rules">
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>
              Auto-Profile Window Rules ({enabledRulesCount}/{autoProfileRules.length})
            </h3>
            <span className={styles.sectionMeta}>1 Hz foreground matcher</span>
          </div>

          {autoProfileRules.length === 0 ? (
            <p className={styles.emptyRules}>
              No Auto-Profile rules loaded in preview mode.
            </p>
          ) : (
            <div className={styles.rulesList}>
              {autoProfileRules.map((rule) => {
                const hasBoundProfile = profiles.some(
                  (profile) => profile.id === rule.target_profile_id,
                );
                return (
                  <div
                    key={rule.id}
                    className={`${styles.ruleRow} ${!rule.enabled ? styles.ruleRowDisabled : ''}`}
                  >
                    <label className={styles.ruleToggleLabel}>
                      <input
                        type="checkbox"
                        className={styles.checkbox}
                        checked={rule.enabled}
                        onChange={() => onToggleAutoRule(rule.id)}
                      />
                      <span className={styles.ruleAppName}>{rule.app_name}</span>
                    </label>
                    <code className={styles.rulePattern}>{rule.window_title_pattern}</code>
                    <div className={styles.ruleSelectWrap}>
                      <select
                        aria-label={`Target profile for ${rule.app_name}`}
                        className={`${styles.profileSelect} ${
                          !hasBoundProfile ? styles.profileSelectMissing : ''
                        }`}
                        value={rule.target_profile_id}
                        onChange={(e) => onChangeRuleTargetProfile(rule.id, e.target.value)}
                      >
                        {!hasBoundProfile ? (
                          <option value={rule.target_profile_id}>
                            Unlinked ({rule.target_profile_id})
                          </option>
                        ) : null}
                        {profiles.map((profile) => (
                          <option key={profile.id} value={profile.id}>
                            {profile.name}
                          </option>
                        ))}
                      </select>
                      {!hasBoundProfile ? (
                        <span className={styles.ruleMissingNote}>
                          Profile missing — create or pick one above
                        </span>
                      ) : null}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </section>
      </div>
    </div>
  );
});
