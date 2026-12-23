// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Kan-Ru Chen

use std::{
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

use clap::Parser;
use windows::{
    Win32::{
        Globalization::*,
        System::Com::*,
        UI::{Input::KeyboardAndMouse::HKL, TextServices::*},
    },
    core::*,
};
use windows_registry::{CLASSES_ROOT, CURRENT_USER, LOCAL_MACHINE};

// https://learn.microsoft.com/en-us/windows/win32/tsf/installlayoutortip
windows::core::link!("input.dll" "system" fn InstallLayoutOrTip(psz: *const u16, dwFlags: u32));
const ILOT_INSTALL: u32 = 0x00000000;
const ILOT_UNINSTALL: u32 = 0x00000001;
const ILOT_DEFPROFILE: u32 = 0x00000002;

const CHEWING_TSF_CLSID: GUID = GUID::from_u128(0xCC4E1715_A0EC_4108_B4D4_7FCADCDF84E6);
const CHEWING_ZH_TW_PROFILE_GUID: GUID = GUID::from_u128(0x50C6F4FD_5C73_4044_A54C_38330575961C);
const CHEWING_ZH_CN_PROFILE_GUID: GUID = GUID::from_u128(0x4094A7FF_F82A_40E3_8C9C_1E6E1262F9D8);
const CHEWING_TIP_DESC: PCWSTR =
    w!("0x0404:{CC4E1715-A0EC-4108-B4D4-7FCADCDF84E6}{50C6F4FD-5C73-4044-A54C-38330575961C}");

// Our builds before the rename (26.12.788 to 26.12.813) used 新酷音's identity.
// The installer removes them, but their entry stays in the user's input method
// list, and it may have been the default. Only touched when that identity is no
// longer registered, so an installed official 新酷音 is left alone.
const OLD_FORK_CLSID: &str = "13F2EF08-575C-4D8C-88E0-F67BB8052B84";
const OLD_FORK_CLSID_KEY: &str = r"CLSID\{13F2EF08-575C-4D8C-88E0-F67BB8052B84}";
const OLD_FORK_ZH_TW_ENTRY: &str =
    "0404:{13F2EF08-575C-4D8C-88E0-F67BB8052B84}{CE45F71D-CE79-41D1-967D-640B65A380E3}";
const OLD_FORK_ZH_TW_DESC: PCWSTR =
    w!("0x0404:{13F2EF08-575C-4D8C-88E0-F67BB8052B84}{CE45F71D-CE79-41D1-967D-640B65A380E3}");
const USER_PROFILE_KEY: &str = r"Control Panel\International\User Profile";
const CHEWING_ZH_TW_ENTRY: &str =
    "0404:{CC4E1715-A0EC-4108-B4D4-7FCADCDF84E6}{50C6F4FD-5C73-4044-A54C-38330575961C}";

const CATEGORIES: [GUID; 7] = [
    GUID_TFCAT_TIP_KEYBOARD,
    GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
    GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
    GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
    GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
    GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
    GUID_TFCAT_TIPCAP_COMLESS,
];

fn register(icon_path: &Path) -> Result<()> {
    println!("註冊露娜輸入法");
    unsafe {
        let input_processor_profile_mgr: ITfInputProcessorProfileMgr =
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?;

        let pw_icon_path = icon_path.as_os_str().encode_wide().collect::<Vec<_>>();

        // Register for zh_TW
        let mut lcid = LocaleNameToLCID(w!("zh-TW"), 0);
        if matches!(lcid, 0 | 0x0C00 | 0x1000) {
            lcid = 0x404;
        }
        input_processor_profile_mgr.RegisterProfile(
            &CHEWING_TSF_CLSID,
            lcid as u16,
            &CHEWING_ZH_TW_PROFILE_GUID,
            w!("露娜輸入法").as_wide(),
            &pw_icon_path,
            0,
            HKL::default(),
            0,
            false,
            0,
        )?;
        // Register for zh_CN
        let mut lcid = LocaleNameToLCID(w!("zh-CN"), 0);
        if matches!(lcid, 0 | 0x0C00 | 0x1000) {
            lcid = 0x804;
        }
        input_processor_profile_mgr.RegisterProfile(
            &CHEWING_TSF_CLSID,
            lcid as u16,
            &CHEWING_ZH_CN_PROFILE_GUID,
            w!("露娜输入法").as_wide(),
            &pw_icon_path,
            0,
            HKL::default(),
            0,
            false,
            0,
        )?;

        let category_manager: ITfCategoryMgr =
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)?;
        for tfcat in &CATEGORIES {
            category_manager.RegisterCategory(&CHEWING_TSF_CLSID, tfcat, &CHEWING_TSF_CLSID)?;
        }
    }

    if option_env!("CHEWING_BUILD_TYPE").is_some_and(|t| t == "nightly") {
        // Enable user-mode minidump for debug build
        if let Err(error) = LOCAL_MACHINE
            .create("SOFTWARE\\Microsoft\\Windows\\Windows Error Reporting\\LocalDumps")
        {
            println!("Error: unable to enable user-mode minidump: {error}");
        }
    }
    Ok(())
}

fn unregister() -> Result<()> {
    println!("取消註冊露娜輸入法");
    unsafe {
        let input_processor_profile_mgr: ITfInputProcessorProfileMgr =
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?;

        let category_manager: ITfCategoryMgr =
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)?;
        for tfcat in &CATEGORIES {
            if let Err(error) =
                category_manager.UnregisterCategory(&CHEWING_TSF_CLSID, tfcat, &CHEWING_TSF_CLSID)
            {
                println!("Failed to unregister category {tfcat:?}: {error}");
            }
        }

        // Unregister zh_TW profile
        let mut lcid = LocaleNameToLCID(w!("zh-TW"), 0);
        if matches!(lcid, 0 | 0x0C00 | 0x1000) {
            lcid = 0x404;
        }
        input_processor_profile_mgr.UnregisterProfile(
            &CHEWING_TSF_CLSID,
            lcid as u16,
            &CHEWING_ZH_TW_PROFILE_GUID,
            0,
        )?;
        // Unregister zh_CN profile
        let mut lcid = LocaleNameToLCID(w!("zh-CN"), 0);
        if matches!(lcid, 0 | 0x0C00 | 0x1000) {
            lcid = 0x804;
        }
        input_processor_profile_mgr.UnregisterProfile(
            &CHEWING_TSF_CLSID,
            lcid as u16,
            &CHEWING_ZH_CN_PROFILE_GUID,
            0,
        )?;
    }

    Ok(())
}

fn enable() {
    println!("啟用露娜輸入法");
    let migrating =
        CLASSES_ROOT.open(OLD_FORK_CLSID_KEY).is_err() && !old_fork_entries().is_empty();
    unsafe {
        let flags = if migrating {
            ILOT_INSTALL | ILOT_DEFPROFILE
        } else {
            ILOT_INSTALL
        };
        InstallLayoutOrTip(CHEWING_TIP_DESC.as_ptr(), flags);
    }
    if migrating {
        println!("移除舊版（新酷音身分）留在輸入法清單裡的項目");
        unsafe {
            InstallLayoutOrTip(OLD_FORK_ZH_TW_DESC.as_ptr(), ILOT_UNINSTALL);
        }
        // ILOT_DEFPROFILE leaves an explicit default (進階鍵盤設定) alone, and it
        // may still name the old entry, which makes new windows start in English.
        if let Ok(key) = CURRENT_USER.options().read().write().open(USER_PROFILE_KEY)
            && key
                .get_string("InputMethodOverride")
                .is_ok_and(|v| v.to_ascii_uppercase().contains(OLD_FORK_CLSID))
        {
            let _ = key.set_string("InputMethodOverride", CHEWING_ZH_TW_ENTRY);
        }
        // InstallLayoutOrTip may ignore a profile that is no longer registered.
        for lang in old_fork_entries() {
            let path = format!("{}\\{}", USER_PROFILE_KEY, lang);
            if let Ok(key) = CURRENT_USER.options().read().write().open(&path) {
                let _ = key.remove_value(OLD_FORK_ZH_TW_ENTRY);
            }
        }
    }
}

/// Languages in the user's input method list that still carry the old entry.
fn old_fork_entries() -> Vec<String> {
    let mut found = Vec::new();
    let Ok(root) = CURRENT_USER.open(USER_PROFILE_KEY) else {
        return found;
    };
    let Ok(langs) = root.keys() else {
        return found;
    };
    for lang in langs {
        if let Ok(key) = root.open(&lang)
            && key.get_u32(OLD_FORK_ZH_TW_ENTRY).is_ok()
        {
            found.push(lang);
        }
    }
    found
}

fn disable() {
    // Don't uninstall the layout for now. If the last layout of a language is
    // uninstalled then Windows changes the system locale to English or another
    // available language.
    //
    // Ref: https://codeberg.org/chewing/windows-chewing-tsf/issues/553
    //
    // unsafe {
    //     InstallLayoutOrTip(CHEWING_TIP_DESC.as_ptr(), ILOT_UNINSTALL);
    // }

    // Put there by chewing_tip_core::sync when the user turned syncing on.
    const BACKGROUND_SYNC: &str = "LunaImeSync";
    if let Ok(key) = CURRENT_USER
        .options()
        .read()
        .write()
        .open(r"Software\Microsoft\Windows\CurrentVersion\Run")
        && key.remove_value(BACKGROUND_SYNC).is_ok()
    {
        let _ = Command::new("schtasks.exe")
            .args(["/delete", "/f", "/tn", BACKGROUND_SYNC])
            .status();
    }
}

/// TSF registration helper for the Chewing IME
#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    /// 註冊輸入法
    #[arg(short = 'r')]
    icon_path: Option<PathBuf>,
    /// 立即啟用輸入法
    #[arg(short = 'i')]
    enable: bool,
    /// 立即停用輸入法
    #[arg(short = 'd')]
    disable: bool,
    /// 取消註冊
    #[arg(short = 'u')]
    unregister: bool,
}

fn main() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;

        let args = Args::parse();

        if let Some(icon_path) = args.icon_path {
            register(&icon_path)?;
        } else if args.enable {
            enable();
        } else if args.disable {
            disable();
        } else if args.unregister
            && let Err(err) = unregister()
        {
            println!("警告：無法解除輸入法註冊，反安裝可能無法正常完成。");
            println!("錯誤訊息：{:?}", err);
        }
    }

    Ok(())
}
