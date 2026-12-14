import { memo, useCallback, useEffect, useRef, useState } from 'react';
import {
  enableUsbBridge,
  formatIpcError,
  getPairingInfo,
  isTauriRuntime,
  revokePairedDevice,
  rotatePairingToken,
} from '../api/tauriClient';
import type { AdbBridgeReport, PairingInfoDto, PreviewMode } from '../types/ipc';
import { handleTablistKeyDown, useModalFocusTrap } from '../utils/a11y';
import styles from './QrPairingModal.module.css';

export interface QrPairingModalProps {
  isOpen: boolean;
  previewMode?: PreviewMode | null;
  onClose: () => void;
}

const PREVIEW_PAIRING_INFO: PairingInfoDto = {
  port: 47821,
  token: 'preview-ephemeral-session-token',
  lan_url: 'http://192.168.1.42:47821/?token=preview-ephemeral-session-token',
  lan_qr_svg: null,
  usb_url: 'http://127.0.0.1:47821/?token=preview-ephemeral-session-token',
  usb_qr_svg: '',
  vpn_detected: false,
  vpn_interfaces: [],
  vpn_warning: null,
  active_clients: 1,
  adb_status: 'no_devices',
  adb_message: 'Connect an Android phone via USB and select Enable USB Mode.',
  token_consumed: false,
  paired_devices: [
    {
      device_id: 'dev-preview-1',
      label: 'Android Phone (Preview)',
      created_at_ms: 1700000000000,
    },
  ],
};

function maskTokenUrl(rawUrl: string): string {
  try {
    const parsed = new URL(rawUrl);
    if (parsed.searchParams.has('token')) {
      parsed.searchParams.set('token', '********');
    }
    return parsed.toString();
  } catch {
    return rawUrl.replace(/([?&]token=)[^&]+/i, '$1********');
  }
}

export const QrPairingModal = memo(function QrPairingModal({
  isOpen,
  previewMode = null,
  onClose,
}: QrPairingModalProps) {
  const [info, setInfo] = useState<PairingInfoDto | null>(null);
  const [isLoading, setIsLoading] = useState(false);
  const [rotatingQr, setRotatingQr] = useState(false);
  const [revokingDeviceId, setRevokingDeviceId] = useState<string | null>(null);
  const [revealTokens, setRevealTokens] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [qrTab, setQrTab] = useState<'lan' | 'usb'>('lan');
  const [copiedTarget, setCopiedTarget] = useState<'lan' | 'usb' | null>(null);
  const [usbLoading, setUsbLoading] = useState(false);
  const [usbReport, setUsbReport] = useState<AdbBridgeReport | null>(null);

  const modalRef = useRef<HTMLDivElement>(null);
  const closeBtnRef = useRef<HTMLButtonElement>(null);
  const copyTimerRef = useRef<number | null>(null);

  useModalFocusTrap(isOpen, modalRef, closeBtnRef);

  const loadPairing = useCallback(
    async (rotate = false) => {
      if (previewMode || !isTauriRuntime()) {
        setIsLoading(false);
        if (previewMode) {
          setErrorMsg(null);
          setInfo(PREVIEW_PAIRING_INFO);
        } else {
          setInfo(null);
          setErrorMsg(
            'Desktop runtime is unavailable. Launch KlipDeck to generate a 256-bit pairing QR.',
          );
        }
        return;
      }

      setIsLoading(true);
      setErrorMsg(null);
      try {
        const next = await getPairingInfo(rotate);
        setInfo(next);
        setQrTab((prev) => {
          if (prev === 'lan' && !next.lan_qr_svg) return 'usb';
          return prev;
        });
      } catch (err) {
        setErrorMsg(formatIpcError(err));
      } finally {
        setIsLoading(false);
      }
    },
    [previewMode],
  );

  useEffect(() => {
    if (!isOpen) return;
    setUsbReport(null);
    setCopiedTarget(null);
    setRevealTokens(false);
    void loadPairing(true);

    // Refresh connected phone count cleanly while modal is open in live mode
    if (!previewMode && isTauriRuntime()) {
      const timer = window.setInterval(() => {
        void getPairingInfo(false)
          .then((next) => setInfo(next))
          .catch(() => {});
      }, 2500);
      return () => window.clearInterval(timer);
    }
    return undefined;
  }, [isOpen, loadPairing, previewMode]);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  const handleCopy = useCallback(async (target: 'lan' | 'usb', url: string) => {
    try {
      await navigator.clipboard.writeText(url);
      setCopiedTarget(target);
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => setCopiedTarget(null), 1800);
    } catch {
      setCopiedTarget(null);
    }
  }, []);

  const handleEnableUsb = useCallback(async () => {
    if (previewMode) {
      setUsbReport({
        status: 'ready',
        port: 47821,
        devices: [{ serial: 'PREVIEW-USB-01', state: 'device' }],
        message: 'USB ADB reverse tcp:47821 active on 1 device.',
      });
      setQrTab('usb');
      return;
    }

    setUsbLoading(true);
    setErrorMsg(null);
    try {
      const report = await enableUsbBridge();
      setUsbReport(report);
      if (report.status === 'ready') {
        setQrTab('usb');
      }
      const updated = await getPairingInfo(false);
      setInfo(updated);
    } catch (err) {
      setErrorMsg(formatIpcError(err));
    } finally {
      setUsbLoading(false);
    }
  }, [previewMode]);

  const handleRotateQr = useCallback(async () => {
    if (previewMode || !isTauriRuntime()) {
      setInfo((prev) =>
        prev
          ? {
              ...prev,
              token_consumed: false,
            }
          : PREVIEW_PAIRING_INFO,
      );
      return;
    }
    setRotatingQr(true);
    setErrorMsg(null);
    try {
      const next = await rotatePairingToken();
      setInfo(next);
    } catch (err) {
      setErrorMsg(formatIpcError(err));
    } finally {
      setRotatingQr(false);
    }
  }, [previewMode]);

  const handleRevokeDevice = useCallback(
    async (deviceId: string) => {
      if (previewMode || !isTauriRuntime()) {
        setInfo((prev) =>
          prev
            ? {
                ...prev,
                paired_devices: prev.paired_devices.filter((d) => d.device_id !== deviceId),
                active_clients: Math.max(0, prev.active_clients - 1),
              }
            : prev,
        );
        return;
      }
      setRevokingDeviceId(deviceId);
      setErrorMsg(null);
      try {
        await revokePairedDevice(deviceId);
        const refreshed = await getPairingInfo(false);
        setInfo(refreshed);
      } catch (err) {
        setErrorMsg(formatIpcError(err));
      } finally {
        setRevokingDeviceId(null);
      }
    },
    [previewMode],
  );

  if (!isOpen) return null;

  const activeQrSvg =
    qrTab === 'lan' && info?.lan_qr_svg ? info.lan_qr_svg : info?.usb_qr_svg ?? null;
  const adbStatus = usbReport?.status ?? info?.adb_status ?? 'no_devices';
  const adbMessage = usbReport?.message ?? info?.adb_message ?? '';

  return (
    <div className={styles.backdrop} role="presentation" onClick={onClose}>
      <div
        ref={modalRef}
        className={styles.modal}
        role="dialog"
        aria-modal="true"
        aria-labelledby="qr-pairing-title"
        onClick={(event) => event.stopPropagation()}
      >
        <div className={styles.header}>
          <div className={styles.titleRow}>
            <h2 id="qr-pairing-title" className={styles.title}>
              Pair Phone Remote
            </h2>
            {info ? (
              <span
                className={`${styles.clientsBadge} ${
                  info.active_clients > 0 ? styles.clientsConnected : ''
                }`}
                aria-live="polite"
              >
                <span
                  className={`${styles.clientDot} ${
                    info.active_clients > 0 ? styles.clientDotOnline : ''
                  }`}
                  aria-hidden="true"
                />
                <span className={styles.monoNum}>{info.active_clients}</span>{' '}
                {info.active_clients === 1 ? 'Phone Connected' : 'Phones Connected'}
              </span>
            ) : null}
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
          Scan from your phone browser on the same Wi-Fi, or enable USB ADB mode for &lt;2 ms
          tethered control that bypasses LAN firewalls.
        </p>

        {isLoading && !info ? (
          <div className={styles.loadingBox} role="status" aria-live="polite">
            <div className={styles.skeletonQr} aria-hidden="true" />
            <div className={styles.loadingTextGroup}>
              <span className={styles.loadingHeading}>Generating 256-bit Pairing Session…</span>
              <span className={styles.loadingSub}>
                Checking non-VPN adapters and USB ADB devices
              </span>
            </div>
          </div>
        ) : errorMsg && !info ? (
          <div className={styles.errorBox} role="alert">
            <p className={styles.errorText}>{errorMsg}</p>
            <button type="button" className={styles.retryBtn} onClick={() => void loadPairing()}>
              Retry Pairing
            </button>
          </div>
        ) : info ? (
          <>
            {info.vpn_detected ? (
              <div className={styles.vpnBanner} role="alert">
                <strong className={styles.vpnTitle}>
                  VPN Adapter Detected ({info.vpn_interfaces.join(', ')})
                </strong>
                <p className={styles.vpnCopy}>
                  {info.vpn_warning ??
                    'VPN split-tunneling may block Wi-Fi pairing. Switch to USB ADB Mode if your phone cannot connect.'}
                </p>
              </div>
            ) : null}

            {!info.lan_url ? (
              <div className={styles.emptyLanBanner} role="status">
                <strong className={styles.emptyLanTitle}>No Local Wi-Fi Adapter Found</strong>
                <p className={styles.emptyLanCopy}>
                  Join a local Wi-Fi network or use USB ADB Mode below to pair over cable.
                </p>
              </div>
            ) : null}

            {errorMsg ? (
              <div className={styles.inlineError} role="alert">
                {errorMsg}
              </div>
            ) : null}

            <div className={styles.qrCard}>
              <div className={styles.qrColumn}>
                <div
                  className={styles.qrTabs}
                  role="tablist"
                  aria-label="QR transport mode"
                  onKeyDown={handleTablistKeyDown}
                >
                  <button
                    type="button"
                    role="tab"
                    id="qr-tab-lan"
                    aria-selected={qrTab === 'lan'}
                    aria-controls="qr-panel-display"
                    tabIndex={qrTab === 'lan' ? 0 : -1}
                    disabled={!info.lan_qr_svg}
                    className={`${styles.qrTab} ${qrTab === 'lan' ? styles.qrTabActive : ''}`}
                    onClick={() => setQrTab('lan')}
                  >
                    LAN QR
                  </button>
                  <button
                    type="button"
                    role="tab"
                    id="qr-tab-usb"
                    aria-selected={qrTab === 'usb'}
                    aria-controls="qr-panel-display"
                    tabIndex={qrTab === 'usb' ? 0 : -1}
                    className={`${styles.qrTab} ${qrTab === 'usb' ? styles.qrTabActive : ''}`}
                    onClick={() => setQrTab('usb')}
                  >
                    USB QR
                  </button>
                </div>

                <div
                  id="qr-panel-display"
                  role="tabpanel"
                  aria-labelledby={qrTab === 'lan' ? 'qr-tab-lan' : 'qr-tab-usb'}
                >
                  {activeQrSvg && !info.token_consumed ? (
                    <div className={styles.qrFrame}>
                      <img
                        src={`data:image/svg+xml;utf8,${encodeURIComponent(activeQrSvg)}`}
                        alt={
                          qrTab === 'lan'
                            ? 'LAN Wi-Fi mobile pairing QR code'
                            : 'USB loopback mobile pairing QR code'
                        }
                        width={168}
                        height={168}
                        className={styles.qrImage}
                      />
                    </div>
                  ) : (
                    <div
                      className={styles.qrFallback}
                      aria-label={
                        info.token_consumed
                          ? 'One-time pairing QR used'
                          : 'Preview QR placeholder'
                      }
                    >
                      <span className={styles.qrFallbackBadge}>
                        {info.token_consumed ? 'USED' : 'QR'}
                      </span>
                      <span className={styles.qrFallbackLabel}>
                        {info.token_consumed
                          ? 'One-time code redeemed'
                          : qrTab === 'lan'
                            ? 'LAN Preview'
                            : 'USB Preview'}
                      </span>
                    </div>
                  )}
                </div>

                <button
                  type="button"
                  className={styles.rotateQrBtn}
                  disabled={rotatingQr}
                  onClick={() => void handleRotateQr()}
                >
                  {rotatingQr
                    ? 'Rotating…'
                    : info.token_consumed
                      ? 'New Pairing QR'
                      : 'Rotate QR Code'}
                </button>
              </div>

              <div className={styles.detailsColumn}>
                <div className={styles.tokenVisibilityBar}>
                  <span className={styles.tokenVisibilityCopy}>
                    One-time pairing URLs are masked by default
                  </span>
                  <button
                    type="button"
                    className={styles.revealBtn}
                    aria-pressed={revealTokens}
                    onClick={() => setRevealTokens((prev) => !prev)}
                  >
                    {revealTokens ? 'Hide Token' : 'Reveal Token'}
                  </button>
                </div>

                <div className={styles.endpointBlock}>
                  <div className={styles.endpointHeader}>
                    <span className={styles.endpointLabel}>
                      USB ADB Reverse URL ·{' '}
                      <span className={styles.secureTag}>Recommended (127.0.0.1 Secure)</span>
                    </span>
                    <button
                      type="button"
                      className={styles.copyBtn}
                      disabled={info.token_consumed}
                      onClick={() => void handleCopy('usb', info.usb_url)}
                    >
                      {copiedTarget === 'usb' ? 'Copied' : 'Copy URL'}
                    </button>
                  </div>
                  <code className={styles.codeBox}>
                    {info.token_consumed
                      ? 'One-time token redeemed — click "New Pairing QR" to pair another phone'
                      : revealTokens
                        ? info.usb_url
                        : maskTokenUrl(info.usb_url)}
                  </code>
                </div>

                <div className={styles.endpointBlock}>
                  <div className={styles.endpointHeader}>
                    <span className={styles.endpointLabel}>
                      LAN Wi-Fi URL (Port <span className={styles.monoNum}>{info.port}</span> ·
                      Local HTTP)
                    </span>
                    {info.lan_url && !info.token_consumed ? (
                      <button
                        type="button"
                        className={styles.copyBtn}
                        onClick={() => void handleCopy('lan', info.lan_url!)}
                      >
                        {copiedTarget === 'lan' ? 'Copied' : 'Copy URL'}
                      </button>
                    ) : null}
                  </div>
                  <code className={styles.codeBox}>
                    {info.token_consumed
                      ? 'One-time token redeemed'
                      : info.lan_url
                        ? revealTokens
                          ? info.lan_url
                          : maskTokenUrl(info.lan_url)
                        : 'Unavailable — no non-VPN LAN IPv4 found'}
                  </code>
                </div>

                <div className={styles.usbActions}>
                  <button
                    type="button"
                    className={styles.usbBtn}
                    disabled={usbLoading}
                    onClick={() => void handleEnableUsb()}
                  >
                    {usbLoading ? 'Enabling USB Mode…' : 'Enable USB Mode (adb reverse)'}
                  </button>

                  {adbMessage ? (
                    <div
                      className={`${styles.adbStatus} ${
                        adbStatus === 'ready'
                          ? styles.adbReady
                          : adbStatus === 'unauthorized'
                            ? styles.adbWarn
                            : styles.adbNeutral
                      }`}
                      role="status"
                      aria-live="polite"
                    >
                      {adbMessage}
                    </div>
                  ) : null}
                </div>

                {info.paired_devices.length > 0 ? (
                  <div className={styles.pairedDevicesSection}>
                    <span className={styles.pairedDevicesTitle}>
                      Paired Devices (<span className={styles.monoNum}>{info.paired_devices.length}</span>)
                    </span>
                    <ul className={styles.pairedDevicesList}>
                      {info.paired_devices.map((device) => (
                        <li key={device.device_id} className={styles.pairedDeviceRow}>
                          <span className={styles.pairedDeviceLabel}>{device.label}</span>
                          <button
                            type="button"
                            className={styles.revokeBtn}
                            disabled={revokingDeviceId === device.device_id}
                            onClick={() => void handleRevokeDevice(device.device_id)}
                          >
                            {revokingDeviceId === device.device_id ? 'Revoking…' : 'Revoke'}
                          </button>
                        </li>
                      ))}
                    </ul>
                  </div>
                ) : null}
              </div>
            </div>
          </>
        ) : null}
      </div>
    </div>
  );
});
