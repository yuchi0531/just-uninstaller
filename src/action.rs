//! Actions: run uninstallers, reveal folders, remove registry leftovers.
//!
//! Implemented by the action agent. Public contract is fixed.

use crate::model::{AppEntry, Hive};
use std::path::Path;
use std::process::Command;
use winreg::enums::{KEY_ALL_ACCESS, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
use winreg::reg_key::{HKCU, HKLM};

/// Strip one matching pair of surrounding quotes, leaving `"C:\a b\x.exe" /S` intact.
fn strip_outer_quotes(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"' {
        s[1..s.len() - 1].trim()
    } else {
        s
    }
}

/// Refuse directories we must never recursively delete: the OS tree, drive
/// roots, shared component trees, and user-profile shell folders. Errs on the
/// side of refusing — a missed leftover is acceptable, deleting the wrong thing
/// is not.
pub fn is_protected(path: &Path) -> bool {
    // If we cannot even read the path, do not delete it.
    let Some(raw) = path.to_str() else {
        return true;
    };
    let norm = raw.replace('/', "\\");
    let norm = norm.trim_end_matches('\\');
    if norm.is_empty() || norm.len() <= 2 {
        return true;
    }

    let mut parts = norm.split('\\').filter(|p| !p.is_empty());
    let Some(_drive) = parts.next() else {
        return true;
    };
    let rest: Vec<String> = parts.map(str::to_lowercase).collect();
    if rest.is_empty() {
        return true;
    }
    // Never anything at the top level of a drive (`C:\Windows`, `C:\ProgramData`,
    // `C:\Users`, `D:\SteamLibrary`, ...).
    if rest.len() == 1 {
        return true;
    }
    // The OS tree is entirely off limits, at any depth (`C:\Windows\system32`).
    const NEVER_TOP: [&str; 5] = [
        "windows",
        "system32",
        "syswow64",
        "$recycle.bin",
        "system volume information",
    ];
    if NEVER_TOP.contains(&rest[0].as_str()) {
        return true;
    }
    // Shared component trees are owned by many programs, not one.
    if rest.iter().any(|p| p == "common files") {
        return true;
    }
    // Shared game-library roots: `...\steamapps\common` holds every game.
    if rest.last().is_some_and(|p| p == "common") && rest.iter().any(|p| p == "steamapps") {
        return true;
    }
    // A vendor-wide directory directly under `Program Files` must never be
    // removed on behalf of one product. Deleting inside a shared vendor tree is
    // refused at any depth (`Program Files (x86)\Microsoft\Edge\Application`,
    // `Program Files\AMD\CIM\BIN64`), because those trees hold several
    // components. A product folder at the top level (`\7-Zip`, `\VideoLAN\VLC`)
    // is still allowed.
    if matches!(rest[0].as_str(), "program files" | "program files (x86)")
        && rest.len() >= 2
    {
        const SHARED: [&str; 12] = [
            "amd",
            "intel",
            "nvidia",
            "microsoft",
            "microsoft office",
            "windowsapps",
            "common files",
            "apple",
            "google",
            "mozilla",
            "windows defender",
            "reference assemblies",
        ];
        const VENDOR_PREFIXES: [&str; 8] = [
            "microsoft",
            "mozilla",
            "apple",
            "google",
            "intel",
            "nvidia",
            "adobe",
            "common files",
        ];
        if SHARED.contains(&rest[1].as_str())
            || VENDOR_PREFIXES.iter().any(|v| rest[1].starts_with(v))
        {
            return true;
        }
    }

    // Inside a user profile: block the profile root and the shell folders
    // themselves (`...\Users\bob`, `...\AppData\Roaming`, `...\Temp`, ...).
    // Programs legitimately live one level deeper, e.g. `...\Roaming\Vendor\App`.
    if rest[0] == "users" || rest[0] == "user" {
        if rest.len() <= 2 {
            return true;
        }
        let tail = rest[2..].join("\\");
        const SHELL: [&str; 12] = [
            "appdata",
            "appdata\\roaming",
            "appdata\\local",
            "appdata\\locallow",
            "appdata\\local\\temp",
            "documents",
            "desktop",
            "downloads",
            "pictures",
            "music",
            "videos",
            "onedrive",
        ];
        if SHELL.contains(&tail.as_str()) {
            return true;
        }
    }
    false
}

/// How an uninstall command should be launched.
#[derive(Clone, Debug)]
pub enum Launch {
    /// `UninstallString`-style command, requires a visible console/wizard.
    Interactive(String),
    /// `QuietUninstallString`.
    Quiet(String),
}

/// Launch an uninstaller. Uses `cmd /C` so both `"C:\a b\uninst.exe" /S` and
/// `MsiExec.exe /X{GUID}` forms work. Returns immediately (process runs detached).
pub fn run_uninstall(entry: &AppEntry, launch: Launch) -> Result<(), String> {
    let _ = entry;
    let raw = match launch {
        Launch::Interactive(s) => s,
        Launch::Quiet(s) => s,
    };
    let command = strip_outer_quotes(raw.trim());
    if command.is_empty() {
        return Err("アンインストールコマンドが空です".to_string());
    }

    Command::new("cmd.exe")
        .args(["/C", command])
        .spawn()
        .map(|_child| ())
        .map_err(|e| e.to_string())
}

/// Open the program's folder in Explorer. Errors if no directory is known.
pub fn open_location(entry: &AppEntry) -> Result<(), String> {
    let dir = entry
        .directory()
        .ok_or_else(|| "インストール先フォルダーが不明です".to_string())?;

    // explorer.exe reports nonzero exit codes even on success, so only spawn.
    Command::new("explorer.exe")
        .arg(dir)
        .spawn()
        .map(|_child| ())
        .map_err(|e| e.to_string())
}

/// Delete a registry key tree by hive + full path relative to the hive root.
pub fn delete_registry_key(hive: Hive, key_path: &str) -> Result<(), String> {
    let key_path = key_path.trim().trim_matches('\\');
    let (parent, child) = match key_path.rsplit_once('\\') {
        Some((parent, child)) if !child.is_empty() => (parent, child),
        _ => return Err(format!("レジストリキーのパスが不正です: {key_path}")),
    };

    let (base, view) = match hive {
        Hive::Hklm64 => (HKLM, KEY_WOW64_64KEY),
        Hive::Hklm32 => (HKLM, KEY_WOW64_32KEY),
        Hive::Hkcu => (HKCU, 0),
    };

    base.open_subkey_with_flags(parent, KEY_ALL_ACCESS | view)
        .map_err(|e| e.to_string())?
        .delete_subkey_all(child)
        .map_err(|e| e.to_string())
}

/// Delete a registry key. Returns a short status line.
pub fn remove_registry_key(entry: &AppEntry) -> Result<String, String> {
    delete_registry_key(entry.hive, &entry.key_path)?;
    Ok(format!("registry key removed: {}", entry.key_path.trim()))
}

/// Remove a directory tree recursively. Returns bytes freed and a status line.
pub fn remove_directory(path: &str) -> Result<u64, String> {
    let trimmed = path.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("削除するフォルダーが指定されていません".to_string());
    }
    if is_protected(Path::new(trimmed)) {
        return Err(format!("システム領域のため削除を拒否しました: {trimmed}"));
    }

    let freed = crate::scan::dir_size(Path::new(trimmed));
    std::fs::remove_dir_all(trimmed).map_err(|e| e.to_string())?;
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::is_protected;
    use std::path::Path;

    #[test]
    fn blocks_system_roots() {
        for p in [
            r"C:\",
            r"C:\Windows",
            r"C:\Program Files",
            r"C:\Users\bob",
            r"C:\Users\bob\AppData",
            r"C:\Users\bob\AppData\Roaming",
            r"C:\Users\bob\AppData\Local",
            r"C:\Users\bob\Downloads",
        ] {
            assert!(is_protected(Path::new(p)), "{p} should be protected");
        }
    }

    /// Every case here was found by auditing the real installed-program list.
    /// Deleting any of them would damage unrelated software or the OS.
    #[test]
    fn blocks_dangerous_trees_found_in_audit() {
        for p in [
            // Intel network drivers report `C:\Windows\system32` as InstallLocation.
            r"C:\Windows\system32",
            r"C:\Windows\System32\drivers",
            r"C:\Windows\SysWOW64",
            // Apple Mobile Device Support lives in a shared component tree.
            r"C:\Program Files\Common Files\Apple\Mobile Device Support",
            r"C:\Program Files (x86)\Common Files\Apple",
            // Two Office entries both report the whole Office tree.
            r"C:\Program Files\Microsoft Office",
            r"C:\Program Files\Microsoft SQL Server",
            r"C:\Program Files (x86)\Mozilla Maintenance Service",
            r"C:\Program Files (x86)\Microsoft\Edge\Application",
            // Drive-root children are never a single product.
            r"C:\ProgramData",
            r"C:\Users",
            // A shared game library root holds every installed game.
            r"D:\SteamLibrary\steamapps\common",
        ] {
            assert!(is_protected(Path::new(p)), "{p} should be protected");
        }
    }

    #[test]
    fn allows_real_product_folders() {
        for p in [
            r"C:\Program Files\7-Zip",
            r"C:\Program Files\Git",
            r"C:\Program Files\Ablaze Floorp",
            r"C:\Program Files (x86)\ASIO4ALL v2",
            r"C:\Program Files\VideoLAN\VLC",
            r"C:\Users\bob\AppData\Local\Programs\LocalSend",
            r"D:\SteamLibrary\steamapps\common\MalodyV",
        ] {
            assert!(!is_protected(Path::new(p)), "{p} should be allowed");
        }
    }

    #[test]
    fn allows_program_folders() {
        for p in [
            r"C:\Program Files\Foo",
            r"C:\Users\bob\AppData\Local\App",
            r"C:\Users\bob\AppData\Roaming\Vendor\App",
            r"C:\Users\bob\AppData\Local\Temp\x",
            r"D:\Tools\thing",
        ] {
            assert!(!is_protected(Path::new(p)), "{p} should be allowed");
        }
    }
}
