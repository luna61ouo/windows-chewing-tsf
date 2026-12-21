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
