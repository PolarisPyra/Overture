//! Which Vulkan drivers the window's renderer may load.
//!
//! The Vulkan loader opens every installed driver when the renderer starts,
//! even ones it will not draw with. Mesa's software driver, lavapipe, links
//! all of LLVM, so on a machine with a real GPU it cost about 30 MiB of memory
//! for nothing. [`skip_software_vulkan`] keeps it unloaded when another driver
//! is installed; without Vulkan hardware the renderer still falls back to OpenGL.

// Rust guideline compliant 2026-10-09

/// Variables through which the user already chose Vulkan drivers; any of them set wins.
#[cfg(target_os = "linux")]
const USER_CHOICE: [&str; 4] = [
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DRIVERS_DISABLE",
    "VK_ICD_FILENAMES",
    "VK_DRIVER_FILES",
];

/// What a lavapipe driver manifest's file name contains, such as `lvp_icd.x86_64.json`.
#[cfg(target_os = "linux")]
const LAVAPIPE: &str = "lvp";

/// Hides lavapipe from the Vulkan loader when a hardware driver is installed.
///
/// Must run before any other thread starts, as it sets an environment variable.
/// Does nothing outside Linux or when the user picked drivers themselves.
pub fn skip_software_vulkan() {
    #[cfg(target_os = "linux")]
    {
        if USER_CHOICE
            .iter()
            .any(|name| std::env::var_os(name).is_some())
        {
            return;
        }
        let hardware = manifest_dirs().into_iter().any(|dir| {
            std::fs::read_dir(dir).is_ok_and(|entries| {
                entries.flatten().any(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    name.ends_with(".json") && !name.contains(LAVAPIPE)
                })
            })
        });
        if hardware {
            // SAFETY: called first thing in `main`, before any other thread
            // exists that could read the environment at the same time.
            unsafe { std::env::set_var("VK_LOADER_DRIVERS_DISABLE", "*lvp*") };
        }
    }
}

/// Folders the Vulkan loader searches for driver manifests, per its documentation.
#[cfg(target_os = "linux")]
fn manifest_dirs() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;

    let env_dirs = |name: &str, default: &str| -> Vec<PathBuf> {
        std::env::var(name)
            .ok()
            .filter(|dirs| !dirs.is_empty())
            .unwrap_or_else(|| default.to_owned())
            .split(':')
            .map(PathBuf::from)
            .collect()
    };
    let mut roots = Vec::new();
    if let Some(config) = dirs_home(".config", "XDG_CONFIG_HOME") {
        roots.push(config);
    }
    roots.extend(env_dirs("XDG_CONFIG_DIRS", "/etc/xdg"));
    roots.push(PathBuf::from("/etc"));
    if let Some(data) = dirs_home(".local/share", "XDG_DATA_HOME") {
        roots.push(data);
    }
    roots.extend(env_dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share"));
    roots
        .into_iter()
        .map(|root| root.join("vulkan/icd.d"))
        .collect()
}

/// `$variable`, else `fallback` under the home folder.
#[cfg(target_os = "linux")]
fn dirs_home(fallback: &str, variable: &str) -> Option<std::path::PathBuf> {
    std::env::var_os(variable)
        .filter(|dir| !dir.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(fallback)))
}
