//! Report only a form factor. Host names, connection routes and uptime are not hardware.
pub(super) fn machine_kind() -> Option<String> {
    static KIND: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    KIND.get_or_init(detect).map(str::to_owned)
}

#[cfg(any(target_os = "macos", test))]
fn apple_kind(name: &str) -> Option<&'static str> {
    let model = name.trim().replace(' ', "").to_ascii_lowercase();
    if model.starts_with("macbook") {
        Some("laptop")
    } else if model.starts_with("macmini") {
        Some("mac-mini")
    } else if model.starts_with("macstudio") {
        Some("mac-studio")
    } else if model.starts_with("imac") || model.starts_with("macpro") {
        Some("desktop")
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn detect() -> Option<&'static str> {
    use std::process::Command;
    // Apple silicon's hw.model (e.g. Mac16,12) no longer identifies the product family.
    if let Ok(output) = Command::new("/usr/sbin/ioreg")
        .args(["-rd1", "-n", "product"])
        .output()
    {
        let data = String::from_utf8_lossy(&output.stdout);
        if let Some(kind) = data.lines().find_map(|line| {
            let (_, value) = line.split_once("\"product-name\"")?;
            apple_kind(value.split('"').nth(1)?)
        }) {
            return Some(kind);
        }
    }
    let output = Command::new("/usr/sbin/sysctl")
        .args(["-n", "hw.model"])
        .output()
        .ok()?;
    apple_kind(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(any(target_os = "linux", test))]
fn chassis_kind(code: u8) -> Option<&'static str> {
    // SMBIOS System Enclosure (type 3).
    match code {
        8..=10 | 14 | 31 | 32 => Some("laptop"),
        3..=7 | 13 | 15 | 16 | 35 | 36 => Some("desktop"),
        17..=24 | 28 | 29 => Some("server"),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn detect() -> Option<&'static str> {
    let value = std::fs::read_to_string("/sys/class/dmi/id/chassis_type").ok()?;
    chassis_kind(value.trim().parse().ok()?)
}

#[cfg(target_os = "windows")]
fn detect() -> Option<&'static str> {
    use windows::Win32::System::Power as power;
    // SAFETY: this read-only OS query takes no arguments or pointers.
    match unsafe { power::PowerDeterminePlatformRole() } {
        power::PlatformRoleMobile => Some("laptop"),
        power::PlatformRoleDesktop | power::PlatformRoleWorkstation => Some("desktop"),
        power::PlatformRoleEnterpriseServer
        | power::PlatformRolePerformanceServer
        | power::PlatformRoleSOHOServer => Some("server"),
        _ => None,
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn detect() -> Option<&'static str> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_desktops_and_laptops_without_guessing_opaque_models() {
        assert_eq!(
            apple_kind("MacBook Air (13-inch, M4, 2025)"),
            Some("laptop")
        );
        assert_eq!(apple_kind("MacBookPro16,1"), Some("laptop"));
        assert_eq!(apple_kind("Mac mini"), Some("mac-mini"));
        assert_eq!(apple_kind("Mac Studio"), Some("mac-studio"));
        assert_eq!(apple_kind("iMac19,1"), Some("desktop"));
        assert_eq!(apple_kind("Mac16,12"), None);
        assert_eq!(chassis_kind(10), Some("laptop"));
        assert_eq!(chassis_kind(3), Some("desktop"));
        assert_eq!(chassis_kind(23), Some("server"));
        assert_eq!(chassis_kind(2), None);
    }
}
