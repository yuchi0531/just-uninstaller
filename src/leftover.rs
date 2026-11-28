//! Leftover discovery + deletion ("force removal"), Geek Uninstaller style.
//!
//! Contract is fixed; implemented by the leftover agent.
//!
//! Everything here is strictly bounded: no full-disk search, no recursion
//! deeper than two registry levels below a fixed root, and hard caps on the
//! number of candidates. Any failure yields an empty list — never a panic.

use crate::model::{AppEntry, Hive};
use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use winreg::enums::{KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
use winreg::{HKCU, HKLM};

/// Never flash a console window for `sc.exe`.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Hard cap on registry candidates.
const REG_CAP: usize = 40;
/// Hard cap on service candidates.
const SERVICE_CAP: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Registry,
    Folder,
    Service,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Registry => "レジストリ",
            Kind::Folder => "フォルダー",
            Kind::Service => "サービス",
        }
    }
}

/// One removable trace of a program.
#[derive(Clone, Debug)]
pub struct Leftover {
    pub kind: Kind,
    /// Short text shown in the list (e.g. the folder name or key name).
    pub label: String,
    /// Registry key path, filesystem path, or service name, depending on `kind`.
    pub target: String,
    /// Hive for registry items; `None` for folders and services.
    pub hive: Option<Hive>,
    /// Directory size in bytes for folders, otherwise `None`.
    pub size: Option<u64>,
}

// ---------------------------------------------------------------------------
// Normalization
// ---------------------------------------------------------------------------

/// Arch markers that may trail a display name and carry no identity.
fn is_arch_marker(s: &str) -> bool {
    matches!(
        s,
        "x64" | "x86" | "64-bit" | "32-bit" | "64bit" | "32bit" | "win64" | "win32"
    )
}

/// A trailing token that is just a version ("v1.2.3", "1.2.3", "2024", "8.6.1").
fn is_version_token(tok: &str) -> bool {
    if tok.is_empty() {
        return false;
    }
    let core = tok
        .strip_prefix('v')
        .or_else(|| tok.strip_prefix('V'))
        .unwrap_or(tok);
    let mut chars = core.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_digit() && chars.all(|c| c.is_ascii_digit() || c == '.' || c == '_')
}

/// Reduce a display name to matchable lowercase forms.
///
/// Strips a trailing `(x64)`/`(x86)`/`(64-bit)`/`(32-bit)` group and up to a few
/// trailing version tokens (`v1.2`, `2024`), trims surrounding punctuation,
/// collapses whitespace and lowercases. Returns `(spaced, compact)` where
/// `compact` is the same string with all whitespace removed.
fn normalize(name: &str) -> (String, String) {
    let mut s = name.trim().to_string();

    for _ in 0..3 {
        // Trailing punctuation never carries identity, so drop it first.
        s = s
            .trim_end_matches(|c: char| c.is_whitespace() || ".-_:!,;".contains(c))
            .to_string();
        let t = s.clone();
        if t.is_empty() {
            return (String::new(), String::new());
        }

        // Trailing parenthesised arch marker.
        if t.ends_with(')')
            && let Some(open) = t.rfind('(')
        {
            let inner = t[open + 1..t.len() - 1].trim().to_ascii_lowercase();
            if is_arch_marker(&inner) {
                s = t[..open].trim_end().to_string();
                continue;
            }
        }

        // Trailing whitespace-separated version token.
        let Some(space) = t.char_indices().rev().find(|(_, c)| c.is_whitespace()).map(|(i, _)| i)
        else {
            break;
        };
        if is_version_token(t[space..].trim()) {
            s = t[..space].trim_end().to_string();
            continue;
        }
        break;
    }

    let trimmed = s.trim_matches(|c: char| c.is_whitespace() || ".-_:!,;".contains(c));
    let spaced = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let compact: String = spaced.chars().filter(|c| !c.is_whitespace()).collect();
    (spaced, compact)
}

/// Words that carry no identity and must not drive registry descent.
fn is_stop_word(w: &str) -> bool {
    matches!(
        w,
        "app"
            | "apps"
            | "application"
            | "pro"
            | "plus"
            | "free"
            | "edition"
            | "version"
            | "setup"
            | "tool"
            | "tools"
            | "suite"
            | "full"
            | "home"
            | "team"
            | "the"
            | "and"
            | "for"
            | "with"
            | "client"
            | "player"
    )
}

/// Lowercased match forms derived from one `AppEntry`.
struct Matcher {
    /// Raw display name, trimmed + lowercased (for exact folder-name matches).
    raw_lower: String,
    /// Normalized name, whitespace collapsed.
    name_spaced: String,
    /// Normalized name without whitespace.
    name_compact: String,
    /// Normalized publisher, whitespace collapsed (may be empty).
    publisher: String,
    /// Significant words of the normalized name (>= 4 chars, no stop words).
    words: Vec<String>,
}

impl Matcher {
    fn new(entry: &AppEntry) -> Self {
        let (name_spaced, name_compact) = normalize(&entry.name);
        let (publisher, _) = normalize(&entry.publisher);
        let words = name_spaced
            .split_whitespace()
            .filter(|w| w.chars().count() >= 4 && !is_stop_word(w))
            .map(str::to_string)
            .collect();
        Self {
            raw_lower: entry.name.trim().to_lowercase(),
            name_spaced,
            name_compact,
            publisher,
            words,
        }
    }

    fn has_name(&self) -> bool {
        !self.name_compact.is_empty()
    }

    /// Folder names: exact (case-insensitive) match against the raw name, the
    /// sanitized name, or the sanitized *folder* name. A bare one-word folder
    /// name never matches unless it is distinctive (>= 6 chars), so a program
    /// called "Google Chrome" cannot claim the shared `Google` directory.
    fn matches_folder(&self, name: &str) -> bool {
        if !self.has_name() {
            return false;
        }
        let n = name.trim().to_lowercase();
        if n.is_empty() {
            return false;
        }
        if n == self.raw_lower || n == self.name_spaced {
            return true;
        }
        let (f_spaced, f_compact) = normalize(name);
        f_spaced == self.name_spaced || f_compact == self.name_compact
    }

    /// True when `name` is too generic to identify a program's own folder:
    /// a single word, or a known shared vendor/infrastructure name.
    fn is_generic_folder(name: &str) -> bool {
        let n = name.trim().to_lowercase();
        let words = n.split_whitespace().count();
        const SHARED: [&str; 18] = [
            "google",
            "microsoft",
            "apple",
            "mozilla",
            "adobe",
            "intel",
            "nvidia",
            "amd",
            "realtek",
            "oracle",
            "java",
            "packages",
            "package cache",
            "programs",
            "temp",
            "cache",
            "common files",
            "windowsapps",
        ];
        SHARED.contains(&n.as_str()) || (words == 1 && n.chars().count() < 6)
    }

    /// Registry key names: must match the *program* name (or its `.exe`-less
    /// stem). The publisher alone is never enough — that would offer sibling
    /// products from the same vendor (e.g. Firefox under a Mozilla-published app).
    fn matches_key(&self, name: &str) -> bool {
        if !self.has_name() {
            return false;
        }
        let n = name.trim().to_lowercase();
        if n.len() < 2 {
            return false;
        }
        let nc: String = n.chars().filter(|c| !c.is_whitespace()).collect();
        let stem = nc.strip_suffix(".exe").unwrap_or(&nc);
        n == self.name_spaced
            || nc == self.name_compact
            || stem == self.name_compact
            || n == self.raw_lower
    }

    /// Cheap pre-filter for descending one extra registry level: only keys that
    /// look related are opened. Keeps the walk bounded and predictable.
    fn should_descend(&self, name: &str) -> bool {
        let n = name.trim().to_lowercase();
        if n.len() < 3 {
            return false;
        }
        if self.publisher.chars().count() >= 3 && n.starts_with(&self.publisher) {
            return true;
        }
        if self.has_name()
            && (n.contains(&self.name_compact) || self.name_compact.contains(&n))
        {
            return true;
        }
        self.words.iter().any(|w| n.contains(w.as_str()))
    }

    /// The sanitized program name, used for service matching. Requires >= 5
    /// chars because shorter tokens match unrelated services (`line` is inside
    /// `xldr_BlueArchiveOnline`).
    fn service_token(&self) -> Option<&str> {
        let compact = self.name_compact.as_str();
        (compact.chars().count() >= 5).then_some(compact)
    }
}

// ---------------------------------------------------------------------------
// Registry safety
// ---------------------------------------------------------------------------

/// Leaf key names that must never be offered as a leftover, no matter how well
/// they match. These are infrastructure / whole-vendor trees.
const DENY_LEAVES: [&str; 22] = [
    "microsoft",
    "windows",
    "windows nt",
    "classes",
    "policies",
    "wow6432node",
    "registeredapplications",
    "clients",
    "installer",
    "program files",
    "program files (x86)",
    "system32",
    "common files",
    "google",
    "mozilla",
    "adobe",
    "apple",
    "intel",
    "nvidia",
    "realtek",
    "oracle",
    "java",
];

/// A registry target must never be a root, a shared vendor tree, or a system
/// key. Deleting one of these would unregister other products too.
fn is_safe_target(path: &str) -> bool {
    let parts: Vec<&str> = path.split('\\').filter(|p| !p.is_empty()).collect();
    if parts.len() < 3 {
        // `SOFTWARE\<Vendor>` alone is a vendor-wide tree, never one product.
        return false;
    }
    let leaf = parts[parts.len() - 1].trim().to_lowercase();
    if leaf.len() < 2 {
        return false;
    }
    if DENY_LEAVES.contains(&leaf.as_str()) {
        return false;
    }
    // Never touch the OS/vendor infrastructure areas at any depth.
    let lowered: Vec<String> = parts.iter().map(|p| p.to_lowercase()).collect();
    const DENY_ANY: [&str; 7] = [
        "microsoft",
        "windows",
        "classes",
        "clients",
        "policies",
        "wow6432node",
        "installer",
    ];
    !lowered.iter().any(|p| DENY_ANY.contains(&p.as_str()))
}

// ---------------------------------------------------------------------------
// scan()
// ---------------------------------------------------------------------------

/// Find traces left on disk and in the registry for `entry`.
/// Bounded work only: no full-disk search. May return an empty list.
pub fn scan(entry: &AppEntry) -> Vec<Leftover> {
    let matcher = Matcher::new(entry);

    let mut items = scan_folders(entry, &matcher);
    items.extend(scan_registry(entry, &matcher));
    items.extend(scan_services(&matcher));

    // Global dedupe: same kind + same target (case-insensitive).
    let mut seen = HashSet::new();
    items.retain(|it| seen.insert(format!("{}|{}", tag(it.kind), lower_path(&it.target))));
    items
}

fn tag(kind: Kind) -> &'static str {
    match kind {
        Kind::Registry => "reg",
        Kind::Folder => "dir",
        Kind::Service => "svc",
    }
}

/// Lowercased path with forward slashes normalized and trailing separators cut.
fn lower_path(s: &str) -> String {
    s.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

// --- folders ---------------------------------------------------------------

/// Fixed, small list of install-root directories to probe (immediate children
/// only). Deliberately excludes bare `%APPDATA%`, `%LOCALAPPDATA%` and
/// `%PROGRAMDATA%`: their children are shared vendor/infrastructure folders, and
/// a name match there would delete another program's data.
fn folder_roots() -> Vec<PathBuf> {
    const SPECS: [(&str, Option<&str>); 3] = [
        ("ProgramFiles", None),
        ("ProgramFiles(x86)", None),
        ("LOCALAPPDATA", Some("Programs")),
    ];

    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (var, sub) in SPECS {
        let Ok(base) = std::env::var(var) else {
            continue;
        };
        if base.trim().is_empty() {
            continue;
        }
        let mut path = PathBuf::from(base);
        if let Some(sub) = sub {
            path.push(sub);
        }
        if !path.is_dir() {
            continue;
        }
        let Some(s) = path.to_str() else { continue };
        if seen.insert(lower_path(s)) {
            roots.push(path);
        }
    }
    roots
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string_lossy().to_string())
}

/// True when `candidate` is the same directory as `real` or contains it, i.e.
/// deleting `candidate` would also remove the program's actual install folder.
fn is_same_or_child(candidate: &Path, real: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let (c, r) = (norm(candidate), norm(real));
    if c == r {
        return true;
    }
    r.strip_prefix(&c).is_some_and(|rest| rest.starts_with('\\'))
}

fn scan_folders(entry: &AppEntry, matcher: &Matcher) -> Vec<Leftover> {
    let mut out: Vec<Leftover> = Vec::new();
    let mut paths: HashSet<String> = HashSet::new();

    // 1. The install directory Windows itself reports.
    if let Some(dir) = entry.directory() {
        let path = Path::new(dir);
        if !crate::action::is_protected(path) && paths.insert(lower_path(dir)) {
            out.push(Leftover {
                kind: Kind::Folder,
                label: folder_name(path),
                target: dir.to_string(),
                hive: None,
                size: Some(crate::scan::dir_size(path)),
            });
        }
    }

    // 2. Well-known install roots: immediate children whose name matches.
    if !matcher.has_name() {
        return out;
    }
    for root in folder_roots() {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for dir_entry in entries.flatten() {
            if !dir_entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = dir_entry.file_name().to_string_lossy().to_string();
            if !matcher.matches_folder(&name) || Matcher::is_generic_folder(&name) {
                continue;
            }
            let path = dir_entry.path();
            if crate::action::is_protected(&path) {
                continue;
            }
            // A probe-root child may be a shared parent containing the real
            // product folder (`Local\Programs\<App>`). Only accept it as the
            // program's own directory when the program does not live deeper.
            if let Some(real) = entry.directory()
                && !is_same_or_child(&path, Path::new(real))
            {
                continue;
            }
            let Some(full) = path.to_str().map(str::to_string) else {
                continue;
            };
            if !paths.insert(lower_path(&full)) {
                continue;
            }
            out.push(Leftover {
                kind: Kind::Folder,
                label: name,
                size: Some(crate::scan::dir_size(&path)),
                target: full,
                hive: None,
            });
        }
    }

    // Largest first.
    out.sort_by_key(|it| std::cmp::Reverse(it.size.unwrap_or(0)));
    out
}

// --- registry --------------------------------------------------------------

/// One bounded walk: open `open_path`, report found keys under `report_prefix`.
struct RegPlan {
    hive: Hive,
    open_path: String,
    report_prefix: String,
    flags: u32,
    /// 1 = children only, 2 = children + one more level.
    max_depth: u8,
}

fn reg_plans(entry: &AppEntry) -> Vec<RegPlan> {
    const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
    const APPS: &str = r"SOFTWARE\Classes\Applications";
    const SOFTWARE: &str = r"SOFTWARE";

    // HKLM 64-bit view, HKLM 32-bit view (the `WOW6432Node` tree), and HKCU.
    let views: [(Hive, u32); 3] = [
        (Hive::Hklm64, KEY_READ | KEY_WOW64_64KEY),
        (Hive::Hklm32, KEY_READ | KEY_WOW64_32KEY),
        (Hive::Hkcu, KEY_READ),
    ];

    let publisher = entry.publisher.trim();
    let mut plans = Vec::with_capacity(views.len() * 4);
    for (hive, flags) in views {
        plans.push(RegPlan {
            hive,
            open_path: SOFTWARE.to_string(),
            report_prefix: SOFTWARE.to_string(),
            flags,
            max_depth: 2,
        });
        // The program's own Uninstall key lives here; it is filtered below.
        plans.push(RegPlan {
            hive,
            open_path: UNINSTALL.to_string(),
            report_prefix: UNINSTALL.to_string(),
            flags,
            max_depth: 1,
        });
        plans.push(RegPlan {
            hive,
            open_path: APPS.to_string(),
            report_prefix: APPS.to_string(),
            flags,
            max_depth: 1,
        });
        if publisher.chars().count() >= 3 {
            plans.push(RegPlan {
                hive,
                open_path: format!("SOFTWARE\\{publisher}"),
                report_prefix: format!("SOFTWARE\\{publisher}"),
                flags,
                max_depth: 2,
            });
        }
    }
    plans
}

fn scan_registry(entry: &AppEntry, matcher: &Matcher) -> Vec<Leftover> {
    let own_key = entry.key_path.trim().trim_matches('\\').to_lowercase();
    let mut out: Vec<Leftover> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for plan in reg_plans(entry) {
        if out.len() >= REG_CAP {
            break;
        }
        let base = match plan.hive {
            Hive::Hklm64 | Hive::Hklm32 => HKLM,
            Hive::Hkcu => HKCU,
        };
        let Ok(root) = base.open_subkey_with_flags(&plan.open_path, plan.flags) else {
            continue;
        };
        walk_reg_key(
            &root,
            &plan.report_prefix,
            plan.hive,
            plan.flags,
            1,
            plan.max_depth,
            matcher,
            &own_key,
            &mut out,
            &mut seen,
        );
    }

    out.truncate(REG_CAP);
    out
}

#[allow(clippy::too_many_arguments)]
fn walk_reg_key(
    key: &winreg::RegKey,
    prefix: &str,
    hive: Hive,
    flags: u32,
    depth: u8,
    max_depth: u8,
    matcher: &Matcher,
    own_key: &str,
    out: &mut Vec<Leftover>,
    seen: &mut HashSet<String>,
) {
    for name in key.enum_keys().flatten() {
        if out.len() >= REG_CAP {
            return;
        }
        let child_path = format!("{prefix}\\{}", name.trim());

        // Never the program's own Uninstall key.
        if child_path.to_lowercase() == own_key {
            continue;
        }

        if matcher.matches_key(&name) && is_safe_target(&child_path) {
            let dedupe = format!("{}|{}", tag(Kind::Registry), child_path.to_lowercase());
            if seen.insert(dedupe) {
                out.push(Leftover {
                    kind: Kind::Registry,
                    label: name.trim().to_string(),
                    target: child_path,
                    hive: Some(hive),
                    size: None,
                });
            }
            continue;
        }

        if depth < max_depth
            && matcher.should_descend(&name)
            && let Ok(sub) = key.open_subkey_with_flags(&name, flags)
        {
            walk_reg_key(
                &sub,
                &child_path,
                hive,
                flags,
                depth + 1,
                max_depth,
                matcher,
                own_key,
                out,
                seen,
            );
        }
    }
}

// --- services --------------------------------------------------------------

/// All service names, from a single `sc.exe query`.
fn service_names() -> Vec<String> {
    let Ok(output) = Command::new("sc.exe")
        .args(["query", "type=", "service", "state=", "all"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("SERVICE_NAME:")?;
            let name = rest.trim();
            (!name.is_empty()).then(|| name.to_string())
        })
        .collect()
}

fn scan_services(matcher: &Matcher) -> Vec<Leftover> {
    let Some(token) = matcher.service_token() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for name in service_names() {
        if out.len() >= SERVICE_CAP {
            break;
        }
        let lower = name.to_lowercase();
        let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
        if !compact.starts_with(token) {
            continue;
        }
        out.push(Leftover {
            kind: Kind::Service,
            label: name.clone(),
            target: name,
            hive: None,
            size: None,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// delete()
// ---------------------------------------------------------------------------

/// Delete one item. Registry -> delete key tree; folder -> recursive delete;
/// service -> `sc.exe delete`. Returns a short status line on success.
pub fn delete(item: &Leftover) -> Result<String, String> {
    match item.kind {
        Kind::Registry => {
            let hive = item
                .hive
                .ok_or_else(|| "レジストリのハイブが不明です".to_string())?;
            if !is_safe_target(&item.target) {
                return Err(format!("危険なレジストリキーのため拒否しました: {}", item.target));
            }
            crate::action::delete_registry_key(hive, &item.target)?;
            Ok(format!(
                "削除: レジストリ {} [{}]",
                item.target,
                hive.label()
            ))
        }
        Kind::Folder => {
            let path = Path::new(&item.target);
            if crate::action::is_protected(path) {
                return Err(format!("システム領域のため削除を拒否しました: {}", item.target));
            }
            let freed = crate::action::remove_directory(&item.target)?;
            Ok(format!(
                "削除: フォルダー {} ({} 解放)",
                item.target,
                crate::model::human_size(freed)
            ))
        }
        Kind::Service => {
            let name = item.target.trim();
            if name.is_empty() {
                return Err("サービス名が空です".to_string());
            }
            let output = Command::new("sc.exe")
                .args(["delete", name])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| e.to_string())?;
            if output.status.success() {
                Ok(format!("削除: サービス {name}"))
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                Err(if stderr.is_empty() { stdout } else { stderr })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_entry(name: &str) -> AppEntry {
        AppEntry {
            name: name.to_string(),
            version: String::new(),
            publisher: String::new(),
            install_location: String::new(),
            uninstall_string: String::new(),
            quiet_uninstall: String::new(),
            install_date: String::new(),
            size_bytes: None,
            key_path: String::new(),
            hive: Hive::Hklm64,
        }
    }

    #[test]
    fn normalize_strips_arch_and_version() {
        assert_eq!(normalize("Foo App 1.2.3"), ("foo app".into(), "fooapp".into()));
        assert_eq!(normalize("Foo App (x64)"), ("foo app".into(), "fooapp".into()));
        assert_eq!(normalize("Foo App (64-bit)"), ("foo app".into(), "fooapp".into()));
        assert_eq!(normalize("  Foo   App  "), ("foo app".into(), "fooapp".into()));
        assert_eq!(normalize("Foo Bar v2.0!"), ("foo bar".into(), "foobar".into()));
        assert_eq!(normalize("7-Zip"), ("7-zip".into(), "7-zip".into()));
        assert_eq!(normalize(""), (String::new(), String::new()));
        // A name that is a single token with trailing digits keeps them.
        assert_eq!(
            normalize("DefinitelyNotInstalledApp12345").0,
            "definitelynotinstalledapp12345"
        );
    }

    #[test]
    fn matcher_requires_a_real_name() {
        let m = Matcher::new(&fake_entry(""));
        assert!(!m.matches_folder("anything"));
        assert!(!m.matches_key("anything"));
        assert!(m.service_token().is_none());
    }

    #[test]
    fn matcher_matches_folder_variants() {
        let m = Matcher::new(&fake_entry("VLC media player 3.0.20"));
        assert!(m.matches_folder("VLC media player"));
        assert!(m.matches_folder("vlc media player (x64)"));
        assert!(!m.matches_folder("VLC"));
        assert!(!m.matches_folder("Something Else"));
    }

    #[test]
    fn publisher_alone_does_not_match_registry_keys() {
        // A Mozilla-published app must not offer Firefox/Thunderbird keys.
        let mut entry = fake_entry("Ablaze Floorp");
        entry.publisher = "Mozilla".to_string();
        let m = Matcher::new(&entry);
        assert!(!m.matches_key("Mozilla Firefox"));
        assert!(!m.matches_key("Mozilla"));
        assert!(!m.matches_key("Mozilla Thunderbird 160.0"));
        // Its own name still matches.
        assert!(m.matches_key("Ablaze Floorp"));
    }

    #[test]
    fn scan_of_absent_app_does_not_panic_and_is_safe() {
        let entry = fake_entry("DefinitelyNotInstalledApp12345");
        let items = scan(&entry);
        for item in &items {
            if item.kind == Kind::Registry {
                let parts: Vec<&str> = item.target.split('\\').filter(|p| !p.is_empty()).collect();
                assert!(
                    parts.len() >= 2,
                    "registry target too shallow: {}",
                    item.target
                );
                assert!(item.hive.is_some(), "registry item without hive");
            }
            if item.kind == Kind::Folder {
                assert!(item.hive.is_none());
            }
        }
    }

    #[test]
    fn folder_roots_resolve_to_real_dirs() {
        let roots = folder_roots();
        for r in &roots {
            println!("root: {}", r.display());
        }
        // Roots are only ever returned when `is_dir` succeeded.
        for r in &roots {
            assert!(r.is_dir(), "root should be an existing dir: {}", r.display());
        }
        // `%ProgramFiles%` always exists on Windows.
        assert!(!roots.is_empty(), "expected at least one install root");
        // The parenthesised variable name must still resolve on Windows.
        if let Ok(pf86) = std::env::var("ProgramFiles(x86)")
            && Path::new(pf86.as_str()).is_dir()
        {
            assert!(
                roots.iter().any(|r| r.to_str() == Some(pf86.as_str())),
                "ProgramFiles(x86) should have been probed"
            );
        }
    }

    /// Read-only sanity pass over whatever is actually installed here: every
    /// registry candidate must be a safe, non-root key under a known hive.
    /// Capped to a few entries so the suite stays fast.
    #[test]
    fn scan_of_real_entries_is_safe() {
        for entry in crate::scan::scan().into_iter().take(3) {
            for item in scan(&entry) {
                if item.kind != Kind::Registry {
                    continue;
                }
                let parts: Vec<&str> =
                    item.target.split('\\').filter(|p| !p.is_empty()).collect();
                assert!(
                    parts.len() >= 2,
                    "shallow registry target for {}: {}",
                    entry.name,
                    item.target
                );
                assert!(item.hive.is_some());
                assert!(
                    is_safe_target(&item.target),
                    "unsafe registry target for {}: {}",
                    entry.name,
                    item.target
                );
                assert_ne!(
                    item.target.trim().trim_matches('\\').to_lowercase(),
                    entry.key_path.trim().trim_matches('\\').to_lowercase(),
                    "own uninstall key must not be a leftover"
                );
            }
        }
    }

    #[test]
    fn is_safe_target_rejects_roots() {
        assert!(!is_safe_target("SOFTWARE"));
        assert!(!is_safe_target(""));
        assert!(!is_safe_target("SOFTWARE\\Microsoft"));
        assert!(!is_safe_target("SOFTWARE\\WOW6432Node"));
        assert!(is_safe_target("SOFTWARE\\Vendor\\App"));
    }

    /// The core safety invariant: no folder offered for deletion may contain any
    /// *other* installed program's directory. This is what prevents "force
    /// remove" from taking unrelated software with it.
    #[test]
    fn no_candidate_contains_another_programs_folder() {
        let entries = crate::scan::scan();
        let installs: Vec<String> = entries
            .iter()
            .filter_map(|e| e.directory().map(lower_path))
            .collect();

        let mut checked = 0;
        for entry in &entries {
            let own = entry.directory().map(lower_path);
            for item in scan(entry) {
                if item.kind != Kind::Folder {
                    continue;
                }
                let target = lower_path(&item.target);
                for other in &installs {
                    if Some(other.as_str()) == own.as_deref() || other == &target {
                        continue;
                    }
                    // `other` lives inside the folder we would delete.
                    if other
                        .strip_prefix(&target)
                        .is_some_and(|rest| rest.starts_with('\\'))
                    {
                        panic!(
                            "deleting '{}' for '{}' would also delete '{}'",
                            item.target, entry.name, other
                        );
                    }
                }
                checked += 1;
            }
        }
        assert!(checked > 0, "expected some folder candidates to audit");
    }

    /// Manual audit helper: dumps every candidate the app would offer to delete
    /// for every installed program. Run with:
    /// `cargo test audit_all -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn audit_all() {
        for entry in crate::scan::scan() {
            let items = scan(&entry);
            if items.is_empty() {
                continue;
            }
            println!("\n### {} [{}]", entry.name, entry.publisher);
            for it in items {
                let protected = match it.kind {
                    Kind::Folder => crate::action::is_protected(Path::new(&it.target)),
                    Kind::Registry => !is_safe_target(&it.target),
                    Kind::Service => false,
                };
                println!(
                    "  {}{} {}  <{}>",
                    if protected { "!!PROTECTED!! " } else { "" },
                    it.kind.label(),
                    it.target,
                    it.size.map(crate::model::human_size).unwrap_or_default()
                );
            }
        }
    }
}
