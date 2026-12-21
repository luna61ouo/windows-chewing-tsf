use std::time::{Duration, SystemTime, UNIX_EPOCH};

use scoped_error::ErrorExt;

use crate::{config::ChewingTsfConfig, update::config::CheckUpdateConfig};

pub mod config;
mod releases;
pub mod version;

/// Result of an update check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateCheck {
    Available,
    UpToDate,
    Failed,
    Skipped,
}

pub fn check_for_update(tsf_config: &ChewingTsfConfig, cfg: &mut CheckUpdateConfig) {
    let _ = check(tsf_config, cfg, false);
}

/// Check right now, ignoring the once-an-hour limit (tray menu "check for updates").
pub fn check_for_update_now(
    tsf_config: &ChewingTsfConfig,
    cfg: &mut CheckUpdateConfig,
) -> UpdateCheck {
    check(tsf_config, cfg, true)
}

fn check(tsf_config: &ChewingTsfConfig, cfg: &mut CheckUpdateConfig, force: bool) -> UpdateCheck {
    log::info!("Checking for update...");
    if let Err(error) = cfg.reload_if_needed() {
        log::error!("{}", error.report());
    }

    if cfg.current_update_info_url.is_empty() && !force {
        // If we don't know the current update status, then we skip the checks if
        // we just checked before.
        if !cfg.is_enabled(tsf_config) {
            log::info!("Check for update was disabled; abort");
            return UpdateCheck::Skipped;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .as_ref()
            .map(Duration::as_secs)
            .unwrap_or_default();
        if now.abs_diff(cfg.last_update_check_time) < 3600 {
            log::info!(
                "Current ts: {now}, last_update_check_time: {}",
                cfg.last_update_check_time
            );
            log::info!("Already checked updates in last one hour; abort");
            return UpdateCheck::Skipped;
        }
    }

    // Always clear update URL before a new check
    cfg.reset_current_update_info_url();

    if !cfg.is_enabled(tsf_config) {
        log::info!("Check for update was disabled; abort");
        if let Err(error) = cfg.save_file() {
            log::error!("{}", error.report());
        }
        return UpdateCheck::Skipped;
    }

    let dll_version = version::chewing_product_version();
    log::info!("Current version = {dll_version}");
    let mut result = UpdateCheck::UpToDate;
    match releases::fetch_releases() {
        Ok(releases) => 'check: {
            for rel in releases {
                if rel.channel == tsf_config.auto_check_update_channel
                    && version::version_gt(&rel.version, &dll_version)
                {
                    log::info!("Updates available: version {}", rel.version);
                    cfg.current_update_info_url = rel.url;
                    result = UpdateCheck::Available;
                    break 'check;
                }
            }
            // no new releases were found, clear update url
            log::info!("No new releases found");
            cfg.reset_current_update_info_url();
        }
        Err(error) => {
            log::error!("{}", error.report());
            cfg.reset_current_update_info_url();
            result = UpdateCheck::Failed;
        }
    }
    cfg.set_last_update_check_time();
    if let Err(error) = cfg.save_file() {
        log::error!("{}", error.report());
    }
    result
}

/// Only installers from this fork's GitHub releases are ever run.
const INSTALLER_PREFIX: &str =
    "https://github.com/luna61ouo/windows-chewing-tsf/releases/download/";

/// The installer (url, sha256) of a release newer than this build, if the list has one.
pub fn newer_installer(tsf_config: &ChewingTsfConfig) -> Option<(String, String)> {
    let dll_version = version::chewing_product_version();
    let releases = releases::fetch_releases().ok()?;
    releases
        .into_iter()
        .find(|rel| {
            rel.channel == tsf_config.auto_check_update_channel
                && version::version_gt(&rel.version, &dll_version)
                && rel.msi.starts_with(INSTALLER_PREFIX)
                && rel.sha256.len() == 64
                && rel.sha256.chars().all(|c| c.is_ascii_hexdigit())
        })
        .map(|rel| (rel.msi, rel.sha256))
}

const UPDATE_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
$title = '新酷音輸入法'
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $f = Join-Path $env:TEMP ('chewing-update-' + [guid]::NewGuid().ToString('N') + '.msi')
    Invoke-WebRequest -UseBasicParsing -Uri $env:CHEWING_MSI_URL -OutFile $f
    $h = (Get-FileHash -Algorithm SHA256 -Path $f).Hash
    if ($h -ne $env:CHEWING_MSI_SHA256.ToUpper()) {
        Remove-Item $f -ErrorAction SilentlyContinue
        [System.Windows.Forms.MessageBox]::Show('下載的安裝檔指紋不符，已取消更新。', $title) | Out-Null
        exit 1
    }
    $p = Start-Process msiexec.exe -ArgumentList @('/i', ('"' + $f + '"'), '/passive', '/norestart') -Verb RunAs -Wait -PassThru
    Remove-Item $f -ErrorAction SilentlyContinue
    if ($p.ExitCode -eq 0 -or $p.ExitCode -eq 3010) {
        [System.Windows.Forms.MessageBox]::Show('新酷音已更新完成。已經開著的程式要重新打開，才會用到新版。', $title) | Out-Null
    }
} catch {
    [System.Windows.Forms.MessageBox]::Show('更新沒有完成：' + $_.Exception.Message, $title) | Out-Null
}
"#;

/// Download the installer, check its SHA-256, then run it; Windows asks for permission.
pub fn start_installer_update(msi_url: &str, sha256: &str) -> std::io::Result<()> {
    use base64::Engine;
    use std::os::windows::process::CommandExt;
    let utf16: Vec<u8> = UPDATE_SCRIPT
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
            &encoded,
        ])
        .env("CHEWING_MSI_URL", msi_url)
        .env("CHEWING_MSI_SHA256", sha256)
        // CREATE_NO_WINDOW
        .creation_flags(0x0800_0000)
        .spawn()
        .map(|_| ())
}
