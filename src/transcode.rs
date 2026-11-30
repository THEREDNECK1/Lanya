use std::path::{Path, PathBuf};
use std::process::{Child, Command};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TranscodeCodec {
    HevcAmf,
    H264Amf,
    ProResProxy,
    DnxhrLb,
}

impl TranscodeCodec {
    pub(crate) const ALL: [TranscodeCodec; 4] = [
        TranscodeCodec::HevcAmf,
        TranscodeCodec::H264Amf,
        TranscodeCodec::ProResProxy,
        TranscodeCodec::DnxhrLb,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            TranscodeCodec::HevcAmf => "AMD AMF HEVC (hevc_amf)",
            TranscodeCodec::H264Amf => "AMD AMF H.264 (h264_amf)",
            TranscodeCodec::ProResProxy => "Apple ProRes 422 Proxy (prores_ks)",
            TranscodeCodec::DnxhrLb => "Avid DNxHR LB",
        }
    }

    pub(crate) fn cli_arg(self) -> &'static str {
        match self {
            TranscodeCodec::HevcAmf => "hevc_amf",
            TranscodeCodec::H264Amf => "h264_amf",
            TranscodeCodec::ProResProxy => "prores_ks",
            TranscodeCodec::DnxhrLb => "dnxhr_lb",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TranscodeResolution {
    Proxy720p,
    Working1080p,
    MatchSource,
}

impl TranscodeResolution {
    pub(crate) const ALL: [TranscodeResolution; 3] = [
        TranscodeResolution::Proxy720p,
        TranscodeResolution::Working1080p,
        TranscodeResolution::MatchSource,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            TranscodeResolution::Proxy720p => "720p Proxy",
            TranscodeResolution::Working1080p => "1080p Working Cut",
            TranscodeResolution::MatchSource => "Match Source",
        }
    }

    pub(crate) fn cli_arg(self) -> &'static str {
        match self {
            TranscodeResolution::Proxy720p => "720p",
            TranscodeResolution::Working1080p => "1080p",
            TranscodeResolution::MatchSource => "Source",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TranscodeFps {
    Fps24,
    Fps30,
    Fps60,
}

impl TranscodeFps {
    pub(crate) const ALL: [TranscodeFps; 3] = [
        TranscodeFps::Fps24,
        TranscodeFps::Fps30,
        TranscodeFps::Fps60,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            TranscodeFps::Fps24 => "24 fps",
            TranscodeFps::Fps30 => "30 fps",
            TranscodeFps::Fps60 => "60 fps",
        }
    }

    pub(crate) fn cli_arg(self) -> &'static str {
        match self {
            TranscodeFps::Fps24 => "24",
            TranscodeFps::Fps30 => "30",
            TranscodeFps::Fps60 => "60",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TranscodeSettings {
    pub(crate) codec: TranscodeCodec,
    pub(crate) resolution: TranscodeResolution,
    pub(crate) fps: TranscodeFps,
}

impl Default for TranscodeSettings {
    fn default() -> Self {
        Self {
            codec: TranscodeCodec::HevcAmf,
            resolution: TranscodeResolution::Proxy720p,
            fps: TranscodeFps::Fps60,
        }
    }
}

impl TranscodeSettings {
    pub(crate) fn preset_badge(&self) -> String {
        format!(
            "{} • {} • {}",
            self.codec.cli_arg(),
            self.resolution.cli_arg(),
            self.fps.label()
        )
    }
}

pub(crate) fn find_worker_script() -> Option<(PathBuf, PathBuf)> {
    let mut candidates: Vec<(PathBuf, PathBuf)> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push((
                exe_dir.join("scripts").join("interactive_transcode_worker.py"),
                exe_dir.to_path_buf(),
            ));
            candidates.push((
                exe_dir
                    .join("pipeline")
                    .join("ai-ingestor")
                    .join("interactive_transcode_worker.py"),
                exe_dir.to_path_buf(),
            ));
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push((
            cwd.join("scripts").join("interactive_transcode_worker.py"),
            cwd.clone(),
        ));
        candidates.push((
            cwd.join("pipeline")
                .join("ai-ingestor")
                .join("interactive_transcode_worker.py"),
            cwd,
        ));
    }

    candidates
        .into_iter()
        .find(|(script, _root)| script.is_file())
}

pub(crate) fn kill_existing_workers() {
    #[cfg(windows)]
    {
        let mut cleanup = Command::new("powershell.exe");
        cleanup.args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            "Get-CimInstance Win32_Process -Filter \"Name='python.exe' OR Name='pythonw.exe'\" | Where-Object { $_.CommandLine -match 'interactive_transcode_worker\\.py' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }",
        ]);
        crate::configure_hidden_command(&mut cleanup);
        let _ = cleanup.status();
    }
}

pub(crate) fn spawn_transcode_worker(
    repo_path: &Path,
    settings: &TranscodeSettings,
) -> Result<Child, String> {
    kill_existing_workers();

    let (script_path, app_root) = find_worker_script().ok_or_else(|| {
        "interactive_transcode_worker.py not found in scripts/ or pipeline/ai-ingestor/".to_string()
    })?;

    let inbox_dir = repo_path.join("_Inbox");
    let proxies_dir = repo_path.join("Proxies_720p");
    let originals_dir = repo_path.join("Originals");
    let _ = std::fs::create_dir_all(&inbox_dir);
    let _ = std::fs::create_dir_all(&proxies_dir);
    let _ = std::fs::create_dir_all(&originals_dir);

    let mut cmd = Command::new("python");
    cmd.arg(&script_path)
        .args(["--inbox", &inbox_dir.to_string_lossy()])
        .args(["--proxies", &proxies_dir.to_string_lossy()])
        .args(["--originals", &originals_dir.to_string_lossy()])
        .args(["--codec", settings.codec.cli_arg()])
        .args(["--res", settings.resolution.cli_arg()])
        .args(["--fps", settings.fps.cli_arg()])
        .current_dir(&app_root);
    crate::configure_hidden_command(&mut cmd);

    cmd.spawn()
        .map_err(|e| format!("Failed to spawn transcode worker: {e}"))
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub(crate) fn send_windows_toast(title: &str, message: &str) {
    #[cfg(windows)]
    {
        let t = xml_escape(title);
        let m = xml_escape(message);
        let ps = format!(
            "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
             [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] > $null; \
             $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
             $xml.LoadXml('<toast><visual><binding template=\"ToastGeneric\"><text>{t}</text><text>{m}</text></binding></visual></toast>'); \
             $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
             [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Lanya').Show($toast)"
        );
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps]);
        crate::configure_hidden_command(&mut cmd);
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = (title, message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_badge_formats_selected_options() {
        let mut s = TranscodeSettings::default();
        assert_eq!(s.preset_badge(), "hevc_amf • 720p • 60 fps");

        s.codec = TranscodeCodec::ProResProxy;
        s.resolution = TranscodeResolution::Working1080p;
        s.fps = TranscodeFps::Fps24;
        assert_eq!(s.preset_badge(), "prores_ks • 1080p • 24 fps");
    }

    #[test]
    fn xml_escape_handles_special_chars() {
        assert_eq!(xml_escape("Cut <1> & \"A\""), "Cut &lt;1&gt; &amp; &quot;A&quot;");
    }
}
