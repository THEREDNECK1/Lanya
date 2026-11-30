use serde::Deserialize;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/THEREDNECK1/Lanya/releases/latest";
const POLL_INTERVAL: Duration = Duration::from_secs(15 * 60);

#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum UpdateState {
    Idle,
    Available {
        version: String,
        release_notes: String,
        download_url: String,
    },
    Downloading {
        version: String,
        progress: f32,
        downloaded_bytes: u64,
        total_bytes: u64,
        speed_bps: f64,
        status: String,
    },
    ReadyToRestart {
        version: String,
        exe_path: PathBuf,
    },
    Error(String),
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Clone)]
struct ReleaseInfo {
    version: String,
    release_notes: String,
    download_url: String,
    expected_size: u64,
    expected_sha256: Option<String>,
}

/// Shared state for the background update checker and in-place applier.
pub(crate) struct UpdaterContext {
    pub(crate) state: Mutex<UpdateState>,
    latest_asset_meta: Mutex<Option<(u64, Option<String>)>>,
}

impl UpdaterContext {
    fn new() -> Self {
        Self {
            state: Mutex::new(UpdateState::Idle),
            latest_asset_meta: Mutex::new(None),
        }
    }

    pub(crate) fn snapshot(&self) -> UpdateState {
        self.state
            .lock()
            .map(|g| g.clone())
            .unwrap_or(UpdateState::Idle)
    }
}

/// Returns `%LOCALAPPDATA%\Lanya` (falling back to the current executable's directory).
pub(crate) fn local_app_root() -> PathBuf {
    if let Some(local) = dirs::data_local_dir() {
        return local.join("Lanya");
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn staging_dir() -> PathBuf {
    local_app_root().join("updates").join("staging")
}

/// Removes leftover `.old` binaries and temporary staging artifacts from a prior update.
pub(crate) fn cleanup_old_update_artifacts() {
    if let Ok(exe_path) = std::env::current_exe() {
        let old_path = old_exe_path(&exe_path);
        if old_path.exists() {
            let _ = fs::remove_file(&old_path);
        }
        if let Some(dir) = exe_path.parent() {
            for candidate in ["Lanya.exe.old", "lanya.exe.old"] {
                let p = dir.join(candidate);
                if p.exists() {
                    let _ = fs::remove_file(p);
                }
            }
        }
    }

    let local_old = local_app_root().join("Lanya.exe.old");
    if local_old.exists() {
        let _ = fs::remove_file(local_old);
    }

    let stage = staging_dir();
    if stage.exists() {
        let _ = fs::remove_dir_all(&stage);
    }
}

fn old_exe_path(exe_path: &Path) -> PathBuf {
    let mut os = exe_path.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

/// Starts the background release checker thread (polls on startup and every 15 minutes).
pub(crate) fn start_background_checker() -> Arc<UpdaterContext> {
    let ctx = Arc::new(UpdaterContext::new());
    let bg = Arc::clone(&ctx);

    let _ = std::thread::Builder::new()
        .name("lanya-updater-poll".to_string())
        .spawn(move || {
            let mut cached_etag: Option<String> = None;
            loop {
                // Skip polling while an update is actively downloading or awaiting restart.
                let should_poll = match bg.snapshot() {
                    UpdateState::Downloading { .. } | UpdateState::ReadyToRestart { .. } => false,
                    _ => true,
                };

                if should_poll {
                    match fetch_latest_release(cached_etag.as_deref()) {
                        PollOutcome::NotModified => {}
                        PollOutcome::Updated { etag, release } => {
                            if let Some(tag) = etag {
                                cached_etag = Some(tag);
                            }
                            if let Some(info) = release {
                                if is_newer_version(&info.version, env!("CARGO_PKG_VERSION")) {
                                    if let Ok(mut meta) = bg.latest_asset_meta.lock() {
                                        *meta =
                                            Some((info.expected_size, info.expected_sha256.clone()));
                                    }
                                    if let Ok(mut guard) = bg.state.lock() {
                                        *guard = UpdateState::Available {
                                            version: info.version,
                                            release_notes: info.release_notes,
                                            download_url: info.download_url,
                                        };
                                    }
                                }
                            }
                        }
                        PollOutcome::Failed => {}
                    }
                }

                std::thread::sleep(POLL_INTERVAL);
            }
        });

    ctx
}

enum PollOutcome {
    NotModified,
    Updated {
        etag: Option<String>,
        release: Option<ReleaseInfo>,
    },
    Failed,
}

fn fetch_latest_release(etag: Option<&str>) -> PollOutcome {
    let stage = staging_dir();
    let _ = fs::create_dir_all(&stage);
    let headers_path = stage.join("release_headers.tmp");
    let body_path = stage.join("release_body.tmp");

    let mut cmd = Command::new("curl.exe");
    cmd.arg("-sSL")
        .arg("--connect-timeout")
        .arg("10")
        .arg("--max-time")
        .arg("20")
        .arg("-H")
        .arg("Accept: application/vnd.github+json")
        .arg("-H")
        .arg("User-Agent: Lanya-AutoUpdater")
        .arg("-D")
        .arg(&headers_path)
        .arg("-o")
        .arg(&body_path)
        .arg("-w")
        .arg("%{http_code}");

    if let Some(tag) = etag {
        cmd.arg("-H").arg(format!("If-None-Match: {tag}"));
    }
    cmd.arg(GITHUB_LATEST_RELEASE_URL);
    crate::configure_hidden_command(&mut cmd);

    let output = match cmd.output() {
        Ok(out) => out,
        Err(_) => {
            let _ = fs::remove_file(&headers_path);
            let _ = fs::remove_file(&body_path);
            return PollOutcome::Failed;
        }
    };

    let status_code: u16 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap_or(0);

    if status_code == 304 {
        let _ = fs::remove_file(&headers_path);
        let _ = fs::remove_file(&body_path);
        return PollOutcome::NotModified;
    }

    if status_code != 200 {
        let _ = fs::remove_file(&headers_path);
        let _ = fs::remove_file(&body_path);
        return PollOutcome::Failed;
    }

    let next_etag = fs::read_to_string(&headers_path)
        .ok()
        .and_then(|raw| extract_etag(&raw));
    let body_str = fs::read_to_string(&body_path).ok();

    let _ = fs::remove_file(&headers_path);
    let _ = fs::remove_file(&body_path);

    let Some(json_text) = body_str else {
        return PollOutcome::Failed;
    };

    let release: GitHubRelease = match serde_json::from_str(&json_text) {
        Ok(r) => r,
        Err(_) => return PollOutcome::Failed,
    };

    let asset = pick_windows_zip_asset(&release.assets);
    let parsed = asset.map(|a| {
        let clean_ver = normalize_version_tag(&release.tag_name);
        let notes = release
            .body
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Performance improvements, stability fixes, and workflow enhancements.")
            .to_string();
        let sha256 = a
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(|s| s.trim().to_ascii_lowercase());
        ReleaseInfo {
            version: clean_ver,
            release_notes: notes,
            download_url: a.browser_download_url.clone(),
            expected_size: a.size,
            expected_sha256: sha256,
        }
    });

    PollOutcome::Updated {
        etag: next_etag,
        release: parsed,
    }
}

fn extract_etag(headers: &str) -> Option<String> {
    for line in headers.lines() {
        let trimmed = line.trim();
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("etag") {
                let val = value.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn pick_windows_zip_asset(assets: &[GitHubAsset]) -> Option<&GitHubAsset> {
    assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(".zip") && lower.contains("windows") && lower.contains("lanya")
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.ends_with(".zip") && lower.contains("lanya")
            })
        })
        .or_else(|| {
            assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".zip"))
        })
}

fn normalize_version_tag(tag: &str) -> String {
    tag.trim()
        .trim_start_matches('v')
        .trim_start_matches('V')
        .to_string()
}

fn parse_semver_tuple(ver: &str) -> Option<(u64, u64, u64)> {
    let clean = normalize_version_tag(ver);
    let core = clean.split('-').next().unwrap_or(&clean);
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

pub(crate) fn is_newer_version(remote_tag: &str, current_pkg_version: &str) -> bool {
    match (
        parse_semver_tuple(remote_tag),
        parse_semver_tuple(current_pkg_version),
    ) {
        (Some(r), Some(c)) => r > c,
        _ => false,
    }
}

/// Spawns a background worker to download, verify, stage, and apply the update in-place.
pub(crate) fn begin_in_place_update(
    ctx: Arc<UpdaterContext>,
    version: String,
    download_url: String,
) {
    let (expected_size, expected_sha256) = ctx
        .latest_asset_meta
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or((0, None));

    set_downloading(
        &ctx,
        &version,
        0.0,
        0,
        expected_size,
        0.0,
        "Downloading payload...",
    );

    let _ = std::thread::Builder::new()
        .name("lanya-updater-apply".to_string())
        .spawn(move || {
            if let Err(err) =
                run_update_pipeline(&ctx, &version, &download_url, expected_size, expected_sha256)
            {
                if let Ok(mut guard) = ctx.state.lock() {
                    *guard = UpdateState::Error(err);
                }
            }
        });
}

fn set_downloading(
    ctx: &UpdaterContext,
    version: &str,
    progress: f32,
    downloaded_bytes: u64,
    total_bytes: u64,
    speed_bps: f64,
    status: &str,
) {
    if let Ok(mut guard) = ctx.state.lock() {
        *guard = UpdateState::Downloading {
            version: version.to_string(),
            progress: progress.clamp(0.0, 1.0),
            downloaded_bytes,
            total_bytes,
            speed_bps,
            status: status.to_string(),
        };
    }
}

fn run_update_pipeline(
    ctx: &UpdaterContext,
    version: &str,
    download_url: &str,
    expected_size: u64,
    expected_sha256: Option<String>,
) -> Result<(), String> {
    let stage = staging_dir();
    if stage.exists() {
        let _ = fs::remove_dir_all(&stage);
    }
    fs::create_dir_all(&stage)
        .map_err(|e| format!("Failed to create staging directory: {e}"))?;

    let zip_path = stage.join(format!("lanya-v{version}-windows-x64.zip"));
    let part_path = stage.join("payload.zip.part");

    // 1. Download payload with live byte-level progress & speed sampling.
    let mut cmd = Command::new("curl.exe");
    cmd.arg("-L")
        .arg("--fail")
        .arg("--silent")
        .arg("--show-error")
        .arg("-H")
        .arg("User-Agent: Lanya-AutoUpdater")
        .arg("-o")
        .arg(&part_path)
        .arg(download_url);
    crate::configure_hidden_command(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to launch curl.exe for update download: {e}"))?;

    let started = Instant::now();
    let mut last_sample_time = started;
    let mut last_sample_bytes = 0u64;
    let mut smoothed_bps = 0.0f64;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let _ = fs::remove_file(&part_path);
                    return Err(format!("Update download failed (curl exited with {status})."));
                }
                break;
            }
            Ok(None) => {
                let current_bytes = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
                let dt = last_sample_time.elapsed().as_secs_f64();
                if dt >= 0.15 {
                    let delta = current_bytes.saturating_sub(last_sample_bytes) as f64;
                    let instant_bps = delta / dt;
                    smoothed_bps = if smoothed_bps <= 1.0 {
                        instant_bps
                    } else {
                        smoothed_bps * 0.65 + instant_bps * 0.35
                    };
                    last_sample_bytes = current_bytes;
                    last_sample_time = Instant::now();
                }

                let progress = if expected_size > 0 {
                    (current_bytes as f32 / expected_size as f32).min(0.95)
                } else {
                    0.0
                };
                set_downloading(
                    ctx,
                    version,
                    progress,
                    current_bytes,
                    expected_size,
                    smoothed_bps,
                    "Downloading payload...",
                );
                std::thread::sleep(Duration::from_millis(90));
            }
            Err(e) => {
                let _ = fs::remove_file(&part_path);
                return Err(format!("Failed while monitoring update download: {e}"));
            }
        }
    }

    fs::rename(&part_path, &zip_path)
        .map_err(|e| format!("Failed to finalize downloaded archive: {e}"))?;
    let final_size = fs::metadata(&zip_path).map(|m| m.len()).unwrap_or(expected_size);

    // 2. Verify checksum & archive integrity.
    set_downloading(
        ctx,
        version,
        0.96,
        final_size,
        final_size,
        smoothed_bps,
        "Verifying checksum...",
    );

    if let Some(expected_hash) = expected_sha256 {
        verify_sha256(&zip_path, &expected_hash)?;
    }

    // 3. Extract archive to staging/extracted/.
    let extracted_dir = stage.join("extracted");
    fs::create_dir_all(&extracted_dir)
        .map_err(|e| format!("Failed to create extraction directory: {e}"))?;
    extract_zip_archive(&zip_path, &extracted_dir)?;

    set_downloading(
        ctx,
        version,
        0.99,
        final_size,
        final_size,
        smoothed_bps,
        "Ready to apply",
    );

    // 4. Locate staged Lanya.exe and optional scripts/ folder.
    let staged_exe = find_staged_executable(&extracted_dir)
        .ok_or_else(|| "Update archive did not contain Lanya.exe.".to_string())?;
    let staged_scripts = find_staged_scripts_dir(&extracted_dir);

    // 5. Perform Windows in-place binary replacement without UAC.
    let target_exe = resolve_install_exe_path()?;
    let target_dir = target_exe
        .parent()
        .ok_or_else(|| "Unable to determine Lanya install directory.".to_string())?
        .to_path_buf();

    if let Some(parent) = target_exe.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to prepare install directory: {e}"))?;
    }

    let backup_exe = old_exe_path(&target_exe);
    if backup_exe.exists() {
        let _ = fs::remove_file(&backup_exe);
    }

    if target_exe.exists() {
        fs::rename(&target_exe, &backup_exe).map_err(|e| {
            format!(
                "Cannot replace running binary at {} (ensure Lanya is installed in a user-writable folder such as %LOCALAPPDATA%\\Lanya): {e}",
                target_exe.display()
            )
        })?;
    }

    if let Err(e) = move_or_copy_file(&staged_exe, &target_exe) {
        // Attempt rollback if moving the new binary fails.
        if backup_exe.exists() && !target_exe.exists() {
            let _ = fs::rename(&backup_exe, &target_exe);
        }
        return Err(format!("Failed to install updated Lanya.exe: {e}"));
    }

    if let Some(scripts_src) = staged_scripts {
        let scripts_dest = target_dir.join("scripts");
        replace_directory_contents(&scripts_src, &scripts_dest)?;
    }

    if let Ok(mut guard) = ctx.state.lock() {
        *guard = UpdateState::ReadyToRestart {
            version: version.to_string(),
            exe_path: target_exe,
        };
    }

    Ok(())
}

fn resolve_install_exe_path() -> Result<PathBuf, String> {
    if let Ok(current) = std::env::current_exe() {
        return Ok(current);
    }
    Ok(local_app_root().join("Lanya.exe"))
}

fn verify_sha256(file_path: &Path, expected_hex: &str) -> Result<(), String> {
    let mut cmd = Command::new("certutil.exe");
    cmd.arg("-hashfile").arg(file_path).arg("SHA256");
    crate::configure_hidden_command(&mut cmd);

    let out = cmd
        .output()
        .map_err(|e| format!("Failed to run certutil.exe for checksum verification: {e}"))?;
    if !out.status.success() {
        return Err("Checksum verification command failed.".to_string());
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let actual_hex = stdout
        .lines()
        .map(str::trim)
        .find(|line| line.len() == 64 && line.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| "Unable to parse SHA-256 checksum output.".to_string())?;

    if actual_hex != expected_hex.trim().to_ascii_lowercase() {
        return Err(format!(
            "Checksum mismatch (expected {expected_hex}, got {actual_hex})."
        ));
    }
    Ok(())
}

fn extract_zip_archive(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = File::open(zip_path).map_err(|e| format!("Failed to open update zip: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Invalid update zip archive: {e}"))?;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("Failed to read zip entry #{idx}: {e}"))?;

        let Some(rel_path) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let out_path = dest_dir.join(rel_path);

        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("Failed to create extracted dir: {e}"))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create parent dir: {e}"))?;
            }
            let mut outfile = File::create(&out_path)
                .map_err(|e| format!("Failed to create extracted file: {e}"))?;
            io::copy(&mut entry, &mut outfile)
                .map_err(|e| format!("Failed to extract {}: {e}", out_path.display()))?;
        }
    }

    Ok(())
}

fn find_staged_executable(extracted_dir: &Path) -> Option<PathBuf> {
    for entry in walkdir::WalkDir::new(extracted_dir)
        .max_depth(3)
        .into_iter()
        .flatten()
    {
        if entry.file_type().is_file() {
            if let Some(name) = entry.file_name().to_str() {
                if name.eq_ignore_ascii_case("lanya.exe") {
                    return Some(entry.path().to_path_buf());
                }
            }
        }
    }
    None
}

fn find_staged_scripts_dir(extracted_dir: &Path) -> Option<PathBuf> {
    for entry in walkdir::WalkDir::new(extracted_dir)
        .max_depth(3)
        .into_iter()
        .flatten()
    {
        if entry.file_type().is_dir() {
            if let Some(name) = entry.file_name().to_str() {
                if name.eq_ignore_ascii_case("scripts") {
                    return Some(entry.path().to_path_buf());
                }
            }
        }
    }
    None
}

fn move_or_copy_file(src: &Path, dest: &Path) -> io::Result<()> {
    match fs::rename(src, dest) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dest)?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

fn replace_directory_contents(src_dir: &Path, dest_dir: &Path) -> Result<(), String> {
    if dest_dir.exists() {
        fs::remove_dir_all(dest_dir)
            .map_err(|e| format!("Failed to clear old scripts directory: {e}"))?;
    }
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Failed to recreate scripts directory: {e}"))?;

    for entry in walkdir::WalkDir::new(src_dir).into_iter().flatten() {
        let rel = match entry.path().strip_prefix(src_dir) {
            Ok(r) if !r.as_os_str().is_empty() => r,
            _ => continue,
        };
        let target = dest_dir.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)
                .map_err(|e| format!("Failed to create script subdir: {e}"))?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create script parent dir: {e}"))?;
            }
            fs::copy(entry.path(), &target)
                .map_err(|e| format!("Failed to copy script {}: {e}", target.display()))?;
        }
    }
    Ok(())
}

/// Spawns the newly installed `Lanya.exe` detached and immediately exits the current process.
pub(crate) fn spawn_detached_and_exit(exe_path: &Path) -> Result<(), String> {
    let mut cmd = Command::new(exe_path);
    if let Some(parent) = exe_path.parent() {
        cmd.current_dir(parent);
    }
    #[cfg(windows)]
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);

    cmd.spawn()
        .map_err(|e| format!("Failed to relaunch Lanya at {}: {e}", exe_path.display()))?;

    std::process::exit(0);
}
