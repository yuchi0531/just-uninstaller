//! Registry scan: produce the installed-programs list.
//!
//! Implemented by the scan agent. Public contract is fixed; do not change
//! `scan()` or `dir_size()` signatures without coordinating.

use crate::model::{AppEntry, Hive};
use std::path::Path;
use winreg::enums::*;
use winreg::{HKCU, HKLM, RegKey};

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

/// Enumerate every installed program from the three standard registry views,
/// sorted by name (case-insensitive). Never panics: unreadable keys are skipped.
pub fn scan() -> Vec<AppEntry> {
    let mut entries = Vec::new();
    collect(HKLM, KEY_READ | KEY_WOW64_64KEY, Hive::Hklm64, &mut entries);
    collect(HKLM, KEY_READ | KEY_WOW64_32KEY, Hive::Hklm32, &mut entries);
    collect(HKCU, KEY_READ, Hive::Hkcu, &mut entries);

    entries.sort_by_key(|e| e.name.to_lowercase());
    let mut seen = std::collections::HashSet::new();
    entries.retain(|e| seen.insert((e.name.clone(), e.version.clone(), e.hive.label())));
    entries
}

/// Total size of `path` in bytes, recursive, ignoring unreadable entries.
pub fn dir_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    let kind = meta.file_type();
    if kind.is_symlink() {
        return 0;
    }
    if kind.is_file() {
        return meta.len();
    }
    if !kind.is_dir() {
        return 0;
    }
    let Ok(read_dir) = std::fs::read_dir(path) else {
        return 0;
    };
    read_dir
        .flatten()
        .fold(0u64, |acc, e| acc.saturating_add(dir_size(&e.path())))
}

/// `flags` is a `REG_SAM_FLAGS` (`KEY_READ` combined with a `KEY_WOW64_*` view bit).
fn collect(root: &RegKey, flags: u32, hive: Hive, out: &mut Vec<AppEntry>) {
    let Ok(key) = root.open_subkey_with_flags(UNINSTALL, flags) else {
        return;
    };
    for name in key.enum_keys().flatten() {
        let Ok(sub) = key.open_subkey_with_flags(&name, flags) else {
            continue;
        };
        if let Some(entry) = read_entry(&sub, hive, format!("{UNINSTALL}\\{name}")) {
            out.push(entry);
        }
    }
}

fn read_entry(key: &RegKey, hive: Hive, key_path: String) -> Option<AppEntry> {
    let name = read_string(key, "DisplayName").trim().to_string();
    if name.is_empty() {
        return None;
    }
    if key.get_value::<u32, _>("SystemComponent").unwrap_or(0) == 1 {
        return None;
    }
    if !read_string(key, "ParentKeyName").trim().is_empty() {
        return None;
    }

    let size_bytes = key
        .get_value::<u32, _>("EstimatedSize")
        .ok()
        .map(|kib| (kib as u64) * 1024);

    Some(AppEntry {
        name,
        version: read_string(key, "DisplayVersion").trim().to_string(),
        publisher: read_string(key, "Publisher").trim().to_string(),
        install_location: read_string(key, "InstallLocation").trim().to_string(),
        uninstall_string: read_string(key, "UninstallString").trim().to_string(),
        quiet_uninstall: read_string(key, "QuietUninstallString").trim().to_string(),
        install_date: read_string(key, "InstallDate").trim().to_string(),
        size_bytes,
        key_path,
        hive,
    })
}

/// Read a string value, expanding `%VARS%` when it was stored as `REG_EXPAND_SZ`.
fn read_string(key: &RegKey, name: &str) -> String {
    let Ok(value) = key.get_value::<String, _>(name) else {
        return String::new();
    };
    let expandable = matches!(
        key.get_raw_value(name).map(|v| v.vtype),
        Ok(REG_EXPAND_SZ) | Ok(REG_MULTI_SZ)
    );
    let value = value.trim_end_matches('\0');
    if expandable {
        expand_vars(value)
    } else {
        value.to_string()
    }
}

fn expand_vars(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(j) = after.find('%') else {
            out.push('%');
            out.push_str(after);
            return out;
        };
        let var = &after[..j];
        match std::env::var(var) {
            Ok(value) => out.push_str(&value),
            Err(_) => {
                out.push('%');
                out.push_str(var);
                out.push('%');
            }
        }
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    out
}

/// Registry roots and the value names this module reads. Reference only.
#[allow(dead_code)]
const VALUE_NAMES: [&str; 8] = [
    "DisplayName",
    "DisplayVersion",
    "Publisher",
    "InstallLocation",
    "UninstallString",
    "QuietUninstallString",
    "InstallDate",
    "EstimatedSize",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_returns_entries() {
        let entries = scan();
        println!("scan() found {} entries", entries.len());
        for e in entries.iter().take(5) {
            println!("  [{}] {} {}", e.hive.label(), e.name, e.version);
        }
        assert!(!entries.is_empty(), "expected at least one installed program");
    }

    #[test]
    fn dir_size_of_missing_path_is_zero() {
        assert_eq!(dir_size(Path::new(r"Z:\definitely\not\here")), 0);
    }
}
