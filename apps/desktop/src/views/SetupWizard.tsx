import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { WatchdogState } from '@klipdeck/shared-ui';
import { handleTablistKeyDown, useModalFocusTrap } from '../utils/a11y';
import styles from './SetupWizard.module.css';

export type AudioHealthOverallStatus = 'healthy' | 'warning' | 'error';

export interface DiscordChecklistItem {
  id: string;
  title: string;
  recommended_setting: string;
  why: string;
  completed: boolean;
}

export interface AudioHealthReport {
  overall_status: AudioHealthOverallStatus;
  virtual_mic_detected: boolean;
  virtual_mic_name: string | null;
  virtual_mic_details: string;
  watchdog_state: WatchdogState;
  silent_zero_mic_detected: boolean;
  bluetooth_hfp_detected: boolean;
  bluetooth_hfp_details: string | null;
  exclusive_mode_risk: boolean;
  exclusive_mode_details: string | null;
  diagnostic_tone_played: boolean;
  loopback_verified: boolean;
  sample_rate_hz: number;
  discord_checklist: DiscordChecklistItem[];
  remediation_steps: string[];
}

export interface SetupWizardProps {
  isOpen: boolean;
  onClose: () => void;
  report: AudioHealthReport | null;
  isRunning: boolean;
  errorMessage?: string | null;
  onRunCheck: () => void | Promise<void>;
  onToggleChecklistItem?: (itemId: string) => void;
}

type WizardStep = 1 | 2 | 3;

const WIZARD_STEPS: ReadonlyArray<{ step: WizardStep; label: string }> = [
  { step: 1, label: 'Virtual Mic & Privacy' },
  { step: 2, label: 'Loopback & Devices' },
  { step: 3, label: 'Discord Checklist' },
];

function AlertTriangleIcon({ className }: { className?: string }) {
  return (
    <svg
      className={className}
      width="16"
      height="16"
      viewBox="0 0 16 16"
      fill="none"
      aria-hidden="true"
    >
      <path
        d="M8 2.2L14.2 13.2H1.8L8 2.2Z"
        stroke="currentColor"
        strokeWidth="1.75"
        strokeLinejoin="round"
      />
      <path d="M8 6.2V9.4" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" />
      <circle cx="8" cy="11.4" r="0.85" fill="currentColor" />
    </svg>
  );
}

function CheckCircleIcon({ className }: { className?: string }) {
  return (
    <svg
      className={className}
      width="16"
      height="16"
      viewBox="0 0 16 16"
      fill="none"
      aria-hidden="true"
    >
      <circle cx="8" cy="8" r="6.25" stroke="currentColor" strokeWidth="1.75" />
      <path
        d="M5.2 8.2L7.1 10.1L10.9 6.1"
        stroke="currentColor"
        strokeWidth="1.75"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function formatWatchdogLabel(state: WatchdogState): string {
  switch (state) {
    case 'Active':
      return 'Active';
    case 'FallbackDummyClock':
      return 'Silent Clock';
    case 'Rebinding':
      return 'Rebinding';
  }
}

export const SetupWizard = memo(function SetupWizard({
  isOpen,
  onClose,
  report,
  isRunning,
  errorMessage = null,
  onRunCheck,
  onToggleChecklistItem,
}: SetupWizardProps) {
  const [activeStep, setActiveStep] = useState<WizardStep>(1);
  const [localCompletedMap, setLocalCompletedMap] = useState<Record<string, boolean>>({});
  const modalRef = useRef<HTMLDivElement>(null);
  const closeBtnRef = useRef<HTMLButtonElement>(null);

  useModalFocusTrap(isOpen, modalRef, closeBtnRef);

  useEffect(() => {
    setLocalCompletedMap({});
  }, [report]);

  useEffect(() => {
    if (!isOpen) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        onClose();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [isOpen, onClose]);

  const checklistItems = useMemo(() => {
    if (!report) return [];
    if (onToggleChecklistItem) return report.discord_checklist;
    return report.discord_checklist.map((item) => ({
      ...item,
      completed:
        item.id in localCompletedMap ? localCompletedMap[item.id] : item.completed,
    }));
  }, [localCompletedMap, onToggleChecklistItem, report]);

  const handleToggleChecklist = useCallback(
    (itemId: string, currentCompleted: boolean) => {
      if (onToggleChecklistItem) {
        onToggleChecklistItem(itemId);
        return;
      }
      setLocalCompletedMap((prev) => ({
        ...prev,
        [itemId]: !currentCompleted,
      }));
    },
    [onToggleChecklistItem],
  );

  if (!isOpen) return null;

  const completedCount = checklistItems.filter((item) => item.completed).length;

  const step1HasIssue = Boolean(
    report &&
      (!report.virtual_mic_detected ||
        report.silent_zero_mic_detected ||
        report.watchdog_state !== 'Active'),
  );
  const step2HasIssue = Boolean(
    report &&
      (report.bluetooth_hfp_detected ||
        report.exclusive_mode_risk ||
        !report.loopback_verified),
  );
  const step3Complete =
    checklistItems.length > 0 && completedCount === checklistItems.length;

  const badgeLabel = isRunning
    ? 'CHECKING AUDIO'
    : errorMessage && !report
      ? 'CHECK FAILED'
      : report
        ? report.overall_status === 'healthy'
          ? 'HEALTHY'
          : report.overall_status === 'warning'
            ? 'ACTION NEEDED'
            : 'AUDIO BLOCKED'
        : 'NOT CHECKED';

  const badgeClass = isRunning
    ? styles.statusRunning
    : errorMessage && !report
      ? styles.statusError
      : report
        ? report.overall_status === 'healthy'
          ? styles.statusHealthy
          : report.overall_status === 'warning'
            ? styles.statusWarning
            : styles.statusError
        : '';

  return (
    <div className={styles.backdrop} role="presentation" onClick={onClose}>
      <div
        ref={modalRef}
        className={styles.modal}
        role="dialog"
        aria-modal="true"
        aria-labelledby="setup-wizard-title"
        onClick={(event) => event.stopPropagation()}
      >
        <div className={styles.header}>
          <div className={styles.titleRow}>
            <h2 id="setup-wizard-title" className={styles.title}>
              Audio Setup &amp; Health Check
            </h2>
            <span className={`${styles.statusBadge} ${badgeClass}`} aria-live="polite">
              <span className={styles.statusDot} aria-hidden="true" />
              {badgeLabel}
            </span>
          </div>

          <button
            ref={closeBtnRef}
            type="button"
            className={styles.closeBtn}
            onClick={onClose}
          >
            Close
          </button>
        </div>

        <p className={styles.subtitle}>
          Verify your virtual mic, check for OS silent-zero privacy blocks, test the 400 ms loopback
          path, and configure Discord voice settings.
        </p>

        <div
          className={styles.stepper}
          role="tablist"
          aria-label="Audio setup wizard steps"
          onKeyDown={handleTablistKeyDown}
        >
          {WIZARD_STEPS.map(({ step, label }) => {
            const selected = activeStep === step;
            let metaText = '';
            let metaToneClass = '';
            if (report && !isRunning) {
              if (step === 1) {
                metaText = step1HasIssue ? 'ISSUE' : 'OK';
                metaToneClass = step1HasIssue ? styles.stepMetaError : styles.stepMetaHealthy;
              } else if (step === 2) {
                metaText = step2HasIssue ? 'WARN' : 'OK';
                metaToneClass = step2HasIssue ? styles.stepMetaWarning : styles.stepMetaHealthy;
              } else {
                metaText = `${completedCount}/${checklistItems.length}`;
                metaToneClass = step3Complete ? styles.stepMetaHealthy : styles.stepMetaWarning;
              }
            }

            return (
              <button
                key={step}
                id={`setup-step-tab-${step}`}
                type="button"
                role="tab"
                aria-selected={selected}
                aria-controls={`setup-step-panel-${step}`}
                tabIndex={selected ? 0 : -1}
                className={`${styles.stepTab} ${selected ? styles.stepTabActive : ''}`}
                onClick={() => setActiveStep(step)}
              >
                <span className={styles.stepTabMain}>
                  <span className={styles.stepNum}>{step}</span>
                  <span className={styles.stepTabLabel}>{label}</span>
                </span>
                {metaText ? (
                  <span className={`${styles.stepMeta} ${metaToneClass}`}>{metaText}</span>
                ) : null}
              </button>
            );
          })}
        </div>

        {isRunning ? (
          <div className={styles.loadingPanel} role="status" aria-live="polite">
            <div className={styles.loadingHeader}>
              <span className={styles.loadingTitle}>Running 15s Audio Health Check…</span>
              <span className={styles.loadingSub}>
                Sampling 500 ms input for silent-zero blocks, playing a 400 ms test tone, and
                checking Bluetooth HFP and Exclusive Mode.
              </span>
            </div>
            <div className={styles.skeletonList} aria-hidden="true">
              <div className={styles.skeletonRow} />
              <div className={styles.skeletonRow} />
              <div className={styles.skeletonRow} />
            </div>
          </div>
        ) : errorMessage && !report ? (
          <div className={styles.errorBanner} role="alert">
            <div className={styles.errorHeader}>
              <AlertTriangleIcon />
              <span>Audio Health Check Failed</span>
            </div>
            <p className={styles.errorCopy}>{errorMessage}</p>
            <button
              type="button"
              className={styles.retryBtn}
              onClick={() => void onRunCheck()}
            >
              Retry Health Check
            </button>
          </div>
        ) : !report ? (
          <section
            className={styles.emptyPanel}
            role="region"
            aria-label="Audio health check not run"
          >
            <h3 className={styles.emptyTitle}>No Health Check Run Yet</h3>
            <p className={styles.emptyCopy}>
              Run the 15-second diagnostic to verify your virtual mic, detect OS privacy blocks,
              play a 400 ms loopback tone, and check Discord settings.
            </p>
            <button
              type="button"
              className={styles.primaryBtn}
              onClick={() => void onRunCheck()}
            >
              Run Health Check
            </button>
          </section>
        ) : (
          <div
            id={`setup-step-panel-${activeStep}`}
            role="tabpanel"
            aria-labelledby={`setup-step-tab-${activeStep}`}
            className={styles.stepBody}
          >
            {errorMessage ? (
              <div className={styles.errorBanner} role="alert">
                <div className={styles.errorHeader}>
                  <AlertTriangleIcon />
                  <span>Latest Health Check Failed</span>
                </div>
                <p className={styles.errorCopy}>{errorMessage}</p>
                <button
                  type="button"
                  className={styles.retryBtn}
                  onClick={() => void onRunCheck()}
                >
                  Retry Health Check
                </button>
              </div>
            ) : null}

            {activeStep === 1 ? (
              <>
                {report.silent_zero_mic_detected ? (
                  <div className={styles.silentZeroBanner} role="alert">
                    <div className={styles.silentZeroHeader}>
                      <AlertTriangleIcon />
                      <span>Microphone Blocked by OS Privacy Settings</span>
                    </div>
                    <p className={styles.silentZeroCopy}>
                      KlipDeck read pure 0.0 digital silence for 500 ms without a device error. On
                      Windows 11, open{' '}
                      <strong>
                        Settings → Privacy &amp; security → Microphone → Let desktop apps access
                        your microphone
                      </strong>
                      . On Linux, check PipeWire input mute and headset mic switches.
                    </p>
                    <div className={styles.silentZeroActions}>
                      <button
                        type="button"
                        className={styles.retryBtn}
                        onClick={() => void onRunCheck()}
                      >
                        Re-Run Check
                      </button>
                    </div>
                  </div>
                ) : (
                  <div className={styles.okBanner} role="status">
                    <CheckCircleIcon className={styles.okIcon} />
                    <div className={styles.okContent}>
                      <span className={styles.okTitle}>Microphone Signal Active</span>
                      <p className={styles.okCopy}>
                        Non-zero input samples confirmed across the 500 ms capture window.
                      </p>
                    </div>
                  </div>
                )}

                <div className={styles.diagGrid}>
                  <div
                    className={`${styles.diagCard} ${
                      !report.virtual_mic_detected ? styles.diagCardDanger : ''
                    }`}
                  >
                    <div className={styles.diagHeader}>
                      <span className={styles.diagTitle}>Virtual Mic Endpoint</span>
                      <span
                        className={`${styles.diagPill} ${
                          report.virtual_mic_detected
                            ? styles.diagPillOk
                            : styles.diagPillDanger
                        }`}
                      >
                        {report.virtual_mic_detected ? 'DETECTED' : 'MISSING'}
                      </span>
                    </div>
                    <span className={styles.diagValue}>
                      {report.virtual_mic_name ?? 'No Virtual Mic Bound'}
                    </span>
                    <p className={styles.diagCopy}>{report.virtual_mic_details}</p>
                  </div>

                  <div
                    className={`${styles.diagCard} ${
                      report.watchdog_state !== 'Active' ? styles.diagCardWarn : ''
                    }`}
                  >
                    <div className={styles.diagHeader}>
                      <span className={styles.diagTitle}>Audio Watchdog</span>
                      <span
                        className={`${styles.diagPill} ${
                          report.watchdog_state === 'Active'
                            ? styles.diagPillOk
                            : styles.diagPillWarn
                        }`}
                      >
                        {formatWatchdogLabel(report.watchdog_state)}
                      </span>
                    </div>
                    <span className={styles.diagValue}>{report.watchdog_state}</span>
                    <p className={styles.diagCopy}>
                      {report.watchdog_state === 'Active'
                        ? 'Audio callbacks are firing within the 500 ms watchdog budget.'
                        : 'Callback heartbeat stalled (>500 ms). Switched to silent clock until devices rebind.'}
                    </p>
                  </div>
                </div>

                {report.remediation_steps.length > 0 ? (
                  <div className={styles.remediationBox}>
                    <h3 className={styles.sectionHeading}>Recommended Fixes</h3>
                    <ol className={styles.remediationList}>
                      {report.remediation_steps.map((stepText, idx) => (
                        <li key={idx}>{stepText}</li>
                      ))}
                    </ol>
                  </div>
                ) : null}
              </>
            ) : null}

            {activeStep === 2 ? (
              <>
                <div className={styles.loopbackHeader}>
                  <div className={styles.loopbackSummary}>
                    <h3 className={styles.sectionHeading}>Live 400 ms Loopback Test</h3>
                    <p className={styles.diagCopy}>
                      Plays a 400 ms test tone through the 48 kHz internal graph and verifies
                      virtual mic loopback routing.
                    </p>
                  </div>
                  <button
                    type="button"
                    className={styles.primaryBtn}
                    disabled={isRunning}
                    onClick={() => void onRunCheck()}
                  >
                    Run Health Check
                  </button>
                </div>

                <div className={styles.telemetryRow}>
                  <div className={styles.telemetryCell}>
                    <span className={styles.telemetryLabel}>400 ms Test Tone</span>
                    <span
                      className={`${styles.telemetryValue} ${
                        report.diagnostic_tone_played ? styles.telemetryOk : styles.telemetryWarn
                      }`}
                    >
                      {report.diagnostic_tone_played ? 'Played' : 'Not Played'}
                    </span>
                  </div>
                  <div className={styles.telemetryCell}>
                    <span className={styles.telemetryLabel}>Loopback Path</span>
                    <span
                      className={`${styles.telemetryValue} ${
                        report.loopback_verified ? styles.telemetryOk : styles.telemetryWarn
                      }`}
                    >
                      {report.loopback_verified ? 'Verified' : 'Unverified'}
                    </span>
                  </div>
                  <div className={styles.telemetryCell}>
                    <span className={styles.telemetryLabel}>Internal Graph</span>
                    <span
                      className={`${styles.telemetryValue} ${
                        report.sample_rate_hz === 48000 ? styles.telemetryOk : styles.telemetryWarn
                      }`}
                    >
                      {report.sample_rate_hz} Hz
                    </span>
                  </div>
                </div>

                <div className={styles.diagGrid}>
                  <div
                    className={`${styles.diagCard} ${
                      report.bluetooth_hfp_detected ? styles.diagCardWarn : ''
                    }`}
                  >
                    <div className={styles.diagHeader}>
                      <span className={styles.diagTitle}>Bluetooth HFP (8/16 kHz)</span>
                      <span
                        className={`${styles.diagPill} ${
                          report.bluetooth_hfp_detected ? styles.diagPillWarn : styles.diagPillOk
                        }`}
                      >
                        {report.bluetooth_hfp_detected ? 'HFP DETECTED' : '48 kHz SAFE'}
                      </span>
                    </div>
                    <p className={styles.diagCopy}>
                      {report.bluetooth_hfp_details ??
                        (report.bluetooth_hfp_detected
                          ? 'Bluetooth headset mic switched to narrowband HFP. Isolated via async resampling into the 48 kHz graph.'
                          : 'No narrowband 8/16 kHz Bluetooth HFP endpoint active on your mic bus.')}
                    </p>
                  </div>

                  <div
                    className={`${styles.diagCard} ${
                      report.exclusive_mode_risk ? styles.diagCardWarn : ''
                    }`}
                  >
                    <div className={styles.diagHeader}>
                      <span className={styles.diagTitle}>Windows Exclusive Mode</span>
                      <span
                        className={`${styles.diagPill} ${
                          report.exclusive_mode_risk ? styles.diagPillWarn : styles.diagPillOk
                        }`}
                      >
                        {report.exclusive_mode_risk ? 'RISK DETECTED' : 'SHARED SAFE'}
                      </span>
                    </div>
                    <p className={styles.diagCopy}>
                      {report.exclusive_mode_details ??
                        (report.exclusive_mode_risk
                          ? 'Uncheck "Allow applications to take exclusive control" in Windows Sound settings to prevent audio hijack.'
                          : 'Shared event-driven mode active; other apps cannot steal the endpoint.')}
                    </p>
                  </div>
                </div>
              </>
            ) : null}

            {activeStep === 3 ? (
              <>
                <div className={styles.checklistHeader}>
                  <h3 className={styles.sectionHeading}>
                    Discord Krisp, Echo Cancellation &amp; AGC
                  </h3>
                  <span className={styles.checklistCount}>
                    {completedCount}/{checklistItems.length} verified
                  </span>
                </div>

                {checklistItems.length === 0 ? (
                  <div className={styles.emptyPanel}>
                    <p className={styles.emptyCopy}>
                      No checklist items found. Run the health check to load recommended Discord
                      settings.
                    </p>
                  </div>
                ) : (
                  <div className={styles.checklist}>
                    {checklistItems.map((item) => (
                      <label
                        key={item.id}
                        className={`${styles.checklistItem} ${
                          item.completed ? styles.checklistItemDone : ''
                        }`}
                      >
                        <input
                          type="checkbox"
                          className={styles.checklistCheckbox}
                          checked={item.completed}
                          onChange={() => handleToggleChecklist(item.id, item.completed)}
                        />
                        <div className={styles.checklistBody}>
                          <div className={styles.checklistTop}>
                            <span className={styles.checklistTitle}>{item.title}</span>
                            <span className={styles.recommendedPill}>
                              {item.recommended_setting}
                            </span>
                          </div>
                          <p className={styles.checklistWhy}>{item.why}</p>
                        </div>
                      </label>
                    ))}
                  </div>
                )}
              </>
            ) : null}
          </div>
        )}

        <div className={styles.footer}>
          <div className={styles.footerGroup}>
            <button
              type="button"
              className={styles.secondaryBtn}
              disabled={isRunning || activeStep === 1}
              onClick={() => setActiveStep((prev) => (prev === 3 ? 2 : 1))}
            >
              Back
            </button>
            <button
              type="button"
              className={styles.secondaryBtn}
              disabled={isRunning}
              onClick={() => void onRunCheck()}
            >
              {isRunning ? 'Checking…' : 'Run Health Check'}
            </button>
          </div>

          <div className={styles.footerGroup}>
            {activeStep < 3 ? (
              <button
                type="button"
                className={styles.primaryBtn}
                disabled={isRunning}
                onClick={() => setActiveStep((prev) => (prev === 1 ? 2 : 3))}
              >
                Next
              </button>
            ) : (
              <button type="button" className={styles.primaryBtn} onClick={onClose}>
                Done
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
});
