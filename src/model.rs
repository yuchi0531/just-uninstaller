//! Shared data contract. Do not change without updating scan/action/ui together.

/// Which registry view an entry came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hive {
    /// HKLM, 64-bit view.
    Hklm64,
    /// HKLM, 32-bit view (WOW6432Node).
    Hklm32,
    /// HKCU, per-user install.
    Hkcu,
}

impl Hive {
    pub fn label(self) -> &'static str {
        match self {
            Hive::Hklm64 => "64-bit",
            Hive::Hklm32 => "32-bit",
            Hive::Hkcu => "User",
        }
    }
}

/// One installed program, as listed by Windows' "Programs and Features".
#[derive(Clone, Debug)]
pub struct AppEntry {
    pub name: String,
    pub version: String,
    pub publisher: String,
    /// `DisplayIcon`-independent install path (`InstallLocation`), may be empty.
    pub install_location: String,
    /// Command line from `UninstallString`, may be empty.
    pub uninstall_string: String,
    /// Command line from `QuietUninstallString`, may be empty.
    pub quiet_uninstall: String,
    /// Raw `InstallDate` value (`YYYYMMDD` or empty).
    pub install_date: String,
    /// `EstimatedSize` in KiB as stored by the installer, converted to bytes.
    pub size_bytes: Option<u64>,
    /// Key path relative to the hive root, e.g.
    /// `SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{GUID}`.
    pub key_path: String,
    pub hive: Hive,
}

impl AppEntry {
    /// Best-known directory for this program, if any. Used for the size scan,
    /// "open location", and leftover cleanup.
    pub fn directory(&self) -> Option<&str> {
        let loc = self.install_location.trim().trim_matches('"');
        if !loc.is_empty() && std::path::Path::new(loc).is_dir() {
            return Some(loc);
        }
        None
    }

    pub fn has_uninstaller(&self) -> bool {
        !self.uninstall_string.trim().is_empty()
    }

    /// `YYYYMMDD` -> `YYYY-MM-DD`.
    pub fn install_date_display(&self) -> String {
        let d = self.install_date.trim();
        if d.len() == 8 && d.chars().all(|c| c.is_ascii_digit()) {
            format!("{}-{}-{}", &d[0..4], &d[4..6], &d[6..8])
        } else {
            d.to_string()
        }
    }
}

/// Human-readable byte count for table cells.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}
