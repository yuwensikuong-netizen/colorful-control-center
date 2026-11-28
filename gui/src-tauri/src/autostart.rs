//! XDG autostart management (Freedesktop "Desktop Application Autostart Specification").
//!
//! The package ships a system-wide default entry in `/etc/xdg/autostart/`. A per-user entry with the
//! same file name in `$XDG_CONFIG_HOME/autostart/` overrides it, which is exactly how desktop
//! "Startup Applications" tools (Cinnamon / GNOME / KDE) enable or disable an item. We use the same
//! mechanism so the in-app switch and the system tool always agree.

use std::fs;
use std::path::{Path, PathBuf};

const DESKTOP_FILE_NAME: &str = "colorful-control-center.desktop";
const SYSTEM_AUTOSTART_PATH: &str = "/etc/xdg/autostart/colorful-control-center.desktop";
const INSTALLED_BIN_PATH: &str = "/usr/bin/colorful-control-center";

fn resolve_autostart_bin_with(installed_exists: bool, current_exe: Option<PathBuf>) -> PathBuf {
    if installed_exists {
        return PathBuf::from(INSTALLED_BIN_PATH);
    }
    current_exe.unwrap_or_else(|| PathBuf::from(INSTALLED_BIN_PATH))
}

fn resolve_autostart_bin() -> PathBuf {
    resolve_autostart_bin_with(
        Path::new(INSTALLED_BIN_PATH).exists(),
        std::env::current_exe().ok(),
    )
}

fn format_autostart_exec(bin: &Path) -> String {
    let raw = bin.to_string_lossy();
    if raw.contains(' ') {
        format!("env WEBKIT_DISABLE_DMABUF_RENDERER=1 \"{raw}\" --minimized")
    } else {
        format!("env WEBKIT_DISABLE_DMABUF_RENDERER=1 {raw} --minimized")
    }
}

/// Per-user override path: `$XDG_CONFIG_HOME/autostart/<name>` (fallback `$HOME/.config/autostart/<name>`).
pub fn user_autostart_path() -> Result<PathBuf, String> {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => {
            let home = std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "无法确定用户主目录，不能读写开机自启配置".to_string())?;
            PathBuf::from(home).join(".config")
        }
    };
    Ok(base.join("autostart").join(DESKTOP_FILE_NAME))
}

/// Interpret one autostart `.desktop` file: disabled when `Hidden=true` or `X-GNOME-Autostart-enabled=false`.
fn entry_enabled(path: &Path) -> Option<bool> {
    let text = fs::read_to_string(path).ok()?;
    let mut in_main_section = false;
    let mut saw_main_section = false;
    let mut saw_exec = false;
    let mut enabled = true;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_main_section = line == "[Desktop Entry]";
            saw_main_section |= in_main_section;
            continue;
        }
        if !in_main_section {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let value = value.trim().to_ascii_lowercase();
            match key.trim() {
                "Exec" => saw_exec = true,
                "Hidden" if value == "true" => enabled = false,
                "X-GNOME-Autostart-enabled" if value == "false" => enabled = false,
                _ => {}
            }
        }
    }
    // A present-but-empty / truncated / `/dev/null`-masked entry cannot start anything: treat it as disabled
    // (and let it override the system default, exactly as the desktop session would).
    Some(enabled && saw_main_section && saw_exec)
}

/// The user entry (if any) wins over the system entry; neither present means autostart is off.
pub fn is_enabled_at(user_path: &Path, system_path: &Path) -> bool {
    entry_enabled(user_path)
        .or_else(|| entry_enabled(system_path))
        .unwrap_or(false)
}

fn render_entry_with_exec(enabled: bool, exec_line: &str) -> String {
    format!(
        "[Desktop Entry]\n\
Type=Application\n\
Name=Colorful Control Center\n\
Name[zh_CN]=七彩虹控制中心\n\
Comment=Start Colorful Control Center in the system tray at login\n\
Comment[zh_CN]=登录后静默启动到系统托盘\n\
Exec={exec_line}\n\
Icon=colorful-control-center\n\
Terminal=false\n\
StartupNotify=false\n\
X-GNOME-Autostart-enabled={enabled}\n\
X-GNOME-Autostart-Delay=3\n\
Hidden={hidden}\n",
        hidden = !enabled
    )
}

fn render_entry(enabled: bool) -> String {
    let exec_line = format_autostart_exec(&resolve_autostart_bin());
    render_entry_with_exec(enabled, &exec_line)
}

/// Write the per-user override that turns autostart on or off. Returns the new state.
pub fn set_enabled_at(user_path: &Path, enabled: bool) -> Result<bool, String> {
    if let Some(parent) = user_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("无法创建自启目录 {}: {e}", parent.display()))?;
    }
    // Write to a sibling temp file then rename, so a crash can never leave a truncated entry
    // (and a symlink at the target is replaced rather than written through).
    let tmp_path = user_path.with_extension(format!("desktop.tmp.{}", std::process::id()));
    fs::write(&tmp_path, render_entry(enabled))
        .map_err(|e| format!("无法写入开机自启配置 {}: {e}", tmp_path.display()))?;
    if let Err(e) = fs::rename(&tmp_path, user_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("无法更新开机自启配置 {}: {e}", user_path.display()));
    }
    Ok(enabled)
}

pub fn is_enabled() -> Result<bool, String> {
    Ok(is_enabled_at(&user_autostart_path()?, Path::new(SYSTEM_AUTOSTART_PATH)))
}

pub fn set_enabled(enabled: bool) -> Result<bool, String> {
    set_enabled_at(&user_autostart_path()?, enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(label: &str) -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let p = std::env::temp_dir().join(format!(
                "ccc-autostart-{}-{}-{}",
                std::process::id(),
                label,
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).expect("create temp dir");
            Tmp(p)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn neither_entry_means_disabled() {
        let t = Tmp::new("none");
        assert!(!is_enabled_at(&t.0.join("user.desktop"), &t.0.join("sys.desktop")));
    }

    #[test]
    fn system_default_entry_enables_autostart() {
        let t = Tmp::new("sys");
        let sys = t.0.join("sys.desktop");
        fs::write(&sys, render_entry(true)).unwrap();
        assert!(is_enabled_at(&t.0.join("user.desktop"), &sys));
    }

    #[test]
    fn user_hidden_entry_overrides_system_default() {
        let t = Tmp::new("override");
        let sys = t.0.join("sys.desktop");
        let user = t.0.join("autostart").join("user.desktop");
        fs::write(&sys, render_entry(true)).unwrap();
        assert_eq!(set_enabled_at(&user, false), Ok(false));
        assert!(!is_enabled_at(&user, &sys), "user Hidden=true must beat system default");
        assert_eq!(set_enabled_at(&user, true), Ok(true));
        assert!(is_enabled_at(&user, &sys));
    }

    #[test]
    fn enabled_entry_launches_minimized_to_tray() {
        let t = Tmp::new("exec");
        let user = t.0.join("a").join("b").join("user.desktop");
        set_enabled_at(&user, true).unwrap();
        let text = fs::read_to_string(&user).unwrap();
        assert!(text.contains("--minimized"), "autostart must start silently in the tray");
        assert!(text.contains("Hidden=false"));
        assert!(text.contains("X-GNOME-Autostart-enabled=true"));
        set_enabled_at(&user, false).unwrap();
        let text = fs::read_to_string(&user).unwrap();
        assert!(text.contains("Hidden=true"));
        assert!(text.contains("X-GNOME-Autostart-enabled=false"));
    }

    #[test]
    fn empty_or_masked_user_entry_counts_as_disabled_and_overrides_system() {
        let t = Tmp::new("empty");
        let sys = t.0.join("sys.desktop");
        let user = t.0.join("user.desktop");
        fs::write(&sys, render_entry(true)).unwrap();
        fs::write(&user, "").unwrap();
        assert!(!is_enabled_at(&user, &sys), "0-byte user entry must not read as enabled");
        // Re-enabling replaces it atomically and leaves no temp file behind.
        assert_eq!(set_enabled_at(&user, true), Ok(true));
        assert!(is_enabled_at(&user, &sys));
        let leftovers = fs::read_dir(&t.0)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn only_main_desktop_entry_section_is_parsed() {
        let t = Tmp::new("section");
        let p = t.0.join("x.desktop");
        fs::write(
            &p,
            "[Desktop Entry]\nName=x\nExec=/bin/true\n[Desktop Action Foo]\nHidden=true\n",
        )
        .unwrap();
        assert_eq!(entry_enabled(&p), Some(true));
    }

    #[test]
    fn autostart_bin_prefers_installed_path_and_falls_back_to_current_exe() {
        assert_eq!(
            resolve_autostart_bin_with(true, Some(PathBuf::from("/tmp/dev-bin"))),
            PathBuf::from(INSTALLED_BIN_PATH)
        );
        assert_eq!(
            resolve_autostart_bin_with(false, Some(PathBuf::from("/usr/local/bin/colorful-control-center"))),
            PathBuf::from("/usr/local/bin/colorful-control-center")
        );
        assert_eq!(
            resolve_autostart_bin_with(false, None),
            PathBuf::from(INSTALLED_BIN_PATH)
        );
        assert_eq!(
            format_autostart_exec(Path::new("/opt/My App/colorful-control-center")),
            "env WEBKIT_DISABLE_DMABUF_RENDERER=1 \"/opt/My App/colorful-control-center\" --minimized"
        );
    }
}
