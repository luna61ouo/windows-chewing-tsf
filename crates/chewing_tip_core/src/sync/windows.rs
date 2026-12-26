// SPDX-License-Identifier: GPL-3.0-or-later

//! The parts of syncing that belong to Windows: where things are kept, the sign-in in the
//! credential manager, and being started without staying in memory.

use std::env;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::slice;

use chewing::SearchPath;
use tempfile::NamedTempFile;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Security::Credentials::{
    CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
    CredReadW, CredWriteW,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::{PCWSTR, PWSTR, w};
use windows_registry::CURRENT_USER;

use super::{Secret, Syncer};
use crate::config::{ChewingTsfConfig, Config, ConfigError};
use crate::shell::program_dir;
use crate::sync_health::{self, PROGRAM};

/// Arguments of the settings program that sync without opening a window.
pub const RUN_NOW: &str = sync_health::RUN_NOW;
pub const RUN_LATER: &str = "--sync-soon";

const AT_LOGON: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "LunaImeSync";

impl Syncer {
    pub fn on_this_computer() -> Result<Syncer, String> {
        let user_dir = SearchPath::from_env()
            .user_datadir()
            .ok_or("找不到使用者資料夾")?
            .to_path_buf();
        up_to_date_settings().map_err(|e| format!("設定檔讀不懂，先不同步：{e}"))?;
        let dir = env::var_os("LOCALAPPDATA").ok_or("找不到 LOCALAPPDATA 資料夾")?;
        Ok(Syncer::new(
            user_dir,
            |table| table.clone().try_into::<ChewingTsfConfig>().is_ok(),
            PathBuf::from(dir).join("LunaIME"),
            env::var("COMPUTERNAME").unwrap_or_else(|_| "這台電腦".into()),
            Box::new(CredentialManager),
        ))
    }
}

/// Settings are compared one by one, so the ones in an old file, or still in the registry,
/// first have to be in the form where each means the same as on other computers.
fn up_to_date_settings() -> Result<(), ConfigError> {
    if !Config::has_config_file()? {
        return Config::from_reg().unwrap_or_default().save_file();
    }
    match Config::is_current_format()? {
        true => Ok(()),
        false => Config::from_file()?.save_file(),
    }
}

struct CredentialManager;

const TARGET: PCWSTR = w!("LunaIME/GitHub");

impl Secret for CredentialManager {
    fn load(&self) -> Option<String> {
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: on success `found` points to one credential, freed below.
        unsafe {
            CredReadW(TARGET, CRED_TYPE_GENERIC, None, &mut found).ok()?;
            let blob = &*found;
            let bytes = match blob.CredentialBlob.is_null() {
                true => vec![],
                false => {
                    slice::from_raw_parts(blob.CredentialBlob, blob.CredentialBlobSize as usize)
                        .to_vec()
                }
            };
            CredFree(found.cast());
            String::from_utf8(bytes).ok()
        }
    }

    fn save(&self, secret: &str) -> Result<(), String> {
        let mut bytes = secret.as_bytes().to_vec();
        let mut user: Vec<u16> = "GitHub\0".encode_utf16().collect();
        let credential = CREDENTIALW {
            Flags: CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(TARGET.0.cast_mut()),
            Comment: PWSTR::null(),
            LastWritten: FILETIME::default(),
            CredentialBlobSize: bytes.len() as u32,
            CredentialBlob: bytes.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: PWSTR::null(),
            UserName: PWSTR(user.as_mut_ptr()),
        };
        // SAFETY: every pointer lives until the call returns, and it only reads them.
        unsafe { CredWriteW(&credential, 0) }
            .map_err(|e| format!("Windows 不讓我們保存登入資料：{e}"))
    }

    fn clear(&self) {
        // SAFETY: a constant name. Not being there is fine.
        let _ = unsafe { CredDeleteW(TARGET, CRED_TYPE_GENERIC, None) };
    }
}

fn program() -> Result<PathBuf, String> {
    Ok(program_dir().map_err(|e| e.to_string())?.join(PROGRAM))
}

/// Call after the user saved settings or words. Does not wait for the sync.
pub fn saved_something() {
    let start = || -> Result<(), String> {
        if !Syncer::on_this_computer()?.is_set_up() {
            return Ok(());
        }
        Command::new(program()?)
            .arg(RUN_LATER)
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(())
    };
    if let Err(e) = start() {
        log::error!("cannot start syncing: {e}");
    }
}

/// Every hour and at sign-in Windows starts the program, which syncs and ends. Nothing
/// stays running, so updating the input method never finds its file in use.
pub fn run_in_background(on: bool) -> Result<(), String> {
    let run = CURRENT_USER.create(AT_LOGON).map_err(|e| e.to_string())?;
    if !on {
        let _ = run.remove_value(NAME);
        return schtasks(&["/delete", "/f", "/tn", NAME]);
    }
    let program = program()?.display().to_string();
    run.set_string(NAME, format!("\"{program}\" {RUN_NOW}"))
        .map_err(|e| e.to_string())?;
    let file = NamedTempFile::with_suffix(".xml").map_err(|e| e.to_string())?;
    let task: Vec<u8> = [0xFEFF]
        .into_iter()
        .chain(hourly(&program).encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(&file, task).map_err(|e| e.to_string())?;
    // Closed first: schtasks does not read a file that someone could still write to.
    let file = file.into_temp_path();
    let path = file.display().to_string();
    schtasks(&["/create", "/f", "/tn", NAME, "/xml", &path])
}

/// Puts back what is missing, e.g. when setting it up failed or something cleaned it away.
pub fn keep_running_in_background() -> Result<(), String> {
    match schtasks(&["/query", "/tn", NAME]) {
        Ok(()) => Ok(()),
        Err(_) => run_in_background(true),
    }
}

fn schtasks(args: &[&str]) -> Result<(), String> {
    let done = Command::new("schtasks.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .map_err(|e| e.to_string())?;
    match done.status.success() {
        true => Ok(()),
        false => Err(format!("schtasks {}", done.status)),
    }
}

/// A plain interval rather than a sign-in trigger: that one needs an administrator.
fn hourly(program: &str) -> String {
    let program = program.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>露娜輸入法：每小時同步一次設定與字庫。在設定視窗的「同步」解除綁定就會移除。</Description></RegistrationInfo>
  <Triggers>
    <TimeTrigger>
      <StartBoundary>2026-01-01T00:00:00</StartBoundary>
      <Repetition><Interval>PT1H</Interval></Repetition>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author"><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>true</RunOnlyIfNetworkAvailable>
    <ExecutionTimeLimit>PT10M</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Author">
    <Exec><Command>{program}</Command><Arguments>{RUN_NOW}</Arguments></Exec>
  </Actions>
</Task>"#
    )
}
