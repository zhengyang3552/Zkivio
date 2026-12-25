//! Execution environment descriptor (`GET /api/v1/descriptor`), 3-day 288-slot
//! `alwaysOn` rolling uptime classifier, smart `DirectEndpoints` discovery
//! (cloud-VM `169.254.169.254:80` raw TCP probe, Linux sysfs isolated container
//! bridge filter, Windows Hyper-V/WSL MAC filter, Tailscale HTTPS self-probe),
//! 1-second single-flight disk read fallback, and `hostResources` sampling.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{OnceCell, Semaphore};
use ts_rs::TS;

use super::storage::{
    kivio_link_dir, load_or_init_environment_id, read_private_json, write_private_json,
};

pub const UPTIME_HISTORY_FILE: &str = "uptime_history.json";
pub const SLOT_MILLIS: i64 = 5 * 60_000;
pub const SLOTS_PER_DAY: i64 = 288;
pub const HISTORY_DAYS: i64 = 3;
pub const ALWAYS_ON_SLOTS_PER_DAY: usize = 264;
pub const DEFAULT_WS_ACK_WINDOW: u32 = 16;

const CLOUD_METADATA_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 80);
const CLOUD_METADATA_TIMEOUT: Duration = Duration::from_millis(300);
const DESCRIPTOR_IO_TIMEOUT: Duration = Duration::from_secs(1);
const TAILSCALE_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const TAILSCALE_SERVE_CMD_TIMEOUT: Duration = Duration::from_secs(12);
const TAILSCALE_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UptimeHistory {
    pub since: i64,
    pub slots: Vec<i64>,
}

fn slot_of(now_millis: i64) -> i64 {
    now_millis.div_euclid(SLOT_MILLIS)
}

/// Marks the current 5-minute slot as online.
pub fn record_uptime(history: Option<&UptimeHistory>, now_millis: i64) -> UptimeHistory {
    let slot = slot_of(now_millis);
    if let Some(existing) = history {
        if existing.slots.last().copied() == Some(slot) {
            return existing.clone();
        }
    }
    let oldest = slot - SLOTS_PER_DAY * HISTORY_DAYS;
    let mut slots: Vec<i64> = history
        .map(|h| {
            h.slots
                .iter()
                .copied()
                .filter(|&recorded| recorded >= oldest && recorded < slot)
                .collect()
        })
        .unwrap_or_default();
    slots.push(slot);
    let since = history.map_or(slot, |h| h.since.min(slot));
    UptimeHistory { since, slots }
}

/// Returns:
/// - `Some(true)` if `>= 264` slots (22h) answered on `>= 2` of the last 3 full days;
/// - `Some(false)` if `< 264` slots answered on `>= 2` of the last 3 full days;
/// - `None` until at least 2 full days have been measured.
pub fn classify_always_on(history: &UptimeHistory, now_millis: i64) -> Option<bool> {
    let end = slot_of(now_millis);
    let mut on = 0usize;
    let mut off = 0usize;
    for day in 0..HISTORY_DAYS {
        let from = end - SLOTS_PER_DAY * (day + 1);
        if from < history.since {
            break;
        }
        let to = from + SLOTS_PER_DAY;
        let answered = history
            .slots
            .iter()
            .filter(|&&slot| slot >= from && slot < to)
            .count();
        if answered >= ALWAYS_ON_SLOTS_PER_DAY {
            on += 1;
        } else {
            off += 1;
        }
    }
    if on >= 2 {
        Some(true)
    } else if off >= 2 {
        Some(false)
    } else {
        None
    }
}

pub fn save_uptime_slot(app_data_dir: &Path, now_millis: i64) -> Result<UptimeHistory, String> {
    let path = kivio_link_dir(app_data_dir).join(UPTIME_HISTORY_FILE);
    let existing: Option<UptimeHistory> = read_private_json(&path, "uptime_history")?;
    let next = record_uptime(existing.as_ref(), now_millis);
    if existing.as_ref() != Some(&next) {
        write_private_json(&path, &next, "uptime_history")?;
    }
    Ok(next)
}

pub fn read_always_on(app_data_dir: &Path, now_millis: i64) -> Option<bool> {
    let path = kivio_link_dir(app_data_dir).join(UPTIME_HISTORY_FILE);
    let history: UptimeHistory = read_private_json(&path, "uptime_history").ok().flatten()?;
    classify_always_on(&history, now_millis)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(rename_all = "lowercase")]
pub enum DirectEndpointKind {
    Lan,
    Tailnet,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ServerDirectEndpoint {
    pub kind: DirectEndpointKind,
    pub http_base_url: String,
    pub ws_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tls_fingerprint: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct EnvironmentPlatformInfo {
    pub os: String,
    pub arch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub machine: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ExecutionEnvironmentDescriptor {
    pub environment_id: String,
    pub label: String,
    pub server_version: String,
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub db_migration: Option<String>,
    pub platform: EnvironmentPlatformInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub always_on: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct_endpoints: Vec<ServerDirectEndpoint>,
    #[ts(type = "Record<string, unknown>")]
    pub capabilities: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct HostResourcesSnapshot {
    pub cpu_count: u32,
    pub cpu_utilization: f64,
    pub available_memory_bytes: u64,
    pub total_memory_bytes: u64,
    pub sampled_at: i64,
}

#[derive(Clone, Debug)]
pub struct NetworkInterfaceEntry {
    pub ip: IpAddr,
    pub internal: bool,
    pub mac: Option<[u8; 6]>,
}

pub fn is_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    matches!(ip.octets(), [100, 64..=127, _, _])
}

pub fn is_tailnet_ipv6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0
}

/// Global unicast IPv6 (`2000::/3`) suitable for direct P2P/LAN reachability,
/// excluding loopback, unspecified, multicast, link-local, documentation (`2001:db8::/32`),
/// and Teredo/6to4 transition ranges.
pub fn is_global_unicast_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let seg = ip.segments();
    // 2000::/3 global unicast only (excludes fe80::/10 link-local and fc00::/7 ULA)
    if (seg[0] & 0xe000) != 0x2000 {
        return false;
    }
    // Exclude RFC 3849 documentation (2001:db8::/32), Teredo (2001::/32), 6to4 (2002::/16)
    if (seg[0] == 0x2001 && (seg[1] == 0x0db8 || seg[1] == 0x0000)) || seg[0] == 0x2002 {
        return false;
    }
    true
}

pub fn is_mesh_interface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("tailscale")
        || lower.starts_with("zt")
        || lower.starts_with("zerotier")
        || lower.starts_with("easytier")
        || (lower.starts_with("et")
            && lower
                .as_bytes()
                .get(2)
                .is_some_and(|b| b.is_ascii_digit() || *b == b'_' || *b == b'-'))
}

pub fn is_private_or_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && (ip.is_private() || is_tailnet_ipv4(ip))
}

/// Hyper-V / WSL virtual host switch adapters use Microsoft's 00:15:5D OUI.
pub fn is_windows_virtual_host_adapter_mac(mac: &[u8; 6]) -> bool {
    mac[0] == 0x00 && mac[1] == 0x15 && mac[2] == 0x5d
}

pub fn is_virtual_interface_name(name: &str, platform: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == "lo"
        || lower.starts_with("lo")
        || lower.starts_with("docker")
        || lower.starts_with("veth")
        || lower.starts_with("br-")
        || lower.starts_with("virbr")
        || lower.starts_with("cni")
        || lower.starts_with("flannel")
        || lower.starts_with("cali")
        || lower.starts_with("kube")
        || lower.starts_with("vboxnet")
        || lower.starts_with("vmnet")
    {
        return true;
    }
    if platform == "darwin"
        && (lower.starts_with("awdl")
            || lower.starts_with("llw")
            || lower.starts_with("anpi")
            || lower.starts_with("gif")
            || lower.starts_with("stf")
            || lower.starts_with("ap"))
    {
        return true;
    }
    if platform == "windows"
        && (lower.contains("vethernet")
            || lower.contains("wsl")
            || lower.contains("hyper-v")
            || lower.contains("docker")
            || lower.contains("vmware")
            || lower.contains("virtualbox")
            || lower.contains("loopback")
            || lower.contains("teredo")
            || lower.contains("isatap")
            || lower.contains("wintun")
            || lower.contains("clash")
            || lower.contains("mihomo")
            || lower.contains("sing-box"))
    {
        return true;
    }
    false
}

pub fn is_tailscale_interface(name: &str, entries: &[NetworkInterfaceEntry]) -> bool {
    let lower = name.to_ascii_lowercase();
    if is_mesh_interface_name(&lower) {
        return true;
    }
    let has_ts_v6 = entries.iter().any(|entry| match entry.ip {
        IpAddr::V6(v6) => is_tailnet_ipv6(v6),
        IpAddr::V4(_) => false,
    });
    if has_ts_v6 {
        return true;
    }
    // On macOS/Linux utun/tun interfaces without IPv6 enabled, 100.64.0.0/10 on utun/tun is Tailscale.
    (lower.starts_with("utun") || lower.starts_with("tun"))
        && entries.iter().any(|entry| match entry.ip {
            IpAddr::V4(v4) => is_tailnet_ipv4(v4),
            IpAddr::V6(_) => false,
        })
}

/// Identifies Linux bridge interfaces under `sysfs_root` (default `/sys/class/net`)
/// that have no bridge port reaching a hardware `device` symlink within 3 `lower_*` hops.
pub fn read_isolated_linux_bridges(names: &[String], sysfs_root: &Path) -> HashSet<String> {
    fn reaches_hardware(sysfs_root: &Path, iface: &str, depth: usize) -> bool {
        let iface_dir = sysfs_root.join(iface);
        if iface_dir.join("device").exists() {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let Ok(entries) = fs::read_dir(&iface_dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if let Some(lower) = name_str.strip_prefix("lower_") {
                if reaches_hardware(sysfs_root, lower, depth - 1) {
                    return true;
                }
            }
        }
        false
    }

    let mut isolated = HashSet::new();
    for name in names {
        let iface_dir = sysfs_root.join(name);
        if !iface_dir.join("bridge").exists() {
            continue;
        }
        let mut uplinked = false;
        if let Ok(ports) = fs::read_dir(iface_dir.join("brif")) {
            for port in ports.flatten() {
                if let Some(port_name) = port.file_name().to_str() {
                    if reaches_hardware(sysfs_root, port_name, 3) {
                        uplinked = true;
                        break;
                    }
                }
            }
        }
        if !uplinked {
            isolated.insert(name.clone());
        }
    }
    isolated
}

pub fn resolve_bound_direct_endpoints(
    platform: &str,
    bound_host: IpAddr,
    port: u16,
    interfaces: &HashMap<String, Vec<NetworkInterfaceEntry>>,
    on_cloud_vm: bool,
    isolated_bridges: &HashSet<String>,
) -> Vec<ServerDirectEndpoint> {
    resolve_bound_direct_endpoints_with_scheme(
        platform,
        bound_host,
        port,
        interfaces,
        on_cloud_vm,
        isolated_bridges,
        None,
    )
}

pub fn resolve_bound_tls_direct_endpoints(
    platform: &str,
    bound_host: IpAddr,
    tls_port: u16,
    tls_fingerprint: &str,
    interfaces: &HashMap<String, Vec<NetworkInterfaceEntry>>,
    on_cloud_vm: bool,
    isolated_bridges: &HashSet<String>,
) -> Vec<ServerDirectEndpoint> {
    resolve_bound_direct_endpoints_with_scheme(
        platform,
        bound_host,
        tls_port,
        interfaces,
        on_cloud_vm,
        isolated_bridges,
        Some(tls_fingerprint),
    )
}

fn resolve_bound_direct_endpoints_with_scheme(
    platform: &str,
    bound_host: IpAddr,
    port: u16,
    interfaces: &HashMap<String, Vec<NetworkInterfaceEntry>>,
    on_cloud_vm: bool,
    isolated_bridges: &HashSet<String>,
    tls_fingerprint: Option<&str>,
) -> Vec<ServerDirectEndpoint> {
    if bound_host.is_loopback() || port == 0 {
        return Vec::new();
    }

    let mut tailscale_addrs = HashSet::new();
    for (name, entries) in interfaces {
        if is_tailscale_interface(name, entries) {
            for entry in entries {
                tailscale_addrs.insert(entry.ip);
            }
        }
    }

    let mut candidates: Vec<IpAddr> = Vec::new();
    if bound_host.is_unspecified() {
        let mut names: Vec<_> = interfaces.keys().cloned().collect();
        names.sort_unstable();
        for name in names {
            let entries = &interfaces[&name];
            let is_ts = is_tailscale_interface(&name, entries);
            if !is_ts
                && (is_virtual_interface_name(&name, platform) || isolated_bridges.contains(&name))
            {
                continue;
            }
            // Skip non-Tailscale utun interfaces on macOS (VPN/system tunnels).
            if platform == "darwin" && name.to_ascii_lowercase().starts_with("utun") && !is_ts {
                continue;
            }
            for entry in entries {
                if entry.internal {
                    continue;
                }
                if platform == "windows"
                    && entry
                        .mac
                        .as_ref()
                        .is_some_and(is_windows_virtual_host_adapter_mac)
                {
                    continue;
                }
                match entry.ip {
                    IpAddr::V4(v4) => {
                        if is_private_or_tailnet_ipv4(v4) && !candidates.contains(&entry.ip) {
                            candidates.push(entry.ip);
                        }
                    }
                    IpAddr::V6(v6) if bound_host.is_ipv6() => {
                        if (is_tailnet_ipv6(v6) || is_global_unicast_ipv6(v6))
                            && !candidates.contains(&entry.ip)
                        {
                            candidates.push(entry.ip);
                        }
                    }
                    IpAddr::V6(_) => {}
                }
            }
        }
    } else {
        match bound_host {
            IpAddr::V4(v4) if is_private_or_tailnet_ipv4(v4) => candidates.push(bound_host),
            IpAddr::V6(v6) if is_tailnet_ipv6(v6) || is_global_unicast_ipv6(v6) => {
                candidates.push(bound_host)
            }
            _ => {}
        }
    }

    let mut out: Vec<ServerDirectEndpoint> = candidates
        .into_iter()
        .filter(|ip| {
            !on_cloud_vm
                || tailscale_addrs.contains(ip)
                || matches!(ip, IpAddr::V4(v4) if is_tailnet_ipv4(*v4))
        })
        .map(|ip| {
            let is_ts = tailscale_addrs.contains(&ip)
                || matches!(ip, IpAddr::V4(v4) if is_tailnet_ipv4(v4))
                || matches!(ip, IpAddr::V6(v6) if is_tailnet_ipv6(v6));
            let host_str = match ip {
                IpAddr::V4(v4) => v4.to_string(),
                IpAddr::V6(v6) => format!("[{v6}]"),
            };
            let (http_scheme, ws_scheme) = if tls_fingerprint.is_some() {
                ("https", "wss")
            } else {
                ("http", "ws")
            };
            ServerDirectEndpoint {
                kind: if is_ts {
                    DirectEndpointKind::Tailnet
                } else {
                    DirectEndpointKind::Lan
                },
                http_base_url: format!("{http_scheme}://{host_str}:{port}/"),
                ws_base_url: format!("{ws_scheme}://{host_str}:{port}/"),
                tls_fingerprint: tls_fingerprint.map(str::to_owned),
            }
        })
        .collect();
    // Order physical LAN endpoints ahead of virtual mesh/Tailnet IP endpoints so
    // same-Wi-Fi LAN routes take precedence over mesh overlay IPs within the same scheme.
    out.sort_by_key(|ep| matches!(ep.kind, DirectEndpointKind::Tailnet));
    out
}

/// Raw 300ms TCP connect probe to `169.254.169.254:80` (skips all HTTP proxies).
pub async fn probe_cloud_metadata_endpoint(addr: SocketAddr, timeout: Duration) -> bool {
    matches!(
        tokio::time::timeout(timeout, TcpStream::connect(addr)).await,
        Ok(Ok(_))
    )
}

#[cfg(unix)]
pub fn collect_system_interfaces() -> HashMap<String, Vec<NetworkInterfaceEntry>> {
    let mut head = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return HashMap::new();
    }
    let mut map: HashMap<String, Vec<NetworkInterfaceEntry>> = HashMap::new();
    let mut current = head;
    unsafe {
        while let Some(ifa) = current.as_ref() {
            if ifa.ifa_flags & libc::IFF_UP as u32 != 0 && !ifa.ifa_name.is_null() {
                let name = std::ffi::CStr::from_ptr(ifa.ifa_name)
                    .to_string_lossy()
                    .into_owned();
                let internal = (ifa.ifa_flags & libc::IFF_LOOPBACK as u32) != 0;
                if let Some(addr) = ifa.ifa_addr.as_ref() {
                    let family = addr.sa_family as libc::c_int;
                    if family == libc::AF_INET {
                        let sin = &*ifa.ifa_addr.cast::<libc::sockaddr_in>();
                        let ip = IpAddr::V4(Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes()));
                        map.entry(name).or_default().push(NetworkInterfaceEntry {
                            ip,
                            internal,
                            mac: None,
                        });
                    } else if family == libc::AF_INET6 {
                        let sin6 = &*ifa.ifa_addr.cast::<libc::sockaddr_in6>();
                        let ip = IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr));
                        map.entry(name).or_default().push(NetworkInterfaceEntry {
                            ip,
                            internal,
                            mac: None,
                        });
                    }
                }
            }
            current = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    map
}

fn parse_windows_mac_hex(text: &str) -> Option<[u8; 6]> {
    let trimmed = text.trim();
    if trimmed.len() != 17 {
        return None;
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 6 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (idx, part) in parts.into_iter().enumerate() {
        if part.len() != 2 {
            return None;
        }
        mac[idx] = u8::from_str_radix(part, 16).ok()?;
    }
    Some(mac)
}

fn extract_ipv4_from_value(value: &str) -> Option<Ipv4Addr> {
    let token: String = value
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    token.parse::<Ipv4Addr>().ok()
}

/// Parses `ipconfig /all` output (locale-agnostic: works across English, Chinese, Japanese, etc.
/// Windows codepages by matching ASCII adapter colons, `XX-XX-XX-XX-XX-XX` MACs, and `IPv4` lines).
pub fn parse_windows_ipconfig_all(raw: &[u8]) -> HashMap<String, Vec<NetworkInterfaceEntry>> {
    let text = String::from_utf8_lossy(raw);
    let mut map: HashMap<String, Vec<NetworkInterfaceEntry>> = HashMap::new();
    let mut current_name: Option<String> = None;
    let mut current_mac: Option<[u8; 6]> = None;
    let mut current_ips: Vec<Ipv4Addr> = Vec::new();

    let flush = |map: &mut HashMap<String, Vec<NetworkInterfaceEntry>>,
                 name_opt: &mut Option<String>,
                 mac_opt: &mut Option<[u8; 6]>,
                 ips: &mut Vec<Ipv4Addr>| {
        if let Some(name) = name_opt.take() {
            let mac = mac_opt.take();
            for ip in ips.drain(..) {
                map.entry(name.clone())
                    .or_default()
                    .push(NetworkInterfaceEntry {
                        ip: IpAddr::V4(ip),
                        internal: ip.is_loopback(),
                        mac,
                    });
            }
        } else {
            *mac_opt = None;
            ips.clear();
        }
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_indented = line.starts_with(' ') || line.starts_with('\t');
        if !is_indented && trimmed.ends_with(':') {
            flush(
                &mut map,
                &mut current_name,
                &mut current_mac,
                &mut current_ips,
            );
            let header = trimmed.trim_end_matches(':').trim();
            if !header.is_empty() {
                current_name = Some(header.to_owned());
            }
            continue;
        }
        if current_name.is_none() {
            continue;
        }
        let Some((lhs, rhs)) = trimmed.split_once(':') else {
            continue;
        };
        if current_mac.is_none() {
            if let Some(mac) = parse_windows_mac_hex(rhs) {
                current_mac = Some(mac);
                continue;
            }
        }
        let lhs_lower = lhs.to_ascii_lowercase();
        if lhs_lower.contains("ipv4") && !lhs_lower.contains("autoconfiguration") {
            if let Some(ip) = extract_ipv4_from_value(rhs) {
                if !current_ips.contains(&ip) {
                    current_ips.push(ip);
                }
            }
        }
    }
    flush(
        &mut map,
        &mut current_name,
        &mut current_mac,
        &mut current_ips,
    );
    map
}

#[cfg(not(unix))]
pub fn collect_system_interfaces() -> HashMap<String, Vec<NetworkInterfaceEntry>> {
    use std::net::UdpSocket;
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut map = std::process::Command::new("ipconfig")
        .arg("/all")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| parse_windows_ipconfig_all(&out.stdout))
        .unwrap_or_default();

    let mut seen_ips: HashSet<IpAddr> = map
        .values()
        .flat_map(|entries| entries.iter().map(|e| e.ip))
        .collect();

    // Supplement with fast non-blocking UDP route probes (covers default route, Tailnet,
    // and common RFC1918 LAN subnets even if ipconfig is unavailable).
    for (idx, dest) in [
        Ipv4Addr::new(192, 0, 2, 1),
        Ipv4Addr::new(100, 100, 100, 100),
        Ipv4Addr::new(192, 168, 1, 1),
        Ipv4Addr::new(192, 168, 0, 1),
        Ipv4Addr::new(10, 0, 0, 1),
        Ipv4Addr::new(172, 16, 0, 1),
    ]
    .into_iter()
    .enumerate()
    {
        if let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
            if sock.connect((dest, 9)).is_ok() {
                if let Ok(SocketAddr::V4(local)) = sock.local_addr() {
                    let ip = *local.ip();
                    let ip_addr = IpAddr::V4(ip);
                    if seen_ips.insert(ip_addr) {
                        let name = if is_tailnet_ipv4(ip) {
                            format!("tailscale{idx}")
                        } else {
                            format!("eth{idx}")
                        };
                        map.entry(name).or_default().push(NetworkInterfaceEntry {
                            ip: ip_addr,
                            internal: ip.is_loopback(),
                            mac: None,
                        });
                    }
                }
            }
        }
    }
    map
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleStatusInfo {
    pub installed: bool,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_dns_name: Option<String>,
    #[serde(default)]
    pub tailscale_ips: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_url: Option<String>,
    pub serve_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serve_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TailscalePeerInfo {
    pub host_name: String,
    pub dns_name: Option<String>,
    pub tailscale_ips: Vec<String>,
    pub os: Option<String>,
    pub online: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ParsedTailscaleStatus {
    running: bool,
    backend_state: Option<String>,
    self_dns_name: Option<String>,
    tailscale_ips: Vec<String>,
    peers: Vec<TailscalePeerInfo>,
}

/// Locates the Tailscale CLI binary even when GUI apps (macOS .app / Windows desktop)
/// inherit a minimal `PATH`.
pub fn resolve_tailscale_cli() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let candidates: Vec<PathBuf> = vec![
        PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"),
        PathBuf::from("/opt/homebrew/bin/tailscale"),
        PathBuf::from("/usr/local/bin/tailscale"),
    ];
    #[cfg(target_os = "windows")]
    let candidates: Vec<PathBuf> = {
        let mut list = vec![
            PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Tailscale\tailscale.exe"),
        ];
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            list.push(
                PathBuf::from(local_app)
                    .join("Tailscale")
                    .join("tailscale.exe"),
            );
        }
        list
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let candidates: Vec<PathBuf> = vec![
        PathBuf::from("/usr/bin/tailscale"),
        PathBuf::from("/usr/local/bin/tailscale"),
    ];

    for path in candidates {
        if path.is_file() {
            return Some(path);
        }
    }

    if let Some(path_env) = std::env::var_os("PATH") {
        let bin_name = if cfg!(windows) {
            "tailscale.exe"
        } else {
            "tailscale"
        };
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn tailscale_command(cli: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(cli);
    cmd.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn parse_tailscale_status_json(raw: &[u8]) -> Option<ParsedTailscaleStatus> {
    let parsed: Value = serde_json::from_slice(raw).ok()?;
    let backend_state = parsed
        .get("BackendState")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let running = backend_state.as_deref() == Some("Running");

    let self_obj = parsed.get("Self");
    let self_dns_name = self_obj
        .and_then(|s| s.get("DNSName"))
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let tailscale_ips = self_obj
        .and_then(|s| s.get("TailscaleIPs"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let mut peers = Vec::new();
    if let Some(peer_map) = parsed.get("Peer").and_then(Value::as_object) {
        for peer in peer_map.values() {
            let online = peer.get("Online").and_then(Value::as_bool).unwrap_or(false);
            let dns_name = peer
                .get("DNSName")
                .and_then(Value::as_str)
                .map(|s| s.trim().trim_end_matches('.'))
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let host_name = peer
                .get("HostName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    dns_name
                        .as_deref()
                        .and_then(|d| d.split('.').next())
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            let ips: Vec<String> = peer
                .get("TailscaleIPs")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let os = peer
                .get("OS")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if !ips.is_empty() || dns_name.is_some() {
                peers.push(TailscalePeerInfo {
                    host_name,
                    dns_name,
                    tailscale_ips: ips,
                    os,
                    online,
                });
            }
        }
    }

    Some(ParsedTailscaleStatus {
        running,
        backend_state,
        self_dns_name,
        tailscale_ips,
        peers,
    })
}

/// Checks whether `tailscale serve status --json` proxies HTTPS traffic on port 443
/// to the given local Kivio port (e.g. `http://127.0.0.1:3773` or `http://localhost:3773`).
fn parse_tailscale_serve_matches_port(raw: &[u8], port: u16) -> Option<String> {
    let parsed: Value = serde_json::from_slice(raw).ok()?;
    let web = parsed.get("Web")?.as_object()?;
    let target_suffixes = [
        format!("://127.0.0.1:{port}"),
        format!("://localhost:{port}"),
        format!("://[::1]:{port}"),
    ];
    for (host_port, config) in web {
        let Some(handlers) = config.get("Handlers").and_then(Value::as_object) else {
            continue;
        };
        for handler in handlers.values() {
            let Some(proxy) = handler.get("Proxy").and_then(Value::as_str) else {
                continue;
            };
            let normalized = proxy.trim().trim_end_matches('/');
            if target_suffixes
                .iter()
                .any(|suffix| normalized.ends_with(suffix))
            {
                let host = host_port
                    .strip_suffix(":443")
                    .unwrap_or(host_port.as_str())
                    .trim_end_matches('.');
                if !host.is_empty() {
                    return Some(format!("https://{host}"));
                }
            }
        }
    }
    None
}

async fn run_tailscale_status(cli: &Path) -> Result<ParsedTailscaleStatus, String> {
    let output = tokio::time::timeout(
        TAILSCALE_PROBE_TIMEOUT,
        tailscale_command(cli).args(["status", "--json"]).output(),
    )
    .await
    .map_err(|_| "Timed out querying Tailscale status".to_owned())?
    .map_err(|e| format!("Failed to launch Tailscale CLI: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if let Some(parsed) = parse_tailscale_status_json(&output.stdout) {
            return Ok(parsed);
        }
        return Err(if stderr.is_empty() {
            "Tailscale is not running".to_owned()
        } else {
            stderr
        });
    }
    parse_tailscale_status_json(&output.stdout)
        .ok_or_else(|| "Unable to parse Tailscale status JSON".to_owned())
}

async fn query_tailscale_serve_https(cli: &Path, port: u16) -> Option<String> {
    let output = tokio::time::timeout(
        TAILSCALE_PROBE_TIMEOUT,
        tailscale_command(cli)
            .args(["serve", "status", "--json"])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_tailscale_serve_matches_port(&output.stdout, port)
}

async fn verify_tailscale_https_descriptor(dns_name: &str, environment_id: &str) -> Option<String> {
    let http_base_url = format!("https://{dns_name}/");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .ok()?;
    let resp = client
        .get(format!("{http_base_url}api/v1/descriptor"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    if body.get("environmentId").and_then(Value::as_str) != Some(environment_id) {
        return None;
    }
    Some(format!("https://{dns_name}"))
}

pub async fn inspect_tailscale_status(
    port: Option<u16>,
    environment_id: Option<&str>,
) -> TailscaleStatusInfo {
    let serve_command = port.map(|p| format!("tailscale serve --bg http://127.0.0.1:{p}"));
    let Some(cli) = resolve_tailscale_cli() else {
        return TailscaleStatusInfo {
            installed: false,
            running: false,
            backend_state: None,
            self_dns_name: None,
            tailscale_ips: Vec::new(),
            https_url: None,
            serve_active: false,
            serve_command,
            detail: None,
        };
    };

    let status = match run_tailscale_status(&cli).await {
        Ok(s) => s,
        Err(detail) => {
            return TailscaleStatusInfo {
                installed: true,
                running: false,
                backend_state: None,
                self_dns_name: None,
                tailscale_ips: Vec::new(),
                https_url: None,
                serve_active: false,
                serve_command,
                detail: Some(detail),
            };
        }
    };

    let mut serve_active = false;
    let mut https_url = None;
    if status.running {
        if let Some(p) = port {
            if let Some(served) = query_tailscale_serve_https(&cli, p).await {
                serve_active = true;
                https_url = Some(served);
            }
        }
        if https_url.is_none() {
            if let (Some(dns_name), Some(env_id)) =
                (status.self_dns_name.as_deref(), environment_id)
            {
                if let Some(verified) = verify_tailscale_https_descriptor(dns_name, env_id).await {
                    https_url = Some(verified);
                }
            }
        }
    }

    TailscaleStatusInfo {
        installed: true,
        running: status.running,
        backend_state: status.backend_state,
        self_dns_name: status.self_dns_name,
        tailscale_ips: status.tailscale_ips,
        https_url,
        serve_active,
        serve_command,
        detail: None,
    }
}

pub async fn list_tailscale_online_peers() -> Vec<TailscalePeerInfo> {
    let Some(cli) = resolve_tailscale_cli() else {
        return Vec::new();
    };
    match run_tailscale_status(&cli).await {
        Ok(status) if status.running => status
            .peers
            .into_iter()
            .filter(|peer| peer.online)
            .collect(),
        _ => Vec::new(),
    }
}

pub async fn set_tailscale_serve(
    port: u16,
    enabled: bool,
    environment_id: Option<&str>,
) -> Result<TailscaleStatusInfo, String> {
    let cli = resolve_tailscale_cli()
        .ok_or_else(|| "Tailscale is not installed on this device".to_owned())?;
    let current = run_tailscale_status(&cli).await?;
    if !current.running {
        return Err("Tailscale is installed but not signed in or running".to_owned());
    }

    let args: Vec<String> = if enabled {
        vec![
            "serve".to_owned(),
            "--bg".to_owned(),
            format!("http://127.0.0.1:{port}"),
        ]
    } else {
        vec![
            "serve".to_owned(),
            "--https=443".to_owned(),
            "off".to_owned(),
        ]
    };

    let output = tokio::time::timeout(
        TAILSCALE_SERVE_CMD_TIMEOUT,
        tailscale_command(&cli).args(&args).output(),
    )
    .await
    .map_err(|_| "Timed out configuring Tailscale Serve".to_owned())?
    .map_err(|e| format!("Failed to run Tailscale Serve: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if msg.is_empty() {
            "Tailscale Serve returned a non-zero exit status".to_owned()
        } else {
            msg
        });
    }

    Ok(inspect_tailscale_status(Some(port), environment_id).await)
}

async fn probe_tailscale_https_endpoint(
    environment_id: &str,
    port: u16,
) -> Option<ServerDirectEndpoint> {
    let status = inspect_tailscale_status(Some(port), Some(environment_id)).await;
    let https_origin = status.https_url?;
    let trimmed = https_origin.trim_end_matches('/');
    let host_part = trimmed.strip_prefix("https://")?;
    Some(ServerDirectEndpoint {
        kind: DirectEndpointKind::Tailnet,
        http_base_url: format!("https://{host_part}/"),
        ws_base_url: format!("wss://{host_part}/"),
        tls_fingerprint: None,
    })
}

pub fn current_platform_info() -> EnvironmentPlatformInfo {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "windows",
        "linux" => "linux",
        other => other,
    }
    .to_owned();
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    }
    .to_owned();
    EnvironmentPlatformInfo {
        os,
        arch,
        machine: super::machine::machine_kind(),
    }
}

pub fn default_capabilities(agent_activity_publishing: bool) -> BTreeMap<String, Value> {
    let mut caps = BTreeMap::new();
    caps.insert("accessTokenRenewal".into(), json!(true));
    caps.insert("sessionKeyPairing".into(), json!(true));
    caps.insert("connectionProbe".into(), json!(true));
    caps.insert("attachmentUploads".into(), json!(true));
    caps.insert("signedAssets".into(), json!(true));
    caps.insert("htmlPreviewTheme".into(), json!(true));
    caps.insert("shellStream".into(), json!(true));
    caps.insert("shellThreadFamilies".into(), json!(true));
    caps.insert("shellOlderSettled".into(), json!(true));
    caps.insert("commandReceipts".into(), json!(true));
    caps.insert("commandStatusLookup".into(), json!(true));
    caps.insert("conditionalChatStop".into(), json!(true));
    caps.insert("conditionalChatConsent".into(), json!(true));
    caps.insert("conditionalAutomationCancel".into(), json!(true));
    caps.insert("botGroups".into(), json!(true));
    caps.insert("mobileCatalog".into(), json!(true));
    caps.insert("hostResources".into(), json!(true));
    caps.insert("previewTunnel".into(), json!(true));
    caps.insert("previewTunnelSetting".into(), json!(true));
    caps.insert("kivioLink".into(), json!(true));
    caps.insert("lanPinnedTls".into(), json!(true));
    caps.insert("deviceApproval".into(), json!(true));
    caps.insert("wsAckWindow".into(), json!(DEFAULT_WS_ACK_WINDOW));
    caps.insert("nativePushRelay".into(), json!(1));
    caps.insert(
        "mobilePushLeaseSeconds".into(),
        json!(super::auth::MAX_NOTIFICATION_LEASE_SECONDS),
    );
    if crate::remote_web::push::unified_available() {
        caps.insert("unifiedPush".into(), json!(true));
    }
    // Peer Links & Thread Handoff capabilities aligned with @peer-handoff (#9)
    caps.insert("peerLinks".into(), json!(true));
    caps.insert("mcpModeLimitHeader".into(), json!(true));
    caps.insert("linkFence".into(), json!(true));
    caps.insert("linkThreadStream".into(), json!(true));
    caps.insert("linkClientPairing".into(), json!(true));
    caps.insert("linkPairingForLink".into(), json!(true));
    caps.insert("threadHandoff".into(), json!(true));
    caps.insert("threadImport".into(), json!(true));
    caps.insert(
        "agentActivityPublishing".into(),
        json!(agent_activity_publishing),
    );
    caps
}

#[derive(Clone, Default)]
struct CachedRuntimeDescriptorFields {
    always_on: Option<bool>,
    custom_label: Option<String>,
    agent_activity_publishing: bool,
}

#[derive(Clone, Default)]
struct CachedTailscaleEndpoint {
    endpoint: Option<ServerDirectEndpoint>,
    probed_at: Option<Instant>,
    probed_port: Option<u16>,
}

/// Manages `GET /api/v1/descriptor` with a 1s single-flight disk read timeout
/// and last-value memory fallback so liveness probes never stall on slow I/O.
pub struct EnvironmentDescriptorService {
    app_data_dir: PathBuf,
    environment_id: String,
    default_label: String,
    platform: EnvironmentPlatformInfo,
    on_cloud_vm: OnceCell<bool>,
    tailscale_cache: Mutex<CachedTailscaleEndpoint>,
    lan_tls_endpoint: Mutex<Option<(u16, String)>>,
    last_fields: Arc<Mutex<CachedRuntimeDescriptorFields>>,
    single_flight: Arc<Semaphore>,
}

impl EnvironmentDescriptorService {
    pub fn new(app_data_dir: PathBuf, default_label: String) -> Result<Self, String> {
        let environment_id = load_or_init_environment_id(&app_data_dir)?;
        let label = if default_label.trim().is_empty() {
            "Kivio Host".to_owned()
        } else {
            default_label.trim().to_owned()
        };
        // Record initial uptime slot best-effort.
        let _ = save_uptime_slot(&app_data_dir, chrono::Utc::now().timestamp_millis());
        let initial_always_on =
            read_always_on(&app_data_dir, chrono::Utc::now().timestamp_millis());

        Ok(Self {
            app_data_dir,
            environment_id,
            default_label: label,
            platform: current_platform_info(),
            on_cloud_vm: OnceCell::new(),
            tailscale_cache: Mutex::new(CachedTailscaleEndpoint::default()),
            lan_tls_endpoint: Mutex::new(None),
            last_fields: Arc::new(Mutex::new(CachedRuntimeDescriptorFields {
                always_on: initial_always_on,
                custom_label: None,
                agent_activity_publishing: false,
            })),
            single_flight: Arc::new(Semaphore::new(1)),
        })
    }

    pub fn set_lan_tls_endpoint(&self, endpoint: Option<(u16, String)>) {
        *self.lan_tls_endpoint.lock() = endpoint;
    }

    pub fn lan_tls_endpoint(&self) -> Option<(u16, String)> {
        self.lan_tls_endpoint.lock().clone()
    }

    pub fn environment_id(&self) -> &str {
        &self.environment_id
    }

    pub fn app_data_dir(&self) -> &Path {
        &self.app_data_dir
    }

    pub fn default_label(&self) -> &str {
        &self.default_label
    }

    pub fn platform(&self) -> &EnvironmentPlatformInfo {
        &self.platform
    }

    pub fn invalidate_tailscale_cache(&self) {
        *self.tailscale_cache.lock() = CachedTailscaleEndpoint::default();
    }

    /// Returns the active verified Tailscale Serve HTTPS origin (without trailing slash)
    /// for `port`, reusing the 30-second TTL cache and returning `None` immediately when
    /// Tailscale CLI is not installed.
    pub async fn tailscale_https_url(&self, port: u16) -> Option<String> {
        if port == 0 || resolve_tailscale_cli().is_none() {
            return None;
        }
        let cached = {
            let guard = self.tailscale_cache.lock();
            let fresh = guard.probed_port == Some(port)
                && guard
                    .probed_at
                    .is_some_and(|at| at.elapsed() < TAILSCALE_CACHE_TTL);
            fresh.then(|| guard.endpoint.clone())
        };
        let ep = match cached {
            Some(ep) => ep,
            None => {
                let found = probe_tailscale_https_endpoint(&self.environment_id, port).await;
                *self.tailscale_cache.lock() = CachedTailscaleEndpoint {
                    endpoint: found.clone(),
                    probed_at: Some(Instant::now()),
                    probed_port: Some(port),
                };
                found
            }
        };
        ep.map(|e| e.http_base_url.trim_end_matches('/').to_owned())
    }

    pub async fn is_cloud_vm(&self) -> bool {
        *self
            .on_cloud_vm
            .get_or_init(|| async {
                probe_cloud_metadata_endpoint(CLOUD_METADATA_ADDR, CLOUD_METADATA_TIMEOUT).await
            })
            .await
    }

    pub async fn resolve_direct_endpoints(
        &self,
        bound_addr: Option<SocketAddr>,
    ) -> Vec<ServerDirectEndpoint> {
        let lan_tls = self.lan_tls_endpoint();
        let need_lan_interfaces = lan_tls.is_some()
            || bound_addr.is_some_and(|addr| !addr.ip().is_loopback() && addr.port() != 0);

        let mut endpoints = Vec::new();
        // 1. Canonical priority #1: Trusted-CA Tailscale Serve HTTPS (`https://*.ts.net`, no `tlsFingerprint`).
        //    Works across LAN and WAN under standard OS CA validation on Desktop, Browser, and Mobile.
        if let Some(addr) = bound_addr.filter(|a| a.port() != 0) {
            let cached = {
                let guard = self.tailscale_cache.lock();
                let fresh = guard.probed_port == Some(addr.port())
                    && guard
                        .probed_at
                        .is_some_and(|at| at.elapsed() < TAILSCALE_CACHE_TTL);
                fresh.then(|| guard.endpoint.clone())
            };
            let ts_ep = match cached {
                Some(ep) => ep,
                None => {
                    let found =
                        probe_tailscale_https_endpoint(&self.environment_id, addr.port()).await;
                    *self.tailscale_cache.lock() = CachedTailscaleEndpoint {
                        endpoint: found.clone(),
                        probed_at: Some(Instant::now()),
                        probed_port: Some(addr.port()),
                    };
                    found
                }
            };
            if let Some(ts_ep) = ts_ep {
                endpoints.push(ts_ep);
            }
        }

        if need_lan_interfaces {
            let on_cloud_vm = self.is_cloud_vm().await;
            let interfaces = collect_system_interfaces();
            let need_linux_bridges = self.platform.os == "linux"
                && (lan_tls.is_some() || bound_addr.is_some_and(|addr| addr.ip().is_unspecified()));
            let isolated_bridges = if need_linux_bridges {
                let names: Vec<String> = interfaces.keys().cloned().collect();
                tokio::task::spawn_blocking(move || {
                    read_isolated_linux_bridges(&names, Path::new("/sys/class/net"))
                })
                .await
                .unwrap_or_default()
            } else {
                HashSet::new()
            };

            // 2. Canonical priority #2: Companion LAN Pinned-TLS (`https://<ip>:<tls_port>/`, `tlsFingerprint`),
            //    with physical LAN NICs ordered ahead of mesh/Tailnet IPs.
            if let Some((tls_port, tls_fp)) = lan_tls {
                let tls_eps = resolve_bound_tls_direct_endpoints(
                    &self.platform.os,
                    IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    tls_port,
                    &tls_fp,
                    &interfaces,
                    on_cloud_vm,
                    &isolated_bridges,
                );
                for ep in tls_eps {
                    if !endpoints.iter().any(|existing: &ServerDirectEndpoint| {
                        existing.http_base_url == ep.http_base_url
                    }) {
                        endpoints.push(ep);
                    }
                }
            }

            // 3. Canonical priority #3: Plain HTTP (`http://<ip>:<port>/`, local browser cookie pairing only).
            if let Some(addr) = bound_addr.filter(|a| !a.ip().is_loopback() && a.port() != 0) {
                let http_eps = resolve_bound_direct_endpoints(
                    &self.platform.os,
                    addr.ip(),
                    addr.port(),
                    &interfaces,
                    on_cloud_vm,
                    &isolated_bridges,
                );
                for ep in http_eps {
                    if !endpoints
                        .iter()
                        .any(|existing| existing.http_base_url == ep.http_base_url)
                    {
                        endpoints.push(ep);
                    }
                }
            }
        }

        endpoints
    }

    async fn read_runtime_fields_with_fallback(&self) -> CachedRuntimeDescriptorFields {
        self.read_runtime_fields_with_loader(DESCRIPTOR_IO_TIMEOUT, {
            let app_data_dir = self.app_data_dir.clone();
            move || {
                let now_ms = chrono::Utc::now().timestamp_millis();
                let always_on = read_always_on(&app_data_dir, now_ms);
                let link_cfg_path = kivio_link_dir(&app_data_dir).join("cloud_link.json");
                let link_val: Option<Value> = read_private_json(&link_cfg_path, "cloud_link")
                    .ok()
                    .flatten();
                let custom_label = link_val
                    .as_ref()
                    .and_then(|v| v.get("label"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let agent_activity_publishing = link_val
                    .as_ref()
                    .and_then(|v| v.get("notificationsEnabled"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                CachedRuntimeDescriptorFields {
                    always_on,
                    custom_label,
                    agent_activity_publishing,
                }
            }
        })
        .await
    }

    async fn read_runtime_fields_with_loader<F>(
        &self,
        timeout: Duration,
        loader: F,
    ) -> CachedRuntimeDescriptorFields
    where
        F: FnOnce() -> CachedRuntimeDescriptorFields + Send + 'static,
    {
        let last_fields = Arc::clone(&self.last_fields);
        let single_flight = Arc::clone(&self.single_flight);

        let refresh = async move {
            let Ok(_permit) = single_flight.acquire_owned().await else {
                return last_fields.lock().clone();
            };
            let loaded = tokio::task::spawn_blocking(loader).await.ok();
            if let Some(fields) = loaded {
                *last_fields.lock() = fields.clone();
                fields
            } else {
                last_fields.lock().clone()
            }
        };

        match tokio::time::timeout(timeout, refresh).await {
            Ok(fields) => fields,
            Err(_) => self.last_fields.lock().clone(),
        }
    }

    pub async fn descriptor(
        &self,
        bound_addr: Option<SocketAddr>,
    ) -> ExecutionEnvironmentDescriptor {
        let fields = self.read_runtime_fields_with_fallback().await;
        let direct_endpoints = self.resolve_direct_endpoints(bound_addr).await;
        let label = fields
            .custom_label
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.default_label.clone());
        ExecutionEnvironmentDescriptor {
            environment_id: self.environment_id.clone(),
            label,
            server_version: crate::KIVIO_APP_VERSION.to_owned(),
            protocol_version: 1,
            db_migration: Some("v1".into()),
            platform: self.platform.clone(),
            always_on: fields.always_on,
            direct_endpoints,
            capabilities: default_capabilities(fields.agent_activity_publishing),
        }
    }
}

#[derive(Default)]
struct CpuTicksSample {
    busy: u64,
    total: u64,
}

static PREV_CPU_SAMPLE: std::sync::LazyLock<Mutex<Option<CpuTicksSample>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

/// Samples live host CPU & memory availability for cross-machine load balancing.
pub fn sample_host_resources() -> HostResourcesSnapshot {
    let cpu_count = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1)
        .max(1);
    let (available_memory_bytes, total_memory_bytes) = sample_memory_bytes();
    let cpu_utilization = sample_cpu_utilization().clamp(0.0, 1.0);
    HostResourcesSnapshot {
        cpu_count,
        cpu_utilization,
        available_memory_bytes,
        total_memory_bytes,
        sampled_at: chrono::Utc::now().timestamp_millis(),
    }
}

fn sample_cpu_utilization() -> f64 {
    let Some(curr) = read_os_cpu_ticks() else {
        return 0.0;
    };
    let mut prev_guard = PREV_CPU_SAMPLE.lock();
    let util = if let Some(prev) = prev_guard.as_ref() {
        let delta_total = curr.total.saturating_sub(prev.total);
        let delta_busy = curr.busy.saturating_sub(prev.busy);
        if delta_total > 0 {
            (delta_busy as f64) / (delta_total as f64)
        } else {
            0.0
        }
    } else if curr.total > 0 {
        // First sample: short 15ms micro-window or instantaneous loadavg fallback
        loadavg_utilization_fallback().unwrap_or(0.05)
    } else {
        0.0
    };
    *prev_guard = Some(curr);
    util
}

#[cfg(unix)]
fn loadavg_utilization_fallback() -> Option<f64> {
    let mut avg = [0.0f64; 3];
    let n = unsafe { libc::getloadavg(avg.as_mut_ptr(), 1) };
    if n >= 1 {
        let cpus = std::thread::available_parallelism()
            .map(|c| c.get() as f64)
            .unwrap_or(1.0)
            .max(1.0);
        Some((avg[0] / cpus).clamp(0.0, 1.0))
    } else {
        None
    }
}

#[cfg(not(unix))]
fn loadavg_utilization_fallback() -> Option<f64> {
    None
}

#[cfg(target_os = "macos")]
fn read_os_cpu_ticks() -> Option<CpuTicksSample> {
    #[repr(C)]
    #[derive(Default)]
    struct HostCpuLoadInfo {
        cpu_ticks: [u32; 4], // USER=0, SYSTEM=1, IDLE=2, NICE=3
    }
    extern "C" {
        fn mach_host_self() -> u32;
        fn host_statistics(
            host_priv: u32,
            flavor: i32,
            host_info_out: *mut i32,
            host_info_out_cnt: *mut u32,
        ) -> i32;
    }
    const HOST_CPU_LOAD_INFO: i32 = 3;
    let mut info = HostCpuLoadInfo::default();
    let mut count = 4u32;
    let kr = unsafe {
        host_statistics(
            mach_host_self(),
            HOST_CPU_LOAD_INFO,
            (&mut info as *mut HostCpuLoadInfo).cast::<i32>(),
            &mut count,
        )
    };
    if kr != 0 {
        return None;
    }
    let user = u64::from(info.cpu_ticks[0]);
    let sys = u64::from(info.cpu_ticks[1]);
    let idle = u64::from(info.cpu_ticks[2]);
    let nice = u64::from(info.cpu_ticks[3]);
    let busy = user + sys + nice;
    Some(CpuTicksSample {
        busy,
        total: busy + idle,
    })
}

#[cfg(target_os = "linux")]
fn read_os_cpu_ticks() -> Option<CpuTicksSample> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|v| v.parse::<u64>().ok())
        .collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
    let total: u64 = nums.iter().sum();
    Some(CpuTicksSample {
        busy: total.saturating_sub(idle),
        total,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read_os_cpu_ticks() -> Option<CpuTicksSample> {
    None
}

#[cfg(target_os = "macos")]
fn sample_memory_bytes() -> (u64, u64) {
    let mut total: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    if let Ok(name) = std::ffi::CString::new("hw.memsize") {
        unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&mut total as *mut u64).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            );
        }
    }
    #[repr(C)]
    #[derive(Default)]
    struct VmStatistics64 {
        free_count: u32,
        active_count: u32,
        inactive_count: u32,
        wire_count: u32,
        zero_fill_count: u64,
        reactivations: u64,
        pageins: u64,
        pageouts: u64,
        faults: u64,
        cow_faults: u64,
        lookups: u64,
        hits: u64,
        purges: u64,
        purgeable_count: u32,
        speculative_count: u32,
        decompressions: u64,
        compressions: u64,
        swapins: u64,
        swapouts: u64,
        compressor_page_count: u32,
        throttled_count: u32,
        external_page_count: u32,
        internal_page_count: u32,
        total_uncompressed_pages_in_compressor: u64,
    }
    extern "C" {
        fn mach_host_self() -> u32;
        fn host_page_size(host: u32, out_page_size: *mut usize) -> i32;
        fn host_statistics64(
            host_priv: u32,
            flavor: i32,
            host_info64_out: *mut i32,
            host_info64_out_cnt: *mut u32,
        ) -> i32;
    }
    const HOST_VM_INFO64: i32 = 4;
    let mut page_size: usize = 4096;
    let mut vm = VmStatistics64::default();
    let mut count = (std::mem::size_of::<VmStatistics64>() / std::mem::size_of::<i32>()) as u32;
    let kr = unsafe {
        let host = mach_host_self();
        let _ = host_page_size(host, &mut page_size);
        host_statistics64(
            host,
            HOST_VM_INFO64,
            (&mut vm as *mut VmStatistics64).cast::<i32>(),
            &mut count,
        )
    };
    if kr == 0 && total > 0 {
        // Available reclaimable + free pages on macOS (free + inactive + external file cache).
        let avail_pages = u64::from(vm.free_count)
            .saturating_add(u64::from(vm.inactive_count))
            .saturating_add(u64::from(vm.purgeable_count));
        let avail = (avail_pages.saturating_mul(page_size as u64)).min(total);
        return (avail.max(total / 20), total);
    }
    let fallback_total = total.max(8 * 1024 * 1024 * 1024);
    (fallback_total / 2, fallback_total)
}

#[cfg(target_os = "linux")]
fn sample_memory_bytes() -> (u64, u64) {
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        let mut total_kb = None;
        let mut avail_kb = None;
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<u64>().ok());
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<u64>().ok());
            }
        }
        if let (Some(t), Some(a)) = (total_kb, avail_kb) {
            return ((a * 1024).min(t * 1024), t * 1024);
        }
    }
    let fallback = 8 * 1024 * 1024 * 1024;
    (fallback / 2, fallback)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sample_memory_bytes() -> (u64, u64) {
    let fallback = 8 * 1024 * 1024 * 1024;
    (fallback / 2, fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn always_on_requires_two_full_days_and_tolerates_one_maintenance_day() {
        let base_slot = 1_000_000i64;
        let mut history: Option<UptimeHistory> = None;

        // Only 1 full day measured -> None!
        for s in 0..=SLOTS_PER_DAY {
            let next = record_uptime(history.as_ref(), (base_slot + s) * SLOT_MILLIS);
            history = Some(next);
        }
        assert_eq!(
            classify_always_on(
                history.as_ref().unwrap(),
                (base_slot + SLOTS_PER_DAY) * SLOT_MILLIS
            ),
            None
        );

        // Build 3 full days: Day 1 = 270 slots (>=264), Day 2 = 100 slots (maintenance), Day 3 = 265 slots (>=264).
        let since = base_slot;
        let mut slots = Vec::new();
        for s in 0..270 {
            slots.push(since + s);
        }
        for s in 0..100 {
            slots.push(since + SLOTS_PER_DAY + s);
        }
        for s in 0..265 {
            slots.push(since + SLOTS_PER_DAY * 2 + s);
        }
        let end_slot = since + SLOTS_PER_DAY * 3;
        let hist = UptimeHistory { since, slots };
        assert_eq!(
            classify_always_on(&hist, end_slot * SLOT_MILLIS),
            Some(true)
        );

        // Laptop offline most of 2 of 3 days -> Some(false)
        let mut laptop_slots = Vec::new();
        for s in 0..80 {
            laptop_slots.push(since + s);
        }
        for s in 0..280 {
            laptop_slots.push(since + SLOTS_PER_DAY + s);
        }
        for s in 0..120 {
            laptop_slots.push(since + SLOTS_PER_DAY * 2 + s);
        }
        let laptop_hist = UptimeHistory {
            since,
            slots: laptop_slots,
        };
        assert_eq!(
            classify_always_on(&laptop_hist, end_slot * SLOT_MILLIS),
            Some(false)
        );
    }

    #[test]
    fn direct_endpoints_suppress_cloud_vm_lan_isolated_linux_bridges_and_hyperv_macs() {
        let sysfs = tempfile::tempdir().unwrap();
        // Create isolated container bridge `br-isolated` (veth0 without `device`)
        fs::create_dir_all(sysfs.path().join("br-isolated/bridge")).unwrap();
        fs::create_dir_all(sysfs.path().join("br-isolated/brif/veth0")).unwrap();
        fs::create_dir_all(sysfs.path().join("veth0")).unwrap();
        // Create hardware-uplinked bridge `br0` -> `bond0` -> `lower_eth0` -> `eth0/device`
        fs::create_dir_all(sysfs.path().join("br0/bridge")).unwrap();
        fs::create_dir_all(sysfs.path().join("br0/brif/bond0")).unwrap();
        fs::create_dir_all(sysfs.path().join("bond0/lower_eth0")).unwrap();
        fs::create_dir_all(sysfs.path().join("eth0/device")).unwrap();

        let isolated =
            read_isolated_linux_bridges(&["br-isolated".into(), "br0".into()], sysfs.path());
        assert!(isolated.contains("br-isolated"));
        assert!(!isolated.contains("br0"));

        let mut ifaces = HashMap::new();
        ifaces.insert(
            "br-isolated".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V4(Ipv4Addr::new(172, 18, 0, 1)),
                internal: false,
                mac: None,
            }],
        );
        ifaces.insert(
            "br0".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)),
                internal: false,
                mac: None,
            }],
        );
        ifaces.insert(
            "tailscale0".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V4(Ipv4Addr::new(100, 90, 10, 5)),
                internal: false,
                mac: None,
            }],
        );
        ifaces.insert(
            "vEthernet (WSL)".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V4(Ipv4Addr::new(172, 24, 16, 1)),
                internal: false,
                mac: Some([0x00, 0x15, 0x5d, 0x12, 0x34, 0x56]),
            }],
        );

        // On Linux non-cloud host: keeps br0 (lan) and tailscale0 (tailnet), drops br-isolated.
        let linux_eps = resolve_bound_direct_endpoints(
            "linux",
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            3773,
            &ifaces,
            false,
            &isolated,
        );
        assert!(linux_eps
            .iter()
            .any(|e| e.kind == DirectEndpointKind::Lan
                && e.http_base_url == "http://192.168.1.50:3773/"));
        assert!(linux_eps
            .iter()
            .any(|e| e.kind == DirectEndpointKind::Tailnet
                && e.http_base_url == "http://100.90.10.5:3773/"));
        assert!(!linux_eps
            .iter()
            .any(|e| e.http_base_url.contains("172.18.0.1")));

        // On Cloud VM (`on_cloud_vm = true`): suppresses RFC1918 LAN `192.168.1.50`, keeps ONLY Tailscale!
        let cloud_eps = resolve_bound_direct_endpoints(
            "linux",
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            3773,
            &ifaces,
            true,
            &isolated,
        );
        assert_eq!(cloud_eps.len(), 1);
        assert_eq!(cloud_eps[0].kind, DirectEndpointKind::Tailnet);
        assert_eq!(cloud_eps[0].http_base_url, "http://100.90.10.5:3773/");

        // On Windows: drops 00:15:5D Hyper-V/WSL MAC.
        let win_eps = resolve_bound_direct_endpoints(
            "windows",
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            3773,
            &ifaces,
            false,
            &HashSet::new(),
        );
        assert!(!win_eps
            .iter()
            .any(|e| e.http_base_url.contains("172.24.16.1")));
    }

    #[tokio::test]
    async fn descriptor_single_flight_timeout_falls_back_to_last_cached_fields() {
        let dir = tempfile::tempdir().unwrap();
        let svc = EnvironmentDescriptorService::new(dir.path().to_path_buf(), "Studio Mac".into())
            .unwrap();

        let fast = svc
            .read_runtime_fields_with_loader(Duration::from_millis(200), || {
                CachedRuntimeDescriptorFields {
                    always_on: Some(true),
                    custom_label: Some("Office Mac".into()),
                    agent_activity_publishing: true,
                }
            })
            .await;
        assert_eq!(fast.always_on, Some(true));
        assert_eq!(fast.custom_label.as_deref(), Some("Office Mac"));

        // Simulate stalled disk read exceeding timeout -> immediately returns cached "Office Mac"!
        let stalled = svc
            .read_runtime_fields_with_loader(Duration::from_millis(30), || {
                std::thread::sleep(Duration::from_millis(250));
                CachedRuntimeDescriptorFields {
                    always_on: Some(false),
                    custom_label: Some("Stalled".into()),
                    agent_activity_publishing: false,
                }
            })
            .await;
        assert_eq!(stalled.always_on, Some(true));
        assert_eq!(stalled.custom_label.as_deref(), Some("Office Mac"));

        let snap = sample_host_resources();
        assert!(snap.cpu_count >= 1);
        assert!(snap.total_memory_bytes >= snap.available_memory_bytes);
        assert!((0.0..=1.0).contains(&snap.cpu_utilization));
    }

    #[test]
    fn direct_endpoints_detect_mesh_interfaces_and_dual_stack_ipv6() {
        let mut ifaces = HashMap::new();
        ifaces.insert(
            "et0".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V4(Ipv4Addr::new(10, 144, 0, 2)),
                internal: false,
                mac: None,
            }],
        );
        ifaces.insert(
            "zt1234".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V4(Ipv4Addr::new(10, 244, 1, 8)),
                internal: false,
                mac: None,
            }],
        );
        ifaces.insert(
            "en0".into(),
            vec![
                NetworkInterfaceEntry {
                    ip: IpAddr::V4(Ipv4Addr::new(192, 168, 3, 10)),
                    internal: false,
                    mac: None,
                },
                NetworkInterfaceEntry {
                    ip: IpAddr::V6("240e:3b4:1234::10".parse().unwrap()),
                    internal: false,
                    mac: None,
                },
                NetworkInterfaceEntry {
                    ip: IpAddr::V6("fe80::1".parse().unwrap()),
                    internal: false,
                    mac: None,
                },
                NetworkInterfaceEntry {
                    ip: IpAddr::V6("2001:db8::1".parse().unwrap()),
                    internal: false,
                    mac: None,
                },
            ],
        );
        ifaces.insert(
            "utun5".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V6("fd7a:115c:a1e0::42".parse().unwrap()),
                internal: false,
                mac: None,
            }],
        );

        let v6_eps = resolve_bound_direct_endpoints(
            "darwin",
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            3773,
            &ifaces,
            false,
            &HashSet::new(),
        );
        assert!(v6_eps.iter().any(|e| e.kind == DirectEndpointKind::Tailnet
            && e.http_base_url == "http://10.144.0.2:3773/"));
        assert!(v6_eps.iter().any(|e| e.kind == DirectEndpointKind::Tailnet
            && e.http_base_url == "http://10.244.1.8:3773/"));
        assert!(v6_eps.iter().any(|e| e.kind == DirectEndpointKind::Tailnet
            && e.http_base_url == "http://[fd7a:115c:a1e0::42]:3773/"));
        assert!(v6_eps.iter().any(|e| e.kind == DirectEndpointKind::Lan
            && e.http_base_url == "http://[240e:3b4:1234::10]:3773/"));
        assert!(!v6_eps.iter().any(|e| e.http_base_url.contains("fe80::1")));
        assert!(!v6_eps.iter().any(|e| e.http_base_url.contains("2001:db8")));
    }

    #[test]
    fn tailscale_status_and_serve_json_parsers_extract_peers_and_matching_port() {
        let status_json = br#"{
            "BackendState": "Running",
            "Self": {
                "DNSName": "zmair-mac.tail1a2b.ts.net.",
                "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::10"]
            },
            "Peer": {
                "node1": {
                    "HostName": "ZHY",
                    "DNSName": "zhy.tail1a2b.ts.net.",
                    "TailscaleIPs": ["100.64.0.20"],
                    "OS": "windows",
                    "Online": true
                },
                "node2": {
                    "HostName": "offline-box",
                    "DNSName": "offline.tail1a2b.ts.net.",
                    "TailscaleIPs": ["100.64.0.30"],
                    "OS": "linux",
                    "Online": false
                }
            }
        }"#;
        let parsed = parse_tailscale_status_json(status_json).expect("parsed status");
        assert!(parsed.running);
        assert_eq!(
            parsed.self_dns_name.as_deref(),
            Some("zmair-mac.tail1a2b.ts.net")
        );
        assert_eq!(
            parsed.tailscale_ips,
            vec!["100.64.0.10", "fd7a:115c:a1e0::10"]
        );
        assert_eq!(parsed.peers.len(), 2);
        let online: Vec<_> = parsed.peers.iter().filter(|p| p.online).collect();
        assert_eq!(online.len(), 1);
        assert_eq!(online[0].host_name, "ZHY");
        assert_eq!(online[0].dns_name.as_deref(), Some("zhy.tail1a2b.ts.net"));

        let serve_json = br#"{
            "Web": {
                "zmair-mac.tail1a2b.ts.net:443": {
                    "Handlers": {
                        "/": { "Proxy": "http://127.0.0.1:3773" }
                    }
                }
            }
        }"#;
        assert_eq!(
            parse_tailscale_serve_matches_port(serve_json, 3773).as_deref(),
            Some("https://zmair-mac.tail1a2b.ts.net")
        );
        assert_eq!(parse_tailscale_serve_matches_port(serve_json, 4000), None);
    }

    #[test]
    fn parse_windows_ipconfig_all_extracts_physical_lan_and_filters_wsl_mac_and_virtual_names() {
        let sample = "\r\n\
Ethernet adapter vEthernet (WSL (Hyper-V firewall)):\r\n\
   Physical Address. . . . . . . . . : 00-15-5D-95-A6-2B\r\n\
   IPv4 Address. . . . . . . . . . . : 172.27.16.1(Preferred)\r\n\
   Subnet Mask . . . . . . . . . . . : 255.255.240.0\r\n\
\r\n\
无线局域网适配器 WLAN:\r\n\
   物理地址. . . . . . . . . . . . . : A4-B1-C2-D3-E4-F5\r\n\
   IPv4 地址 . . . . . . . . . . . . : 192.168.31.42(首选)\r\n\
   默认网关. . . . . . . . . . . . . : 192.168.31.1\r\n\
\r\n\
Unknown adapter Tailscale:\r\n\
   IPv4 Address. . . . . . . . . . . : 100.64.12.34(Preferred)\r\n\
";
        let ifaces = parse_windows_ipconfig_all(sample.as_bytes());
        assert_eq!(ifaces.len(), 3);
        let endpoints = resolve_bound_direct_endpoints(
            "windows",
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            3773,
            &ifaces,
            false,
            &HashSet::new(),
        );
        assert!(endpoints.iter().any(|e| e.kind == DirectEndpointKind::Lan
            && e.http_base_url == "http://192.168.31.42:3773/"));
        assert!(endpoints
            .iter()
            .any(|e| e.kind == DirectEndpointKind::Tailnet
                && e.http_base_url == "http://100.64.12.34:3773/"));
        assert!(
            !endpoints
                .iter()
                .any(|e| e.http_base_url.contains("172.27.16.1")),
            "WSL / Hyper-V adapter must be filtered out"
        );
        // Physical LAN must precede virtual mesh/Tailnet IPs within the same scheme.
        assert_eq!(endpoints[0].kind, DirectEndpointKind::Lan);
        assert_eq!(endpoints[1].kind, DirectEndpointKind::Tailnet);
    }

    #[tokio::test]
    async fn resolve_direct_endpoints_orders_trusted_tailscale_https_ahead_of_lan_pinned_tls() {
        let dir = tempfile::tempdir().unwrap();
        let svc = EnvironmentDescriptorService::new(dir.path().to_path_buf(), "Studio Mac".into())
            .unwrap();
        let fp = format!("sha256:{}", "ab".repeat(32));
        svc.set_lan_tls_endpoint(Some((3774, fp.clone())));
        *svc.tailscale_cache.lock() = CachedTailscaleEndpoint {
            endpoint: Some(ServerDirectEndpoint {
                kind: DirectEndpointKind::Tailnet,
                http_base_url: "https://studio-mac.tail1a2b.ts.net/".into(),
                ws_base_url: "wss://studio-mac.tail1a2b.ts.net/".into(),
                tls_fingerprint: None,
            }),
            probed_at: Some(Instant::now()),
            probed_port: Some(3773),
        };

        let eps = svc
            .resolve_direct_endpoints(Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3773)))
            .await;
        assert!(!eps.is_empty());
        assert_eq!(
            eps[0].http_base_url, "https://studio-mac.tail1a2b.ts.net/",
            "trusted-CA Tailscale Serve HTTPS must always come first: {eps:?}"
        );
        assert_eq!(eps[0].tls_fingerprint, None);
        for pinned in eps.iter().skip(1) {
            assert_eq!(pinned.tls_fingerprint.as_deref(), Some(fp.as_str()));
        }
    }
}
