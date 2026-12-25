//! LAN mDNS (`_kivio._tcp.local.`) advertiser and nearby device discovery
//! combining local Wi-Fi mDNS browsing with online Tailscale peers.
//!
//! Strictly broadcasts and exchanges public identity metadata only (environment ID,
//! display label, OS/machine hint, port, optional verified Tailscale HTTPS URL) —
//! never secrets, pairing codes, or session credentials.

use std::collections::{BTreeMap, HashMap};
use std::net::Ipv4Addr;
use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::environment::{
    collect_system_interfaces, is_private_or_tailnet_ipv4, is_tailnet_ipv4, is_tailscale_interface,
    is_virtual_interface_name, is_windows_virtual_host_adapter_mac, list_tailscale_online_peers,
    TailscalePeerInfo,
};
use super::lan_tls::canonicalize_tls_fingerprint;

pub const KIVIO_MDNS_SERVICE_TYPE: &str = "_kivio._tcp.local.";
pub const DEFAULT_DISCOVERY_TIMEOUT: Duration = Duration::from_millis(2500);
const TAILSCALE_PEER_PROBE_TIMEOUT: Duration = Duration::from_millis(900);
const MAX_TAILSCALE_PEERS_TO_PROBE: usize = 16;
const MAX_CONCURRENT_PEER_PROBES: usize = 8;
const DEFAULT_KIVIO_PORT: u16 = 3773;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredDevice {
    pub environment_id: String,
    pub label: String,
    /// `"lan"`, `"tailscale"`, or `"lan+tailscale"`.
    pub source: String,
    pub http_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternate_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_https_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Active LAN mDNS service registration bound to the Remote Web LAN listener lifetime.
pub struct LanMdnsAdvertiser {
    daemon: Option<ServiceDaemon>,
    fullname: String,
}

impl LanMdnsAdvertiser {
    pub fn start(
        environment_id: &str,
        label: &str,
        port: u16,
        os: &str,
        machine: Option<&str>,
        tailscale_https: Option<&str>,
        tls_endpoint: Option<(u16, &str)>,
    ) -> Result<Self, String> {
        if port == 0 {
            return Err("mDNS requires a non-zero listening port".to_owned());
        }
        let daemon = ServiceDaemon::new().map_err(|e| format!("start mDNS daemon: {e}"))?;
        let instance_name = build_mdns_instance_name(label, environment_id);
        let host_label = sanitize_dns_label(label, environment_id);
        let host_name = format!("{host_label}.local.");

        let mut props: Vec<(&str, String)> = vec![
            ("env_id", environment_id.to_owned()),
            ("label", truncate_utf8(label.trim(), 64)),
            ("os", os.to_owned()),
            ("version", crate::KIVIO_APP_VERSION.to_owned()),
        ];
        if let Some(m) = machine.map(str::trim).filter(|s| !s.is_empty()) {
            props.push(("machine", m.to_owned()));
        }
        if let Some(ts) = tailscale_https
            .map(str::trim)
            .filter(|s| s.starts_with("https://"))
        {
            props.push(("ts_https", ts.trim_end_matches('/').to_owned()));
        }
        if let Some((tls_port, tls_fp)) = tls_endpoint {
            if tls_port > 0 {
                if let Some(canonical_fp) = canonicalize_tls_fingerprint(tls_fp) {
                    props.push(("tls_port", tls_port.to_string()));
                    props.push(("tls_fp", canonical_fp));
                }
            }
        }

        let prop_refs: Vec<(&str, &str)> = props.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let concrete_ips = collect_advertisable_lan_ipv4s();
        let service_info = if !concrete_ips.is_empty() {
            let ip_csv = concrete_ips
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            ServiceInfo::new(
                KIVIO_MDNS_SERVICE_TYPE,
                &instance_name,
                &host_name,
                ip_csv.as_str(),
                port,
                prop_refs.as_slice(),
            )
            .map_err(|e| format!("build mDNS ServiceInfo: {e}"))?
        } else {
            ServiceInfo::new(
                KIVIO_MDNS_SERVICE_TYPE,
                &instance_name,
                &host_name,
                "",
                port,
                prop_refs.as_slice(),
            )
            .map_err(|e| format!("build mDNS ServiceInfo: {e}"))?
            .enable_addr_auto()
        };
        let fullname = service_info.get_fullname().to_owned();
        daemon
            .register(service_info)
            .map_err(|e| format!("register mDNS service: {e}"))?;

        Ok(Self {
            daemon: Some(daemon),
            fullname,
        })
    }

    pub fn stop(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            let _ = daemon.unregister(&self.fullname);
            let _ = daemon.shutdown();
        }
    }
}

impl Drop for LanMdnsAdvertiser {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

fn sanitize_dns_label(label: &str, environment_id: &str) -> String {
    let cleaned: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(28)
        .collect::<String>()
        .trim_matches('-')
        .to_ascii_lowercase();
    let short_id: String = environment_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        format!(
            "kivio-{}",
            if short_id.is_empty() {
                "host"
            } else {
                &short_id
            }
        )
    } else if short_id.is_empty() {
        cleaned
    } else {
        format!("{cleaned}-{short_id}")
    }
}

fn build_mdns_instance_name(label: &str, environment_id: &str) -> String {
    let short_id: String = environment_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(6)
        .collect();
    let base = truncate_utf8(label.trim(), 40);
    if base.is_empty() {
        format!("Kivio-{short_id}")
    } else if short_id.is_empty() {
        base
    } else {
        format!("{base} ({short_id})")
    }
}

fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_owned()
}

fn is_virtual_bridge_rfc1918(ip: Ipv4Addr) -> bool {
    matches!(ip.octets(), [172, 17..=31, _, _])
}

fn rfc1918_tier(ip: Ipv4Addr) -> u8 {
    match ip.octets() {
        [192, 168, _, _] => 0,
        [10, _, _, _] => 1,
        [172, 16, _, _] => 2,
        [172, 17..=31, _, _] => 3,
        _ if is_tailnet_ipv4(ip) => 4,
        _ => 5,
    }
}

fn same_slash24(a: Ipv4Addr, b: Ipv4Addr) -> bool {
    let ao = a.octets();
    let bo = b.octets();
    ao[0] == bo[0] && ao[1] == bo[1] && ao[2] == bo[2]
}

fn lan_ipv4_preference_key(ip: Ipv4Addr, local_lan_ipv4s: &[Ipv4Addr]) -> (u8, u8, Ipv4Addr) {
    let is_local_subnet = !is_tailnet_ipv4(ip)
        && local_lan_ipv4s
            .iter()
            .copied()
            .any(|local| !is_tailnet_ipv4(local) && same_slash24(ip, local));
    let tier = rfc1918_tier(ip);
    let group = if is_local_subnet {
        0
    } else if !is_tailnet_ipv4(ip) {
        1
    } else {
        2
    };
    (group, tier, ip)
}

/// Collects local non-loopback, non-virtual RFC1918 LAN IPv4 addresses sorted by preference,
/// excluding Hyper-V/WSL/Docker/VPN virtual adapters so mDNS advertisements and subnet matching
/// stay anchored to physical Wi-Fi/Ethernet adapters.
fn collect_advertisable_lan_ipv4s() -> Vec<Ipv4Addr> {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "windows",
        "linux" => "linux",
        other => other,
    };
    let interfaces = collect_system_interfaces();
    let mut ips: Vec<Ipv4Addr> = Vec::new();
    for (name, entries) in &interfaces {
        if is_tailscale_interface(name, entries) || is_virtual_interface_name(name, platform) {
            continue;
        }
        if platform == "darwin" && name.to_ascii_lowercase().starts_with("utun") {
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
            if let std::net::IpAddr::V4(v4) = entry.ip {
                if is_private_or_tailnet_ipv4(v4) && !is_tailnet_ipv4(v4) && !ips.contains(&v4) {
                    ips.push(v4);
                }
            }
        }
    }
    // If physical non-172.17..31 LAN IPs exist, exclude 172.17..31 virtual bridge ranges.
    if ips.iter().any(|ip| !is_virtual_bridge_rfc1918(*ip)) {
        ips.retain(|ip| !is_virtual_bridge_rfc1918(*ip));
    }
    ips.sort_by_key(|ip| lan_ipv4_preference_key(*ip, &[]));
    ips
}

fn pick_best_lan_ipv4_for_local(
    addrs: &[Ipv4Addr],
    local_lan_ipv4s: &[Ipv4Addr],
) -> Option<Ipv4Addr> {
    addrs
        .iter()
        .copied()
        .filter(|ip| is_private_or_tailnet_ipv4(*ip))
        .min_by_key(|ip| lan_ipv4_preference_key(*ip, local_lan_ipv4s))
}

#[cfg(test)]
fn pick_best_lan_ipv4(addrs: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    pick_best_lan_ipv4_for_local(addrs, &[])
}

async fn browse_mdns_lan(timeout: Duration) -> Vec<DiscoveredDevice> {
    let local_lan_ipv4s = collect_advertisable_lan_ipv4s();
    let Ok(daemon) = ServiceDaemon::new() else {
        return Vec::new();
    };
    let Ok(receiver) = daemon.browse(KIVIO_MDNS_SERVICE_TYPE) else {
        let _ = daemon.shutdown();
        return Vec::new();
    };

    let mut found: HashMap<String, DiscoveredDevice> = HashMap::new();
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, receiver.recv_async()).await {
            Ok(Ok(ServiceEvent::ServiceResolved(resolved))) => {
                let env_id = resolved
                    .get_property_val_str("env_id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let Some(environment_id) = env_id else {
                    continue;
                };
                let port = resolved.get_port();
                if port == 0 {
                    continue;
                }
                let mut ipv4s: Vec<Ipv4Addr> = resolved.get_addresses_v4().into_iter().collect();
                ipv4s.sort_by_key(|ip| lan_ipv4_preference_key(*ip, &local_lan_ipv4s));
                let Some(primary_ip) = pick_best_lan_ipv4_for_local(&ipv4s, &local_lan_ipv4s)
                else {
                    continue;
                };
                let tls_port = resolved
                    .get_property_val_str("tls_port")
                    .and_then(|raw| raw.trim().parse::<u16>().ok())
                    .filter(|&p| p > 0);
                let tls_fp = resolved
                    .get_property_val_str("tls_fp")
                    .and_then(canonicalize_tls_fingerprint);
                let (http_base_url, ws_base_url, tls_fingerprint, mut alternate_urls) =
                    if let (Some(tp), Some(fp)) = (tls_port, tls_fp) {
                        let primary_https = format!("https://{primary_ip}:{tp}");
                        let primary_wss = format!("wss://{primary_ip}:{tp}");
                        let mut alts: Vec<String> = ipv4s
                            .iter()
                            .filter(|ip| **ip != primary_ip && is_private_or_tailnet_ipv4(**ip))
                            .map(|ip| format!("https://{ip}:{tp}"))
                            .collect();
                        let plain_primary = format!("http://{primary_ip}:{port}");
                        if !alts.contains(&plain_primary) {
                            alts.push(plain_primary);
                        }
                        for ip in ipv4s
                            .into_iter()
                            .filter(|ip| *ip != primary_ip && is_private_or_tailnet_ipv4(*ip))
                        {
                            let plain = format!("http://{ip}:{port}");
                            if !alts.contains(&plain) {
                                alts.push(plain);
                            }
                        }
                        (primary_https, Some(primary_wss), Some(fp), alts)
                    } else {
                        let alts: Vec<String> = ipv4s
                            .into_iter()
                            .filter(|ip| *ip != primary_ip && is_private_or_tailnet_ipv4(*ip))
                            .map(|ip| format!("http://{ip}:{port}"))
                            .collect();
                        (
                            format!("http://{primary_ip}:{port}"),
                            Some(format!("ws://{primary_ip}:{port}")),
                            None,
                            alts,
                        )
                    };
                let tailscale_https_url = resolved
                    .get_property_val_str("ts_https")
                    .map(str::trim)
                    .filter(|s| s.starts_with("https://"))
                    .map(|s| s.trim_end_matches('/').to_owned());
                if let Some(ref ts) = tailscale_https_url {
                    if !alternate_urls.contains(ts) {
                        alternate_urls.push(ts.clone());
                    }
                }
                let label = resolved
                    .get_property_val_str("label")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| resolved.get_fullname().to_owned());
                let os = resolved
                    .get_property_val_str("os")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let machine = resolved
                    .get_property_val_str("machine")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let version = resolved
                    .get_property_val_str("version")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);

                found.insert(
                    environment_id.clone(),
                    DiscoveredDevice {
                        environment_id,
                        label,
                        source: "lan".to_owned(),
                        http_base_url,
                        ws_base_url,
                        tls_fingerprint,
                        alternate_urls,
                        tailscale_https_url,
                        os,
                        machine,
                        version,
                    },
                );
            }
            Ok(Ok(_)) => continue,
            Ok(Err(_)) | Err(_) => break,
        }
    }

    let _ = daemon.stop_browse(KIVIO_MDNS_SERVICE_TYPE);
    let _ = daemon.shutdown();
    found.into_values().collect()
}

async fn probe_descriptor(
    client: &reqwest::Client,
    base_url: &str,
) -> Option<(
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
)> {
    let trimmed = base_url.trim_end_matches('/');
    let resp = client
        .get(format!("{trimmed}/api/v1/descriptor"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let env_id = body
        .get("environmentId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let label = body
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&env_id)
        .to_owned();
    let platform = body.get("platform");
    let os = platform
        .and_then(|p| p.get("os"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let machine = platform
        .and_then(|p| p.get("machine"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let version = body
        .get("serverVersion")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((env_id, label, os, machine, version))
}

async fn probe_single_tailscale_peer(
    client: reqwest::Client,
    peer: TailscalePeerInfo,
) -> Option<DiscoveredDevice> {
    // 1. Prefer Tailscale Serve HTTPS (`https://<dns_name>`) when configured on the peer.
    if let Some(ref dns) = peer.dns_name {
        let https_url = format!("https://{dns}");
        if let Some((environment_id, label, os, machine, version)) =
            probe_descriptor(&client, &https_url).await
        {
            let mut alternate_urls = Vec::new();
            if let Some(ipv4) = peer
                .tailscale_ips
                .iter()
                .find(|ip| ip.parse::<Ipv4Addr>().is_ok())
            {
                alternate_urls.push(format!("http://{ipv4}:{DEFAULT_KIVIO_PORT}"));
            }
            return Some(DiscoveredDevice {
                environment_id,
                label,
                source: "tailscale".to_owned(),
                http_base_url: https_url.clone(),
                ws_base_url: Some(https_url.replacen("https://", "wss://", 1)),
                tls_fingerprint: None,
                alternate_urls,
                tailscale_https_url: Some(https_url),
                os: os.or(peer.os),
                machine,
                version,
            });
        }
    }

    // 2. Fallback: probe peer's Tailscale IPv4 on default Kivio port (`http://100.x.y.z:3773`).
    let ipv4 = peer
        .tailscale_ips
        .iter()
        .find(|ip| ip.parse::<Ipv4Addr>().is_ok())?;
    let http_url = format!("http://{ipv4}:{DEFAULT_KIVIO_PORT}");
    let (environment_id, label, os, machine, version) =
        probe_descriptor(&client, &http_url).await?;
    Some(DiscoveredDevice {
        environment_id,
        label,
        source: "tailscale".to_owned(),
        http_base_url: http_url.clone(),
        ws_base_url: Some(http_url.replacen("http://", "ws://", 1)),
        tls_fingerprint: None,
        alternate_urls: Vec::new(),
        tailscale_https_url: None,
        os: os.or(peer.os),
        machine,
        version,
    })
}

async fn discover_tailscale_peers() -> Vec<DiscoveredDevice> {
    let peers: Vec<TailscalePeerInfo> = list_tailscale_online_peers()
        .await
        .into_iter()
        .take(MAX_TAILSCALE_PEERS_TO_PROBE)
        .collect();
    if peers.is_empty() {
        return Vec::new();
    }
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(TAILSCALE_PEER_PROBE_TIMEOUT)
        .build()
    else {
        return Vec::new();
    };

    let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_PEER_PROBES));
    let mut handles = Vec::with_capacity(peers.len());
    for peer in peers {
        let sem = std::sync::Arc::clone(&semaphore);
        let client = client.clone();
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = sem.acquire().await else {
                return None;
            };
            probe_single_tailscale_peer(client, peer).await
        }));
    }

    let mut out = Vec::new();
    for handle in handles {
        if let Ok(Some(dev)) = handle.await {
            out.push(dev);
        }
    }
    out
}

/// Merges LAN mDNS results and online Tailscale peer probes by `environment_id`,
/// excluding `local_env_id`, promoting verified Tailscale HTTPS when available,
/// and sorting deterministically (`lan+tailscale` -> `lan` -> `tailscale`).
pub fn merge_discovered_devices(
    local_env_id: Option<&str>,
    lan_items: Vec<DiscoveredDevice>,
    ts_items: Vec<DiscoveredDevice>,
) -> Vec<DiscoveredDevice> {
    let mut by_id: BTreeMap<String, DiscoveredDevice> = BTreeMap::new();

    for mut item in lan_items {
        if local_env_id.is_some_and(|local| local == item.environment_id) {
            continue;
        }
        // If LAN mDNS itself advertised a verified Tailscale HTTPS URL, keep it available.
        if let Some(ref ts_https) = item.tailscale_https_url {
            if !item.alternate_urls.contains(ts_https) && item.http_base_url != *ts_https {
                item.alternate_urls.push(ts_https.clone());
            }
        }
        by_id.insert(item.environment_id.clone(), item);
    }

    for ts in ts_items {
        if local_env_id.is_some_and(|local| local == ts.environment_id) {
            continue;
        }
        if let Some(existing) = by_id.get_mut(&ts.environment_id) {
            existing.source = "lan+tailscale".to_owned();
            if existing.tailscale_https_url.is_none() {
                existing.tailscale_https_url = ts.tailscale_https_url.clone();
            }
            if existing.os.is_none() {
                existing.os = ts.os;
            }
            if existing.machine.is_none() {
                existing.machine = ts.machine;
            }
            if existing.version.is_none() {
                existing.version = ts.version;
            }
            // Prefer verified Tailscale HTTPS as primary URL if available, keeping LAN URL as alternate.
            if let Some(ref ts_https) = existing.tailscale_https_url {
                if existing.http_base_url != *ts_https {
                    let prev_primary =
                        std::mem::replace(&mut existing.http_base_url, ts_https.clone());
                    existing.ws_base_url = Some(ts_https.replacen("https://", "wss://", 1));
                    existing.tls_fingerprint = None;
                    if !existing.alternate_urls.contains(&prev_primary) {
                        existing.alternate_urls.insert(0, prev_primary);
                    }
                    existing.alternate_urls.retain(|u| u != ts_https);
                }
            }
            for candidate in std::iter::once(ts.http_base_url).chain(ts.alternate_urls) {
                if candidate != existing.http_base_url
                    && !existing.alternate_urls.contains(&candidate)
                {
                    existing.alternate_urls.push(candidate);
                }
            }
        } else {
            by_id.insert(ts.environment_id.clone(), ts);
        }
    }

    let mut list: Vec<DiscoveredDevice> = by_id.into_values().collect();
    list.sort_by(|a, b| {
        let rank = |s: &str| match s {
            "lan+tailscale" => 0,
            "lan" => 1,
            "tailscale" => 2,
            _ => 3,
        };
        rank(&a.source)
            .cmp(&rank(&b.source))
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
            .then_with(|| a.environment_id.cmp(&b.environment_id))
    });
    list
}

/// Discovers nearby LAN mDNS Kivio hosts and online Tailscale Kivio peers in parallel.
pub async fn discover_nearby_devices(
    local_env_id: Option<&str>,
    scan_timeout: Duration,
) -> Vec<DiscoveredDevice> {
    let (lan_items, ts_items) =
        tokio::join!(browse_mdns_lan(scan_timeout), discover_tailscale_peers());
    merge_discovered_devices(local_env_id, lan_items, ts_items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_discovered_devices_excludes_self_combines_sources_and_promotes_tailscale_https() {
        let lan = vec![
            DiscoveredDevice {
                environment_id: "env-self".into(),
                label: "This Mac".into(),
                source: "lan".into(),
                http_base_url: "http://192.168.1.10:3773".into(),
                ws_base_url: None,
                tls_fingerprint: None,
                alternate_urls: vec![],
                tailscale_https_url: None,
                os: Some("darwin".into()),
                machine: Some("laptop".into()),
                version: Some("4.0.8".into()),
            },
            DiscoveredDevice {
                environment_id: "env-zhy".into(),
                label: "ZHY".into(),
                source: "lan".into(),
                http_base_url: "http://192.168.1.25:3773".into(),
                ws_base_url: None,
                tls_fingerprint: None,
                alternate_urls: vec![],
                tailscale_https_url: None,
                os: Some("windows".into()),
                machine: Some("desktop".into()),
                version: Some("4.0.8".into()),
            },
            DiscoveredDevice {
                environment_id: "env-lan-only".into(),
                label: "Office Mini".into(),
                source: "lan".into(),
                http_base_url: "http://192.168.1.30:3773".into(),
                ws_base_url: None,
                tls_fingerprint: None,
                alternate_urls: vec![],
                tailscale_https_url: None,
                os: Some("darwin".into()),
                machine: Some("desktop".into()),
                version: Some("4.0.8".into()),
            },
        ];
        let ts = vec![
            DiscoveredDevice {
                environment_id: "env-zhy".into(),
                label: "ZHY".into(),
                source: "tailscale".into(),
                http_base_url: "https://zhy.tail1234.ts.net".into(),
                ws_base_url: None,
                tls_fingerprint: None,
                alternate_urls: vec!["http://100.64.0.20:3773".into()],
                tailscale_https_url: Some("https://zhy.tail1234.ts.net".into()),
                os: Some("windows".into()),
                machine: Some("desktop".into()),
                version: Some("4.0.8".into()),
            },
            DiscoveredDevice {
                environment_id: "env-remote-ts".into(),
                label: "Home PC".into(),
                source: "tailscale".into(),
                http_base_url: "http://100.64.0.99:3773".into(),
                ws_base_url: None,
                tls_fingerprint: None,
                alternate_urls: vec![],
                tailscale_https_url: None,
                os: Some("linux".into()),
                machine: Some("server".into()),
                version: Some("4.0.8".into()),
            },
        ];

        let merged = merge_discovered_devices(Some("env-self"), lan, ts);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].environment_id, "env-zhy");
        assert_eq!(merged[0].source, "lan+tailscale");
        assert_eq!(merged[0].http_base_url, "https://zhy.tail1234.ts.net");
        assert_eq!(
            merged[0].tailscale_https_url.as_deref(),
            Some("https://zhy.tail1234.ts.net")
        );
        assert!(merged[0]
            .alternate_urls
            .contains(&"http://192.168.1.25:3773".to_owned()));
        assert!(merged[0]
            .alternate_urls
            .contains(&"http://100.64.0.20:3773".to_owned()));
        assert_eq!(merged[1].environment_id, "env-lan-only");
        assert_eq!(merged[1].source, "lan");
        assert_eq!(merged[2].environment_id, "env-remote-ts");
        assert_eq!(merged[2].source, "tailscale");
    }

    #[test]
    fn dns_and_instance_names_handle_unicode_and_special_chars() {
        let host = sanitize_dns_label("王的 MacBook Pro!", "env_abcdef123456");
        assert!(host
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
        assert!(host.contains("macbookpro"));
        let inst = build_mdns_instance_name("我的主力电脑", "env_123456");
        assert!(inst.contains("我的主力电脑"));
        assert!(inst.contains("env123"));
    }

    #[test]
    fn pick_best_lan_ipv4_prefers_rfc1918_over_tailnet_cgnat() {
        let chosen = pick_best_lan_ipv4(&[
            Ipv4Addr::new(100, 64, 1, 5),
            Ipv4Addr::new(192, 168, 1, 42),
            Ipv4Addr::LOCALHOST,
        ]);
        assert_eq!(chosen, Some(Ipv4Addr::new(192, 168, 1, 42)));
    }

    #[test]
    fn pick_best_lan_ipv4_prefers_same_subnet_and_192_168_over_vpn_and_virtual_bridges() {
        // Without local subnet hint: 192.168.x.x beats 10.x VPN and 172.27.x WSL/Docker.
        let chosen = pick_best_lan_ipv4(&[
            Ipv4Addr::new(10, 0, 0, 8),
            Ipv4Addr::new(172, 27, 16, 1),
            Ipv4Addr::new(192, 168, 1, 42),
            Ipv4Addr::new(100, 64, 1, 5),
        ]);
        assert_eq!(chosen, Some(Ipv4Addr::new(192, 168, 1, 42)));

        // Without 192.168: 10.x beats 172.16.x which beats 172.17..31 virtual bridge.
        let no_192 = pick_best_lan_ipv4(&[
            Ipv4Addr::new(172, 20, 10, 1),
            Ipv4Addr::new(172, 16, 5, 2),
            Ipv4Addr::new(10, 10, 0, 9),
        ]);
        assert_eq!(no_192, Some(Ipv4Addr::new(10, 10, 0, 9)));

        // With a local physical interface on 10.88.1.0/24: matching /24 beats unrelated 192.168!
        let same_subnet = pick_best_lan_ipv4_for_local(
            &[
                Ipv4Addr::new(192, 168, 1, 42),
                Ipv4Addr::new(10, 88, 1, 25),
                Ipv4Addr::new(172, 27, 16, 1),
            ],
            &[Ipv4Addr::new(10, 88, 1, 10)],
        );
        assert_eq!(same_subnet, Some(Ipv4Addr::new(10, 88, 1, 25)));
    }
}
