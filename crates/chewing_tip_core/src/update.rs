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

/// A newer release this build can download and install by itself.
pub struct UpdateOffer {
    pub current_version: String,
    pub version: String,
    pub msi: String,
    pub sha256: String,
    /// What changed, one item per line (may be empty).
    pub notes: String,
}

/// The newest release above this build that has a verifiable installer, if any.
pub fn newer_installer(tsf_config: &ChewingTsfConfig) -> Option<UpdateOffer> {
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
        .map(|rel| UpdateOffer {
            current_version: dll_version
                .strip_suffix(".0")
                .unwrap_or(&dll_version)
                .to_string(),
            version: rel.version,
            msi: rel.msi,
            sha256: rel.sha256,
            notes: rel
                .notes
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
        })
}

const UPDATE_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
$title = '新酷音輸入法'
$ver = $env:CHEWING_NEW_VERSION
function Show-Msg($text, $icon) {
    [System.Windows.Forms.MessageBox]::Show($text, $title, [System.Windows.Forms.MessageBoxButtons]::OK, $icon,
        [System.Windows.Forms.MessageBoxDefaultButton]::Button1,
        [System.Windows.Forms.MessageBoxOptions]::DefaultDesktopOnly) | Out-Null
}
$f = Join-Path $env:TEMP ('chewing-update-' + [guid]::NewGuid().ToString('N') + '.msi')
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    # Download with a visible progress window and a cancel button.
    $st = @{ state = 'running'; err = '' }
    $form = New-Object System.Windows.Forms.Form
    $form.Text = $title + ' 更新'
    $form.ClientSize = New-Object System.Drawing.Size(400, 112)
    $form.FormBorderStyle = [System.Windows.Forms.FormBorderStyle]::FixedDialog
    $form.MaximizeBox = $false
    $form.MinimizeBox = $false
    $form.StartPosition = [System.Windows.Forms.FormStartPosition]::CenterScreen
    $form.TopMost = $true
    $form.Font = New-Object System.Drawing.Font('Microsoft JhengHei UI', 9)
    $label = New-Object System.Windows.Forms.Label
    $label.SetBounds(16, 14, 368, 20)
    $label.Text = "正在下載新版本 $ver …"
    $bar = New-Object System.Windows.Forms.ProgressBar
    $bar.SetBounds(16, 40, 368, 18)
    $cancel = New-Object System.Windows.Forms.Button
    $cancel.SetBounds(304, 74, 80, 28)
    $cancel.Text = '取消'
    $form.Controls.AddRange(@($label, $bar, $cancel))
    $wc = New-Object System.Net.WebClient
    $wc.add_DownloadProgressChanged({
        param($s, $e)
        # Set past the value and back, so Windows draws it at once instead of animating behind.
        $v = [Math]::Min(100, [Math]::Max(0, $e.ProgressPercentage))
        if ($v -lt 100) { $bar.Value = $v + 1; $bar.Value = $v } else { $bar.Value = 100; $bar.Value = 99; $bar.Value = 100 }
        $label.Text = "正在下載新版本 $ver … $($e.ProgressPercentage)%"
    })
    $wc.add_DownloadFileCompleted({
        param($s, $e)
        if ($e.Cancelled) { $st.state = 'cancelled' }
        elseif ($e.Error) { $st.state = 'failed'; $st.err = $e.Error.Message }
        else { $st.state = 'done'; $label.Text = '下載完成，正在核對檔案…'; $form.Refresh() }
        $form.Close()
    })
    $cancel.add_Click({ $cancel.Enabled = $false; $label.Text = '正在取消…'; $wc.CancelAsync() })
    $form.add_FormClosing({
        param($s, $e)
        if ($st.state -eq 'running') { $e.Cancel = $true; $wc.CancelAsync() }
    })
    $form.add_Shown({ $form.Activate(); $wc.DownloadFileAsync([Uri]$env:CHEWING_MSI_URL, $f) })
    [void]$form.ShowDialog()
    $form.Dispose()
    if ($st.state -eq 'cancelled') { Remove-Item $f -ErrorAction SilentlyContinue; exit 0 }
    if ($st.state -ne 'done') { throw ('下載失敗：' + $st.err) }

    $h = (Get-FileHash -Algorithm SHA256 -Path $f).Hash
    if ($h -ne $env:CHEWING_MSI_SHA256.ToUpper()) {
        Remove-Item $f -ErrorAction SilentlyContinue
        Show-Msg '下載的安裝檔跟發佈的指紋不符，為了安全已取消更新。' ([System.Windows.Forms.MessageBoxIcon]::Warning)
        exit 1
    }
    try {
        $p = Start-Process msiexec.exe -ArgumentList @('/i', ('"' + $f + '"'), '/passive', '/norestart') -Verb RunAs -Wait -PassThru
    } catch {
        Remove-Item $f -ErrorAction SilentlyContinue
        Show-Msg '沒有允許變更，已取消更新。' ([System.Windows.Forms.MessageBoxIcon]::Information)
        exit 0
    }
    switch ($p.ExitCode) {
        { $_ -in 0, 3010 } {
            Show-Msg "已更新到 $ver。`n`n已經開著的程式要關掉重開，才會用到新版。" ([System.Windows.Forms.MessageBoxIcon]::Information)
        }
        1602 { Show-Msg '已取消更新。' ([System.Windows.Forms.MessageBoxIcon]::Information) }
        default { Show-Msg "安裝程式回傳代碼 $($p.ExitCode)，更新可能沒有完成。" ([System.Windows.Forms.MessageBoxIcon]::Warning) }
    }
} catch {
    Show-Msg ('更新沒有完成：' + $_.Exception.Message) ([System.Windows.Forms.MessageBoxIcon]::Warning)
} finally {
    Remove-Item $f -ErrorAction SilentlyContinue
}
"#;

/// Download the installer (with a progress window), check its SHA-256, then run it;
/// Windows asks for permission. Call only after the user agreed to update.
pub fn start_installer_update(offer: &UpdateOffer) -> std::io::Result<()> {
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
        .env("CHEWING_MSI_URL", &offer.msi)
        .env("CHEWING_MSI_SHA256", &offer.sha256)
        .env("CHEWING_NEW_VERSION", &offer.version)
        // CREATE_NO_WINDOW
        .creation_flags(0x0800_0000)
        .spawn()
        .map(|_| ())
}
