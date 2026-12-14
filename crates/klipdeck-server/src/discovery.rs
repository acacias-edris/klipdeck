//! LAN mDNS advertising, 256-bit CSPRNG pairing tokens, non-VPN IPv4 detection,
//! SVG QR code generation, and non-blocking Android USB `adb reverse` helpers.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr};

use mdns_sd::{ServiceDaemon, ServiceInfo};
use qrcode::render::svg;
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use thiserror::Error;
use tokio::process::Command;
use tracing::{debug, warn};

/// mDNS service type advertised on the local network.
pub const MDNS_SERVICE_TYPE: &str = "_klipdeck._tcp.local.";

/// Default HTTP/WebSocket port used by the local KlipDeck server and USB ADB bridge.
pub const DEFAULT_SERVER_PORT: u16 = klipdeck_core::DEFAULT_SERVER_PORT;

/// 256-bit ephemeral session token byte length.
pub const SESSION_TOKEN_BYTES: usize = 32;

/// Hex-encoded length of a 256-bit session token.
pub const SESSION_TOKEN_HEX_LEN: usize = SESSION_TOKEN_BYTES * 2;

/// Interface name prefixes recognized as VPN / tunnel adapters.
pub const VPN_INTERFACE_PREFIXES: &[&str] = &["tun", "tap", "wg", "tailscale", "utun", "zt"];

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("OS CSPRNG failure generating session token: {0}")]
    Rng(String),
    #[error("QR code generation error: {0}")]
    Qr(String),
    #[error("mDNS error: {0}")]
    Mdns(String),
    #[error("network interface enumeration error: {0}")]
    Network(String),
}

/// Generates a fresh 256-bit (64-char hex) ephemeral session token using the OS CSPRNG.
pub fn generate_session_token() -> Result<String, DiscoveryError> {
    let mut bytes = [0u8; SESSION_TOKEN_BYTES];
    getrandom::fill(&mut bytes).map_err(|e| DiscoveryError::Rng(e.to_string()))?;

    let mut hex = String::with_capacity(SESSION_TOKEN_HEX_LEN);
    for b in bytes {
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Verifies a session token in constant time using `subtle::ConstantTimeEq`.
pub fn constant_time_token_eq(expected: &str, provided: &str) -> bool {
    if expected.is_empty() || expected.len() != provided.len() {
        return false;
    }
    bool::from(expected.as_bytes().ct_eq(provided.as_bytes()))
}

/// Returns `true` when an adapter name matches common VPN / tunnel interface patterns.
pub fn is_vpn_interface_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    VPN_INTERFACE_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || lower.contains("wireguard")
        || lower.contains("tailscale")
}

/// Lightweight network interface descriptor used for deterministic LAN/VPN classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterfaceInfo {
    pub name: String,
    pub ip: IpAddr,
    pub is_loopback: bool,
}

/// Result of classifying host interfaces into primary non-VPN LAN IPv4 and active VPN warnings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanDetectionResult {
    pub lan_ipv4: Option<Ipv4Addr>,
    pub vpn_detected: bool,
    pub vpn_interfaces: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn_warning: Option<String>,
}

/// Pure, deterministic classifier selecting the primary non-VPN LAN IPv4 and flagging VPN adapters.
pub fn inspect_interfaces(ifaces: &[NetworkInterfaceInfo]) -> LanDetectionResult {
    let mut vpn_interfaces: Vec<String> = Vec::new();
    let mut best_private_v4: Option<Ipv4Addr> = None;
    let mut fallback_v4: Option<Ipv4Addr> = None;

    for iface in ifaces {
        if iface.is_loopback || iface.ip.is_loopback() {
            continue;
        }
        if is_vpn_interface_name(&iface.name) {
            if !vpn_interfaces.iter().any(|seen| seen == &iface.name) {
                vpn_interfaces.push(iface.name.clone());
            }
            continue;
        }
        if let IpAddr::V4(v4) = iface.ip {
            if v4.is_link_local() || v4.is_unspecified() || v4.is_multicast() {
                continue;
            }
            if v4.is_private() {
                if best_private_v4.is_none() {
                    best_private_v4 = Some(v4);
                }
            } else if fallback_v4.is_none() {
                fallback_v4 = Some(v4);
            }
        }
    }

    let lan_ipv4 = best_private_v4.or(fallback_v4);
    let vpn_detected = !vpn_interfaces.is_empty();
    let vpn_warning = if vpn_detected {
        Some(format!(
            "Active VPN adapter(s) detected ({}). LAN Wi-Fi pairing or mDNS may be blocked by VPN split-tunneling; use USB ADB reverse fallback if your phone cannot reach the LAN URL.",
            vpn_interfaces.join(", ")
        ))
    } else {
        None
    };

    LanDetectionResult {
        lan_ipv4,
        vpn_detected,
        vpn_interfaces,
        vpn_warning,
    }
}

/// Full network discovery snapshot including pairing URLs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkDiscoveryInfo {
    pub port: u16,
    pub lan_ipv4: Option<Ipv4Addr>,
    pub vpn_detected: bool,
    pub vpn_interfaces: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_url: Option<String>,
    pub usb_loopback_url: String,
}

/// Detects the host's primary non-VPN LAN IPv4 address and constructs LAN + USB pairing URLs.
pub fn detect_network(port: u16, token: &str) -> NetworkDiscoveryInfo {
    let ifaces: Vec<NetworkInterfaceInfo> = match if_addrs::get_if_addrs() {
        Ok(list) => list
            .into_iter()
            .map(|iface| {
                let is_loopback = iface.is_loopback();
                let ip = iface.addr.ip();
                NetworkInterfaceInfo {
                    name: iface.name,
                    ip,
                    is_loopback,
                }
            })
            .collect(),
        Err(err) => {
            warn!("failed to enumerate network interfaces: {err}");
            Vec::new()
        }
    };

    let classified = inspect_interfaces(&ifaces);
    let lan_url = classified
        .lan_ipv4
        .map(|ip| format!("http://{ip}:{port}/?token={token}"));
    let usb_loopback_url = format!("http://127.0.0.1:{port}/?token={token}");

    NetworkDiscoveryInfo {
        port,
        lan_ipv4: classified.lan_ipv4,
        vpn_detected: classified.vpn_detected,
        vpn_interfaces: classified.vpn_interfaces,
        vpn_warning: classified.vpn_warning,
        lan_url,
        usb_loopback_url,
    }
}

/// Renders an SVG QR code string for the supplied pairing URL.
pub fn generate_qr_svg(url: &str) -> Result<String, DiscoveryError> {
    let code = QrCode::new(url.as_bytes()).map_err(|e| DiscoveryError::Qr(e.to_string()))?;
    let xml = code
        .render::<svg::Color<'_>>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .dark_color(svg::Color("#111318"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Ok(xml)
}

/// Complete QR pairing payload exposed to the Desktop UI for phone pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingQrBundle {
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_qr_svg: Option<String>,
    pub usb_url: String,
    pub usb_qr_svg: String,
    pub network: NetworkDiscoveryInfo,
}

/// Builds SVG QR codes for both LAN Wi-Fi (`http://<lan-ip>:port/?token=...`) and USB ADB reverse
/// (`http://127.0.0.1:port/?token=...`).
pub fn build_pairing_qr_bundle(port: u16, token: &str) -> Result<PairingQrBundle, DiscoveryError> {
    let network = detect_network(port, token);
    let lan_qr_svg = match network.lan_url.as_deref() {
        Some(url) => Some(generate_qr_svg(url)?),
        None => None,
    };
    let usb_qr_svg = generate_qr_svg(&network.usb_loopback_url)?;

    Ok(PairingQrBundle {
        token: token.to_string(),
        lan_url: network.lan_url.clone(),
        lan_qr_svg,
        usb_url: network.usb_loopback_url.clone(),
        usb_qr_svg,
        network,
    })
}

/// RAII mDNS advertiser for `_klipdeck._tcp.local.` with clean teardown on `Drop`.
pub struct MdnsAdvertiser {
    daemon: Option<ServiceDaemon>,
    fullname: String,
}

impl MdnsAdvertiser {
    /// Starts advertising `_klipdeck._tcp.local.` on `port`.
    pub fn start(
        port: u16,
        instance_name: &str,
        lan_ipv4: Option<Ipv4Addr>,
    ) -> Result<Self, DiscoveryError> {
        let daemon = ServiceDaemon::new().map_err(|e| DiscoveryError::Mdns(e.to_string()))?;

        let safe_instance = if instance_name.trim().is_empty() {
            "klipdeck-host"
        } else {
            instance_name.trim()
        };
        let host_label: String = safe_instance
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let host_name = format!("{host_label}.local.");
        let ip_str = lan_ipv4
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "127.0.0.1".to_string());

        let props = [("version", env!("CARGO_PKG_VERSION")), ("proto", "ws")];
        let info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            safe_instance,
            &host_name,
            ip_str.as_str(),
            port,
            &props[..],
        )
        .map_err(|e| DiscoveryError::Mdns(e.to_string()))?
        .enable_addr_auto();

        let fullname = info.get_fullname().to_string();
        daemon
            .register(info)
            .map_err(|e| DiscoveryError::Mdns(e.to_string()))?;
        debug!("mDNS registered {fullname} on port {port}");

        Ok(Self {
            daemon: Some(daemon),
            fullname,
        })
    }

    pub fn fullname(&self) -> &str {
        &self.fullname
    }

    /// Explicitly unregisters the mDNS service and shuts down the daemon.
    pub fn shutdown(mut self) {
        self.teardown();
    }

    fn teardown(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            if let Err(err) = daemon.unregister(&self.fullname) {
                debug!("mDNS unregister warning for {}: {err}", self.fullname);
            }
            if let Err(err) = daemon.shutdown() {
                debug!("mDNS shutdown warning: {err}");
            }
        }
    }
}

impl Drop for MdnsAdvertiser {
    fn drop(&mut self) {
        self.teardown();
    }
}

/// Connection state of an Android device reported by `adb devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdbDeviceState {
    Device,
    Unauthorized,
    Offline,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdbDevice {
    pub serial: String,
    pub state: AdbDeviceState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdbBridgeStatus {
    Ready,
    AdbNotFound,
    NoDevices,
    Unauthorized,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdbBridgeReport {
    pub status: AdbBridgeStatus,
    pub port: u16,
    pub devices: Vec<AdbDevice>,
    pub message: String,
}

/// Parses `adb devices` stdout into structured device descriptors.
pub fn parse_adb_devices(stdout: &str) -> Vec<AdbDevice> {
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") || trimmed.starts_with('*')
        {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(raw_state) = parts.next() else {
            continue;
        };
        let state = match raw_state {
            "device" => AdbDeviceState::Device,
            "unauthorized" => AdbDeviceState::Unauthorized,
            "offline" => AdbDeviceState::Offline,
            other => AdbDeviceState::Other(other.to_string()),
        };
        devices.push(AdbDevice {
            serial: serial.to_string(),
            state,
        });
    }
    devices
}

/// Non-blocking check of attached Android USB devices via `tokio::process::Command`.
pub async fn check_adb_devices(port: u16) -> AdbBridgeReport {
    let output = match Command::new("adb").arg("devices").output().await {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return AdbBridgeReport {
                status: AdbBridgeStatus::AdbNotFound,
                port,
                devices: Vec::new(),
                message: "adb binary not found in PATH (install android-tools-adb)".to_string(),
            };
        }
        Err(err) => {
            return AdbBridgeReport {
                status: AdbBridgeStatus::Error,
                port,
                devices: Vec::new(),
                message: format!("failed to run `adb devices`: {err}"),
            };
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return AdbBridgeReport {
            status: AdbBridgeStatus::Error,
            port,
            devices: Vec::new(),
            message: format!("`adb devices` failed: {stderr}"),
        };
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let devices = parse_adb_devices(&stdout);

    if devices.is_empty() {
        return AdbBridgeReport {
            status: AdbBridgeStatus::NoDevices,
            port,
            devices,
            message: "No Android USB device detected. Enable USB Debugging on your phone."
                .to_string(),
        };
    }

    let has_authorized = devices.iter().any(|d| d.state == AdbDeviceState::Device);
    if !has_authorized {
        let has_unauth = devices
            .iter()
            .any(|d| d.state == AdbDeviceState::Unauthorized);
        return AdbBridgeReport {
            status: if has_unauth {
                AdbBridgeStatus::Unauthorized
            } else {
                AdbBridgeStatus::Error
            },
            port,
            devices,
            message: if has_unauth {
                "Android device connected, awaiting 'Allow USB debugging' confirmation on phone."
                    .to_string()
            } else {
                "Android device detected but offline.".to_string()
            },
        };
    }

    AdbBridgeReport {
        status: AdbBridgeStatus::Ready,
        port,
        devices,
        message: "Authorized Android USB device detected.".to_string(),
    }
}

/// Non-blocking helper running `adb reverse tcp:<port> tcp:<port>` for all authorized USB devices.
pub async fn setup_adb_reverse(port: u16) -> AdbBridgeReport {
    let report = check_adb_devices(port).await;
    if report.status != AdbBridgeStatus::Ready {
        return report;
    }

    let spec = format!("tcp:{port}");
    let mut reversed_count = 0usize;
    for dev in report
        .devices
        .iter()
        .filter(|d| d.state == AdbDeviceState::Device)
    {
        match Command::new("adb")
            .args(["-s", &dev.serial, "reverse", &spec, &spec])
            .output()
            .await
        {
            Ok(out) if out.status.success() => {
                reversed_count += 1;
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let msg = format!("`adb -s {} reverse` failed: {stderr}", dev.serial);
                return AdbBridgeReport {
                    status: AdbBridgeStatus::Error,
                    port,
                    devices: report.devices,
                    message: msg,
                };
            }
            Err(err) => {
                let msg = format!("failed to execute `adb reverse`: {err}");
                return AdbBridgeReport {
                    status: AdbBridgeStatus::Error,
                    port,
                    devices: report.devices,
                    message: msg,
                };
            }
        }
    }

    AdbBridgeReport {
        status: AdbBridgeStatus::Ready,
        port,
        devices: report.devices,
        message: format!(
            "USB ADB reverse tcp:{port} -> tcp:{port} active on {reversed_count} device(s)."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn token_generation_has_256_bits_hex_and_constant_time_verify() {
        let mut seen = HashSet::new();
        for _ in 0..16 {
            let tok = generate_session_token().expect("generate 256-bit token");
            assert_eq!(tok.len(), SESSION_TOKEN_HEX_LEN);
            assert!(tok.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(seen.insert(tok));
        }

        let tok = generate_session_token().expect("token");
        assert!(constant_time_token_eq(&tok, &tok));

        // Flip a single hex nibble in the middle or end.
        let mut mutated = tok.clone().into_bytes();
        mutated[63] = if mutated[63] == b'0' { b'1' } else { b'0' };
        let mutated_str = String::from_utf8(mutated).expect("utf8");
        assert!(!constant_time_token_eq(&tok, &mutated_str));
        assert!(!constant_time_token_eq(&tok, "short"));
        assert!(!constant_time_token_eq(&tok, ""));
    }

    #[test]
    fn lan_detection_excludes_vpn_and_flags_warning() {
        let ifaces = vec![
            NetworkInterfaceInfo {
                name: "lo".to_string(),
                ip: IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
                is_loopback: true,
            },
            NetworkInterfaceInfo {
                name: "tun0".to_string(),
                ip: IpAddr::V4(Ipv4Addr::new(10, 8, 0, 2)),
                is_loopback: false,
            },
            NetworkInterfaceInfo {
                name: "wg0".to_string(),
                ip: IpAddr::V4(Ipv4Addr::new(10, 66, 66, 2)),
                is_loopback: false,
            },
            NetworkInterfaceInfo {
                name: "tailscale0".to_string(),
                ip: IpAddr::V4(Ipv4Addr::new(100, 100, 10, 5)),
                is_loopback: false,
            },
            NetworkInterfaceInfo {
                name: "utun4".to_string(),
                ip: IpAddr::V4(Ipv4Addr::new(10, 99, 0, 1)),
                is_loopback: false,
            },
            NetworkInterfaceInfo {
                name: "zt3j5a".to_string(),
                ip: IpAddr::V4(Ipv4Addr::new(172, 22, 0, 10)),
                is_loopback: false,
            },
            NetworkInterfaceInfo {
                name: "tap0".to_string(),
                ip: IpAddr::V4(Ipv4Addr::new(172, 24, 0, 10)),
                is_loopback: false,
            },
            NetworkInterfaceInfo {
                name: "wlp2s0".to_string(),
                ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)),
                is_loopback: false,
            },
        ];

        let res = inspect_interfaces(&ifaces);
        assert_eq!(res.lan_ipv4, Some(Ipv4Addr::new(192, 168, 1, 42)));
        assert!(res.vpn_detected);
        assert_eq!(
            res.vpn_interfaces,
            vec!["tun0", "wg0", "tailscale0", "utun4", "zt3j5a", "tap0"]
        );
        let warning = res.vpn_warning.expect("vpn warning expected");
        assert!(warning.contains("tailscale0"));
        assert!(warning.contains("USB ADB"));
    }

    #[test]
    fn qr_svg_generation_produces_valid_svg_for_lan_and_usb() {
        let token = generate_session_token().expect("token");
        let lan_url = format!("http://192.168.1.42:47821/?token={token}");
        let usb_url = format!("http://127.0.0.1:47821/?token={token}");

        let lan_svg = generate_qr_svg(&lan_url).expect("lan qr");
        let usb_svg = generate_qr_svg(&usb_url).expect("usb qr");

        for svg_xml in [&lan_svg, &usb_svg] {
            assert!(svg_xml.contains("<svg"));
            assert!(svg_xml.contains("xmlns=\"http://www.w3.org/2000/svg\""));
            assert!(svg_xml.contains("</svg>"));
            assert!(svg_xml.contains("<path"));
        }
        assert_ne!(lan_svg, usb_svg);
    }

    #[test]
    fn adb_devices_parser_handles_mixed_states() {
        let sample = "\
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
R58M1234ABC\tdevice
emulator-5554\tunauthorized
192.168.1.50:5555\toffline
";
        let devices = parse_adb_devices(sample);
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].serial, "R58M1234ABC");
        assert_eq!(devices[0].state, AdbDeviceState::Device);
        assert_eq!(devices[1].serial, "emulator-5554");
        assert_eq!(devices[1].state, AdbDeviceState::Unauthorized);
        assert_eq!(devices[2].serial, "192.168.1.50:5555");
        assert_eq!(devices[2].state, AdbDeviceState::Offline);
    }
}
