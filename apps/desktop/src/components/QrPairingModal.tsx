import { memo, useCallback, useEffect, useRef, useState } from 'react';
import {
  enableUsbBridge,
  formatIpcError,
  getPairingInfo,
  isTauriRuntime,
} from '../api/tauriClient';
import type { AdbBridgeReport, PairingInfoDto, PreviewMode } from '../types/ipc';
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
  adb_message: 'Preview mode: connect an Android phone via USB and click Enable Android USB Mode.',
};

export const QrPairingModal = memo(function QrPairingModal({
  isOpen,
  previewMode = null,
  onClose,
}: QrPairingModalProps) {
  const [info, setInfo] = useState<PairingInfoDto | null>(null);
  const [isLoading, setIsLoading] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [qrTab, setQrTab] = useState<'lan' | 'usb'>('lan');
  const [copiedTarget, setCopiedTarget] = useState<'lan' | 'usb' | null>(null);
  const [usbLoading, setUsbLoading] = useState(false);
  const [usbReport, setUsbReport] = useState<AdbBridgeReport | null>(null);

  const closeBtnRef = useRef<HTMLButtonElement>(null);
  const copyTimerRef = useRef<number | null>(null);

  const loadPairing = useCallback(async () => {
    if (previewMode || !isTauriRuntime()) {
      setIsLoading(false);
      if (previewMode) {
        setErrorMsg(null);
        setInfo(PREVIEW_PAIRING_INFO);
      } else {
        setInfo(null);
        setErrorMsg(
          'Tauri desktop runtime is unavailable. Launch the desktop app to generate a live 256-bit session QR.',
        );
      }
      return;
    }

    setIsLoading(true);
    setErrorMsg(null);
    try {
      const next = await getPairingInfo();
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
  }, [previewMode]);

  useEffect(() => {
    if (!isOpen) return;
    setUsbReport(null);
    setCopiedTarget(null);
    void loadPairing();
    requestAnimationFrame(() => closeBtnRef.current?.focus());

    // Refresh connected phone count cleanly while modal is open in live mode
    if (!previewMode && isTauriRuntime()) {
      const timer = window.setInterval(() => {
        void getPairingInfo()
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
        message: 'Preview: USB ADB reverse tcp:47821 -> tcp:47821 active on 1 device(s).',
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
      const updated = await getPairingInfo();
      setInfo(updated);
    } catch (err) {
      setErrorMsg(formatIpcError(err));
    } finally {
      setUsbLoading(false);
    }
  }, [previewMode]);

  if (!isOpen) return null;

  const activeQrSvg =
    qrTab === 'lan' && info?.lan_qr_svg ? info.lan_qr_svg : info?.usb_qr_svg ?? null;
  const adbStatus = usbReport?.status ?? info?.adb_status ?? 'no_devices';
  const adbMessage = usbReport?.message ?? info?.adb_message ?? '';

  return (
    <div className={styles.backdrop} role="presentation" onClick={onClose}>
      <div
        className={styles.modal}
        role="dialog"
        aria-modal="true"
        aria-labelledby="qr-pairing-title"
        onClick={(event) => event.stopPropagation()}
      >
        <div className={styles.header}>
          <div className={styles.titleRow}>
            <h2 id="qr-pairing-title" className={styles.title}>
              Pair Phone Remote (Zero-Install PWA)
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
          Scan from your phone browser on the same Wi-Fi, or enable USB ADB Reverse for &lt;2 ms
          tethered control that bypasses strict LAN firewalls.
        </p>

        {isLoading && !info ? (
          <div className={styles.loadingBox} role="status" aria-live="polite">
            <div className={styles.skeletonQr} aria-hidden="true" />
            <div className={styles.loadingTextGroup}>
              <span className={styles.loadingHeading}>Generating 256-Bit Pairing Session…</span>
              <span className={styles.loadingSub}>
                Inspecting non-VPN network adapters and ADB devices
              </span>
            </div>
          </div>
        ) : errorMsg && !info ? (
          <div className={styles.errorBox} role="alert">
            <p className={styles.errorText}>{errorMsg}</p>
            <button type="button" className={styles.retryBtn} onClick={() => void loadPairing()}>
              Retry Pairing Info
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
                    'LAN Wi-Fi pairing may be blocked by VPN split-tunneling. Use USB ADB Mode if your phone cannot reach the LAN URL.'}
                </p>
              </div>
            ) : null}

            {!info.lan_url ? (
              <div className={styles.emptyLanBanner} role="status">
                <strong className={styles.emptyLanTitle}>No Non-VPN LAN Adapter Found</strong>
                <p className={styles.emptyLanCopy}>
                  Connect to local Wi-Fi or use USB ADB Reverse Mode below to pair over USB cable.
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
                <div className={styles.qrTabs} role="tablist" aria-label="QR transport mode">
                  <button
                    type="button"
                    role="tab"
                    aria-selected={qrTab === 'lan'}
                    disabled={!info.lan_qr_svg}
                    className={`${styles.qrTab} ${qrTab === 'lan' ? styles.qrTabActive : ''}`}
                    onClick={() => setQrTab('lan')}
                  >
                    LAN QR
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={qrTab === 'usb'}
                    className={`${styles.qrTab} ${qrTab === 'usb' ? styles.qrTabActive : ''}`}
                    onClick={() => setQrTab('usb')}
                  >
                    USB QR
                  </button>
                </div>

                {activeQrSvg ? (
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
                  <div className={styles.qrFallback} aria-label="Preview QR placeholder">
                    <span className={styles.qrFallbackBadge}>QR</span>
                    <span className={styles.qrFallbackLabel}>
                      {qrTab === 'lan' ? 'LAN Preview' : 'USB Preview'}
                    </span>
                  </div>
                )}
              </div>

              <div className={styles.detailsColumn}>
                <div className={styles.endpointBlock}>
                  <div className={styles.endpointHeader}>
                    <span className={styles.endpointLabel}>
                      LAN Session URL (Port <span className={styles.monoNum}>{info.port}</span>)
                    </span>
                    {info.lan_url ? (
                      <button
                        type="button"
                        className={styles.copyBtn}
                        onClick={() => void handleCopy('lan', info.lan_url!)}
                      >
                        {copiedTarget === 'lan' ? 'Copied' : 'Copy LAN URL'}
                      </button>
                    ) : null}
                  </div>
                  <code className={styles.codeBox}>
                    {info.lan_url ?? 'Unavailable — no non-VPN LAN IPv4 detected'}
                  </code>
                </div>

                <div className={styles.endpointBlock}>
                  <div className={styles.endpointHeader}>
                    <span className={styles.endpointLabel}>USB ADB Reverse URL (Loopback)</span>
                    <button
                      type="button"
                      className={styles.copyBtn}
                      onClick={() => void handleCopy('usb', info.usb_url)}
                    >
                      {copiedTarget === 'usb' ? 'Copied' : 'Copy USB URL'}
                    </button>
                  </div>
                  <code className={styles.codeBox}>{info.usb_url}</code>
                </div>

                <div className={styles.usbActions}>
                  <button
                    type="button"
                    className={styles.usbBtn}
                    disabled={usbLoading}
                    onClick={() => void handleEnableUsb()}
                  >
                    {usbLoading
                      ? 'Enabling Android USB Mode…'
                      : 'Enable Android USB Mode (adb reverse)'}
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
              </div>
            </div>
          </>
        ) : null}
      </div>
    </div>
  );
});
