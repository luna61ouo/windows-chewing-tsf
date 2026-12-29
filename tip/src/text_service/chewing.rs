// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Kan-Ru Chen

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem;
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use chewing::editor::zhuyin_layout::{self, KeyboardLayoutCompat, SyllableEditor};
use chewing::editor::{
    CharacterForm, ConversionEngineKind, Editor, EditorKeyBehavior, LanguageMode,
    UserPhraseAddDirection,
};
use chewing::input::keycode::Keycode;
use chewing::input::keymap::{
    DVORAK_MAP, INVERTED_COLEMAK_DH_ANSI_MAP, INVERTED_COLEMAK_DH_ORTH_MAP, INVERTED_COLEMAK_MAP,
    INVERTED_DVORAK_MAP, INVERTED_QGMLWY_MAP, INVERTED_WORKMAN_MAP,
};
use chewing::input::keysym::{Keysym, SYM_CAPSLOCK, SYM_LEFTSHIFT, SYM_RIGHTSHIFT, SYM_SPACE};
use chewing::input::{KeyState, KeyboardEvent, keycode, keysym};
use chewing::zhuyin::Syllable;
use chewing::input::keymap::{QWERTY_MAP, map_ascii};
use chewing_tip_core::config::{ChewingTsfConfig, Config, ConfigError, in_msix};
use chewing_tip_core::english_words;

use super::learn::{self, Learned};
use super::mixed::{MixedAction, MixedComposer};
use chewing_tip_core::shell::{migrate_user_dir, open_url, should_migrate_user_dir};
use chewing_tip_core::sync_health::{Health, check_this_computer};
use chewing_tip_core::typeable::typeable;
use log::{debug, error, info};
use scoped_error::impl_context_error;
use scoped_error::{ErrorExt, expect_error};
use windows::Win32::Foundation::{GetLastError, HINSTANCE, POINT, RECT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::TextServices::{
    GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED,
    GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, GUID_LBI_INPUTMODE, ITfCompartmentMgr, ITfCompositionSink,
    ITfContext, TF_ATTR_INPUT, TF_DISPLAYATTRIBUTE, TF_ES_ASYNC, TF_ES_READ, TF_ES_READWRITE,
    TF_ES_SYNC, TF_LBI_STYLE_BTN_BUTTON, TF_LBI_STYLE_BTN_MENU, TF_LS_DOT, TF_LS_SOLID,
    TF_SD_READONLY,
};
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfLangBarItemButton, ITfLangBarItemMgr, ITfThreadMgr,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CheckMenuItem, EnableMenuItem, GetCursorPos, HICON, HMENU, MB_ICONWARNING, MF_CHECKED,
    MF_ENABLED, MF_GRAYED, MF_UNCHECKED, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_LEFTBUTTON,
    TPM_NONOTIFY, TPM_RETURNCMD, TrackPopupMenu,
};
use windows_core::{ComObject, ComObjectInner, GUID, HSTRING, Interface};
use zhconv::{Variant, zhconv};

use super::CommandType;
use super::GUID_INPUT_DISPLAY_ATTRIBUTE_1;
use super::GUID_INPUT_DISPLAY_ATTRIBUTE_2;
use super::display_attribute::register_display_attribute;
use super::edit_session::InsertText;
use super::edit_session::{
    CompositionRect, EndComposition, SelectionRect, SetCompositionString,
};
use super::key_event::SystemKeyboardEvent;
use super::lang_bar::LangBarButton;
use super::menu::Menu;
use super::resources::*;
use super::theme::{ThemeDetector, WindowsTheme};
use super::ui_elements::{CandidateList, FilterKeyResult, Model, Notification, NotificationModel};
use super::user_files::UserFiles;
use crate::com::G_HINSTANCE;
use crate::keybind::Keybinding;
use crate::text_service::TextService;
use crate::text_service::edit_session::request_edit_session;
use crate::text_service::icons::LangIconSet;
use crate::text_service::key_event::{KeymapOp, SimulatedKeyboard};
use crate::text_service::lang_bar::LangBarFactory;
use crate::ui::gfx::color_s;

const GUID_MODE_BUTTON: GUID = GUID::from_u128(0xC2D03ABC_0CCF_4D0D_997F_D9E501019968);
const GUID_SHAPE_TYPE_BUTTON: GUID = GUID::from_u128(0x581A0C42_97B7_4871_AD32_366D4293C9D2);
const GUID_SETTINGS_BUTTON: GUID = GUID::from_u128(0x9EDBF4F4_5A89_4964_AEF0_A297B611EA16);

pub(crate) const CLSID_TEXT_SERVICE: GUID = GUID::from_u128(0xCC4E1715_A0EC_4108_B4D4_7FCADCDF84E6);

impl_context_error!(TsfError);

const SEL_KEYS: [&str; 6] = [
    "1234567890",
    "asdfghjkl;",
    "asdfzxcv89",
    "asdfjkl789",
    "aoeuhtn789",
    "1234qweras",
];

#[derive(Debug)]
enum ShiftKeyState {
    Down(Instant),
    Consumed,
    Up,
}

impl ShiftKeyState {
    fn release(&mut self) -> Option<Duration> {
        let duration = match self {
            ShiftKeyState::Down(instant) => Some(instant.elapsed()),
            ShiftKeyState::Consumed | ShiftKeyState::Up => None,
        };
        *self = ShiftKeyState::Up;
        duration
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TsfLangMode {
    Chinese,
    English,
    DisabledChinese,
    DisabledEnglish,
}

impl TsfLangMode {
    fn is_disabled(&self) -> bool {
        matches!(
            self,
            TsfLangMode::DisabledChinese | TsfLangMode::DisabledEnglish
        )
    }
}

impl From<TsfLangMode> for LanguageMode {
    fn from(value: TsfLangMode) -> Self {
        match value {
            TsfLangMode::Chinese => LanguageMode::Chinese,
            TsfLangMode::English => LanguageMode::English,
            TsfLangMode::DisabledChinese => LanguageMode::Chinese,
            TsfLangMode::DisabledEnglish => LanguageMode::English,
        }
    }
}

impl PartialEq<LanguageMode> for TsfLangMode {
    fn eq(&self, other: &LanguageMode) -> bool {
        matches!(
            (self, other),
            (TsfLangMode::Chinese, LanguageMode::Chinese)
                | (TsfLangMode::English, LanguageMode::English)
        )
    }
}

pub(super) struct CompositionString {
    pub(super) commit: String,
    pub(super) preedit: String,
    pub(super) segments: Vec<(usize, usize)>,
    pub(super) cursor: usize,
}

pub(super) struct ChewingTextService {
    thread_mgr: ITfThreadMgr,
    tid: u32,
    input_da_atom: [VARIANT; 2],
    _menu: Menu,
    popup_menu: HMENU,
    lang_icons: LangIconSet,
    lang_bar_buttons: Vec<ITfLangBarItemButton>,
    composition_sink: ITfCompositionSink,

    switch_lang_button: ComObject<LangBarButton>,
    switch_shape_button: ComObject<LangBarButton>,
    ime_mode_button: ComObject<LangBarButton>,

    lang_mode: Cell<TsfLangMode>,
    pending_lang_mode_change: Cell<bool>,

    has_focus: bool,
    output_simp_chinese: bool,
    lshift_key_state: ShiftKeyState,
    rshift_key_state: ShiftKeyState,
    cfg: Config,
    kbtype: KeyboardLayoutCompat,
    keymap: KeymapOp,
    keybindings: Vec<Keybinding>,
    chewing_editor: Editor,
    notification: Option<ComObject<Notification>>,
    /// 混打時打字位置下方的注音小框（MS 智慧輸入法式）
    mixed_hint: Option<ComObject<Notification>>,
    /// Bumped whenever the hint is hidden, so a queued re-placement does not show it again.
    mixed_hint_gen: Rc<Cell<u64>>,
    sync_health: Health,
    sync_checked: Option<Instant>,
    candidate_list: Option<ComObject<CandidateList>>,
    composition: Rc<RefCell<Option<ITfComposition>>>,
    pending_edit: Weak<RefCell<Option<CompositionString>>>,
    /// 中英混打的英文緩衝區（enable_mixed_input）
    mixed: MixedComposer,
    /// 上次混打轉完中文時的組字區（游標、內容）；不一樣了就表示那些字被動過
    mixed_mark: (usize, String),
    /// exp_learn_english_words: characters being composed that swallowed English
    eaten_english: learn::Watcher,
    /// When the last one of them was deleted.
    last_eaten: Option<Instant>,
    /// 按了 ` 正在等下一個鍵（ms_style_symbols）
    grave_pending: bool,
    /// Next " gives the closing “”” (otherwise the opening “““).
    dquote_open: bool,
    /// Same for ' (‘ ’).
    squote_open: bool,
    /// The word files as they were when chewing_editor was built.
    user_files: UserFiles,
}

impl ChewingTextService {
    pub(super) fn new(
        thread_mgr: ITfThreadMgr,
        tid: u32,
        ts: ComObject<TextService>,
    ) -> Result<ChewingTextService> {
        let da = TF_DISPLAYATTRIBUTE {
            lsStyle: TF_LS_DOT,
            bAttr: TF_ATTR_INPUT,
            ..Default::default()
        };
        let input_da_atom_1 = register_display_attribute(&GUID_INPUT_DISPLAY_ATTRIBUTE_1, da)?;
        let da = TF_DISPLAYATTRIBUTE {
            lsStyle: TF_LS_SOLID,
            bAttr: TF_ATTR_INPUT,
            ..Default::default()
        };
        let input_da_atom_2 = register_display_attribute(&GUID_INPUT_DISPLAY_ATTRIBUTE_2, da)?;

        let g_hinstance = HINSTANCE(G_HINSTANCE.load(Ordering::Relaxed) as *mut c_void);
        let menu = Menu::load(g_hinstance, IDR_MENU);

        CandidateList::window_register_class(g_hinstance);
        Notification::window_register_class(g_hinstance);

        let lang_bar_item_mgr: ITfLangBarItemMgr = thread_mgr.cast()?;
        info!("Detected theme info: {:?}", ThemeDetector::get_theme_info());

        // Create a small factory to reduce repetition when creating the langbar buttons.
        let popup_menu = menu.sub_menu(0);
        let factory = LangBarFactory::new(
            g_hinstance,
            lang_bar_item_mgr.clone(),
            thread_mgr.clone(),
            popup_menu,
        );

        let switch_lang_button = factory.create_button(
            GUID_MODE_BUTTON,
            TF_LBI_STYLE_BTN_BUTTON,
            IDS_SWITCH_LANG,
            IDI_CHI,
            HMENU::default(),
            ID_SWITCH_LANG,
        )?;

        info!("Add language bar buttons to toggle full shape/half shape modes");
        let switch_shape_button = factory.create_button(
            GUID_SHAPE_TYPE_BUTTON,
            TF_LBI_STYLE_BTN_BUTTON,
            IDS_SWITCH_SHAPE,
            IDI_HALF_SHAPE,
            HMENU::default(),
            ID_SWITCH_SHAPE,
        )?;

        info!("Add button for settings and others, may open a popup menu");
        let settings_button = factory.create_button(
            GUID_SETTINGS_BUTTON,
            TF_LBI_STYLE_BTN_MENU,
            IDS_SETTINGS,
            IDI_CONFIG,
            popup_menu,
            0,
        )?;

        // Windows 8 systray IME mode icon
        info!("Add systray IME mode icon to switch Chinese/English modes");
        let ime_mode_button = factory.create_button(
            GUID_LBI_INPUTMODE,
            TF_LBI_STYLE_BTN_BUTTON,
            IDS_SWITCH_LANG,
            IDI_CHI,
            HMENU::default(),
            ID_MODE_ICON,
        )?;

        let lang_bar_buttons = vec![
            switch_lang_button.cast()?,
            switch_shape_button.cast()?,
            settings_button.cast()?,
            ime_mode_button.cast()?,
        ];

        if !in_msix() && should_migrate_user_dir() {
            migrate_user_dir()?;
        }

        Config::grant_sandbox_access();

        match Config::has_config_file() {
            Ok(false) => {
                let cfg = Config::from_reg().unwrap_or_else(|error| {
                    error!("unable to load config: {}", error.report());
                    Config::default()
                });
                if let Err(error) = cfg.save_file() {
                    error!("unable to save config: {}", error.report());
                }
            }
            Ok(true) => {}
            Err(error) => {
                error!("unable to check config file: {}", error.report());
            }
        }

        let mut cfg = Config::from_file().unwrap_or_else(|error| {
            error!("unable to load config: {}", error.report());
            Config::default()
        });

        chewing_tip_core::update::check_for_update(&cfg.chewing_tsf, &mut cfg.update_config);

        // Initialize a temp editor, this will be replaced in init_chewing_context.
        let editor = Editor::chewing(None, None)?;

        let mut cts = ChewingTextService {
            thread_mgr,
            tid,
            composition_sink: ts.cast()?,
            input_da_atom: [input_da_atom_1, input_da_atom_2],
            _menu: menu,
            popup_menu,
            lang_icons: LangIconSet::load(),
            lang_mode: Cell::new(TsfLangMode::English),
            has_focus: true,
            output_simp_chinese: Default::default(),
            lshift_key_state: ShiftKeyState::Up,
            rshift_key_state: ShiftKeyState::Up,
            cfg,
            kbtype: KeyboardLayoutCompat::Default,
            keymap: KeymapOp::None,
            keybindings: vec![],
            chewing_editor: editor,
            lang_bar_buttons,
            switch_lang_button,
            switch_shape_button,
            ime_mode_button,
            notification: Default::default(),
            candidate_list: Default::default(),
            composition: Default::default(),
            pending_edit: Weak::new(),
            pending_lang_mode_change: Cell::new(false),
            mixed: Default::default(),
            mixed_mark: Default::default(),
            eaten_english: Default::default(),
            last_eaten: None,
            grave_pending: false,
            dquote_open: false,
            squote_open: false,
            user_files: Default::default(),
            mixed_hint: None,
            mixed_hint_gen: Default::default(),
            sync_health: Default::default(),
            sync_checked: None,
        };

        if let Err(error) = cts.init_openclose(tid) {
            error!("unable to initialize openclose: {error:#}");
        }

        if let Err(error) = cts.init_chewing_context() {
            error!("unable to initialize chewing: {error:#}");
        }

        Ok(cts)
    }

    pub(super) fn deactivate(mut self) -> ITfThreadMgr {
        if let Ok(lang_bar_item_mgr) = self.thread_mgr.cast::<ITfLangBarItemMgr>() {
            for button in self.lang_bar_buttons.drain(0..) {
                if let Err(error) = unsafe { lang_bar_item_mgr.RemoveItem(&button) } {
                    error!("unable to remove lang bar item: {error}");
                }
            }
        }
        // TSF doc: The corresponding ITfTextInputProcessor::Deactivate
        // method that shuts down the text service must release all references
        // to the ptim parameter.
        self.thread_mgr
    }

    pub(super) fn on_kill_focus(&mut self, context: Option<ITfContext>) {
        debug!("on_kill_focus");
        self.has_focus = false;
        self.mixed.reset();
        self.grave_pending = false;
        if self.is_composing()
            && let Some(context) = context
        {
            self.end_composition(&context);
        }
        self.hide_candidates();
        self.hide_message();
        if let Some(n) = self.mixed_hint.take() {
            self.mixed_hint_gen.set(self.mixed_hint_gen.get() + 1);
            n.set_timer(Duration::ZERO);
            n.end_ui_element();
        }
    }

    pub(super) fn on_focus(&mut self) {
        debug!("on_focus");
        self.has_focus = true;
    }

    pub(super) fn on_thread_focus(&mut self) -> Result<()> {
        if let Err(error) = self.cfg.reload_if_needed() {
            error!("on_thread_focus: {}", error.report());
        }
        self.check_sync(false);
        self.apply_runtime_config()?;
        self.sync_lang_mode(true)?;
        Ok(())
    }

    fn is_context_mutable(&self, context: &ITfContext) -> Result<bool, TsfError> {
        expect_error("Failed to query ITfContext status", || {
            let status = unsafe { context.GetStatus()? };
            if status.dwDynamicFlags & TF_SD_READONLY != 0 {
                debug!("key not handled - readonly document");
                return Ok(false);
            }
            let compartment_mgr: ITfCompartmentMgr = context.cast()?;
            unsafe {
                let empty_context =
                    compartment_mgr.GetCompartment(&GUID_COMPARTMENT_EMPTYCONTEXT)?;
                let value = i32::try_from(&empty_context.GetValue()?)?;
                if value == 1 {
                    debug!("key not handled - empty context");
                    return Ok(false);
                }

                let disabled =
                    compartment_mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?;
                let value = i32::try_from(&disabled.GetValue()?)?;
                if value == 1 {
                    debug!("key not handled - keyboard disabled");
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }

    pub(super) fn on_test_keydown(
        &mut self,
        context: &ITfContext,
        ev: SystemKeyboardEvent,
    ) -> Result<bool> {
        // NB: self.lang_mode might have changed earlier
        self.chewing_editor
            .set_editor_options(|opt| opt.language_mode = self.lang_mode.get().into());

        let is_context_mutable = self.is_context_mutable(context)?;
        let evt = ev.to_keyboard_event(self.keymap);
        let simulate_english_layout = self.cfg.chewing_tsf.simulate_english_layout != 0;
        // Determine shift key state here, this might be our last chance seeing this key.
        if evt.ksym != SYM_LEFTSHIFT
            && evt.ksym != SYM_RIGHTSHIFT
            && evt.is_state_on(KeyState::Shift)
        {
            self.lshift_key_state = ShiftKeyState::Consumed;
            self.rshift_key_state = ShiftKeyState::Consumed;
        }
        debug!(
            evt:?,
            lshift_key_state:? = self.lshift_key_state,
            rshift_key_state:? = self.rshift_key_state;
            "on_test_keydown"
        );

        let mut shift_down = false;
        if evt.ksym == SYM_LEFTSHIFT
            && self.cfg.chewing_tsf.lshift_switches_lang()
            && matches!(self.lshift_key_state, ShiftKeyState::Up)
        {
            debug!("lshift_key_state = Down");
            self.lshift_key_state = ShiftKeyState::Down(Instant::now());
            shift_down = true;
        }
        if evt.ksym == SYM_RIGHTSHIFT
            && self.cfg.chewing_tsf.rshift_switches_lang()
            && matches!(self.rshift_key_state, ShiftKeyState::Up)
        {
            debug!("rshift_key_state = Down");
            self.rshift_key_state = ShiftKeyState::Down(Instant::now());
            shift_down = true;
        }
        // Step 2. handle any mode change related keydown
        //
        // Ignore all keys if keyboard is closed
        if self.lang_mode.get().is_disabled() {
            return Ok(false);
        }
        //
        // Step 2.1 handle switch lang with Shift
        //
        if shift_down {
            return Ok(false);
        }
        //
        // Step 2.2 handle any keybindings
        //
        if self.keybindings.iter().any(|kb| kb.matches(&evt)) {
            return Ok(true);
        }
        //
        // Step 2.3 ignore CapsLock if disabled
        if evt.ksym == SYM_CAPSLOCK && !self.cfg.chewing_tsf.enable_caps_lock {
            return Ok(false);
        }
        //
        // Step 3. ignore key events if the document is readonly or inactive
        //
        if !is_context_mutable {
            return Ok(false);
        }
        //
        // Step 4. ignore key events if they might be shortcut keys
        //
        if evt.is_state_on(KeyState::Alt) {
            // bypass IME. This might be a shortcut key used in the application
            debug!("key not handled - Alt modifier key was down");
            return Ok(false);
        }
        if evt.is_state_on(KeyState::Control) {
            // bypass IME. This might be a shortcut key used in the application
            if self.is_composing() && evt.ksym.is_digit() {
                // need to handle userphrase
                return Ok(true);
            } else if evt.is_state_on(KeyState::Shift)
                && self.cfg.chewing_tsf.easy_symbols_with_shift_ctrl
            {
                // need to handle easy symbol input
                return Ok(true);
            } else if self.ms_symbols_active() && self.ms_punct_char(&evt).is_some() {
                // Ctrl + punctuation -> full-width Chinese punctuation
                return Ok(true);
            } else {
                debug!("key not handled - Ctrl modifier key was down");
                return Ok(false);
            }
        }
        if self.cfg.chewing_tsf.enable_caps_lock
            && !self.cfg.chewing_tsf.lock_chinese_on_caps_lock
            && evt.ksym.is_unicode()
        {
            // need to handle case conversion
            return Ok(true);
        }
        if !self.is_composing() {
            let shape_mode = self.chewing_editor.editor_options().character_form;
            // don't do further handling in pure English + half shape mode
            if self.lang_mode.get() == LanguageMode::English
                && shape_mode == CharacterForm::Halfwidth
                && !simulate_english_layout
            {
                if evt.ksym == SYM_SPACE
                    && evt.is_state_on(KeyState::Shift)
                    && self.cfg.chewing_tsf.enable_fullwidth_toggle_key
                {
                    // need to handle fullwidth mode switch
                    return Ok(true);
                } else {
                    debug!("key not handled - in English mode");
                    return Ok(false);
                }
            }
            // No need to handle VK_SPACE when not composing and not fullshape mode
            // This make the space key available for other shortcuts
            if evt.ksym == SYM_SPACE
                && shape_mode != CharacterForm::Fullwidth
                && !evt.is_state_on(KeyState::Shift)
            {
                return Ok(false);
            }
            if !evt.ksym.is_unicode() {
                debug!("key not handled - key is not printable");
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn on_keydown(
        &mut self,
        context: &ITfContext,
        ev: SystemKeyboardEvent,
    ) -> Result<bool> {
        let mut changed = self.user_files.changed();
        if changed
            && !self.is_composing()
            && self.chewing_editor.is_empty()
            && self.mixed.is_empty()
        {
            if let Err(error) = self.reload_user_words() {
                error!("reload_user_words: {error:#}");
            }
            changed = false;
        }
        let handled = self.handle_keydown(context, ev);
        if !changed {
            // libchewing may have saved what it learned from this key: our own write.
            self.user_files.mark_seen();
        }
        self.check_sync(false);
        handled
    }

    /// Shows on the icon and in the menu when syncing needs the user. Cheap enough for
    /// every key: it looks once an hour, or once a minute while something is wrong.
    fn check_sync(&mut self, now: bool) {
        let every = match self.sync_health.watch {
            true => Duration::from_secs(60),
            false => Duration::from_secs(60 * 60),
        };
        if !now && self.sync_checked.is_some_and(|at| at.elapsed() < every) {
            return;
        }
        self.sync_checked = Some(Instant::now());
        let before = std::mem::replace(&mut self.sync_health, check_this_computer());
        if before.trouble != self.sync_health.trouble
            && let Err(error) = self.update_lang_buttons()
        {
            error!("unable to show the state of syncing: {error}");
        }
    }

    /// The first line of the menu, only there when needed.
    fn update_sync_menu(&self) {
        use windows::Win32::UI::WindowsAndMessaging::{
            DeleteMenu, InsertMenuW, MF_BYCOMMAND, MF_BYPOSITION, MF_STRING,
        };
        unsafe {
            let _ = DeleteMenu(self.popup_menu, ID_SYNC_TROUBLE, MF_BYCOMMAND);
            if let Some(trouble) = &self.sync_health.trouble {
                let label = HSTRING::from(format!("❗ {trouble}(&Y)"));
                let _ = InsertMenuW(
                    self.popup_menu,
                    0,
                    MF_BYPOSITION | MF_STRING,
                    ID_SYNC_TROUBLE as usize,
                    &label,
                );
            }
        }
    }

    fn handle_keydown(&mut self, context: &ITfContext, ev: SystemKeyboardEvent) -> Result<bool> {
        if !self.on_test_keydown(context, ev)? {
            return Ok(false);
        }
        let mut evt = ev.to_keyboard_event(self.keymap);
        debug!(evt:?; "on_keydown");

        if let Some(handled) = self.handle_symbol_keys(context, &evt)? {
            return Ok(handled);
        }
        if let Some(handled) = self.handle_mixed_input(context, &evt)? {
            return Ok(handled);
        }

        // Handle keybindings
        // FIXME: refactor this
        let mut text_action = None;
        if let Some(keybinding) = self.keybindings.iter().find(|kb| kb.matches(&evt)) {
            debug!("matched keybinding on action={}", keybinding.action);
            let mut handled = true;
            match keybinding.action.as_str() {
                "toggle_simplified_chinese" => {
                    self.toggle_simp_chinese()?;
                }
                "toggle_hsu_keyboard" => {
                    self.toggle_hsu_keyboard(context)?;
                }
                "text" => {
                    if !self.chewing_editor.is_empty() {
                        self.chewing_editor.commit()?;
                    }
                    text_action = Some(keybinding.param.clone());
                    handled = false;
                }
                act => {
                    if act.starts_with("selecting_") {
                        handled = false;
                    } else {
                        error!("Unsupported keybinding action: {act}");
                    }
                }
            }
            if handled {
                // FIXME: refactor this so candidate list is always updated before return
                if let Err(error) = self.update_candidates(context) {
                    error!("{}", error.report());
                }
                return Ok(true);
            }
        }

        if text_action.is_some() {
            // do nothing, handled later
        } else if evt.ksym.is_unicode() {
            let mut momentary_english_mode = false;
            let upper_case = if matches!(self.lang_mode.get(), TsfLangMode::Chinese) {
                // If shift is pressed, but we don't want to enter full shape symbols,
                // or easy_symbol_input is not enabled.
                if evt.is_state_on(KeyState::Shift)
                    && (!self.cfg.chewing_tsf.full_shape_symbols || evt.ksym.is_atoz())
                    && !self.cfg.chewing_tsf.easy_symbols_with_shift
                    && !(evt.is_state_on(KeyState::Control)
                        && self.cfg.chewing_tsf.easy_symbols_with_shift_ctrl)
                {
                    momentary_english_mode = true;
                    if self.cfg.chewing_tsf.upper_case_with_shift {
                        evt.is_state_on(KeyState::Shift)
                    } else {
                        !evt.is_state_on(KeyState::Shift)
                    }
                } else {
                    evt.is_state_on(KeyState::Shift)
                }
            } else {
                if self.cfg.chewing_tsf.enable_caps_lock {
                    evt.is_state_on(KeyState::Shift)
                } else {
                    evt.is_state_on(KeyState::Shift) ^ evt.is_state_on(KeyState::CapsLock)
                }
            };
            evt.ksym = if evt.ksym.is_ascii() {
                let code = evt.ksym.to_unicode();
                if upper_case {
                    Keysym::from(code.to_ascii_uppercase())
                } else {
                    Keysym::from(code.to_ascii_lowercase())
                }
            } else {
                evt.ksym
            };
            // HACK: convert sel_keys key to number key
            if self.chewing_editor.is_selecting() {
                evt = self.map_sel_key(evt);
            }
            if evt.ksym == SYM_SPACE && evt.is_state_on(KeyState::Shift) {
                // TODO: maybe this can be merged back to the default branch?
                self.chewing_editor.process_keyevent(evt);
            } else if self.lang_mode.get() == LanguageMode::English || momentary_english_mode {
                let old_lang_mode = self.chewing_editor.editor_options().language_mode;
                self.chewing_editor
                    .set_editor_options(|opt| opt.language_mode = LanguageMode::English);
                self.chewing_editor.process_keyevent(evt);
                self.chewing_editor
                    .set_editor_options(|opt| opt.language_mode = old_lang_mode);
            } else {
                self.chewing_editor.process_keyevent(evt);
            }
        } else {
            let mut key_handled = false;
            if self.cfg.chewing_tsf.cursor_cand_list
                && let Some(candidate_list) = &self.candidate_list
            {
                match candidate_list.filter_key_event(evt.ksym) {
                    FilterKeyResult::HandledCommit => {
                        let sel_key = candidate_list.current_sel();
                        self.chewing_editor.select(sel_key)?;
                        key_handled = true;
                    }
                    FilterKeyResult::Handled => {
                        candidate_list.show();
                        return Ok(true);
                    }
                    FilterKeyResult::NotHandled => {
                        // do nothing
                    }
                }
                if let Some(keybinding) = self.keybindings.iter().find(|kb| kb.matches(&evt)) {
                    debug!("matched keybinding on action={}", keybinding.action);
                    match keybinding.action.as_str() {
                        "selecting_unlearn_phrase" => {
                            if self.chewing_editor.is_selecting() {
                                if self.cfg.chewing_tsf.cursor_cand_list
                                    && let Some(candidate_list) = &self.candidate_list
                                {
                                    let phrase = candidate_list.current_phrase();
                                    let phrase_len = phrase.chars().count();
                                    // TODO: expose begin and end from selector
                                    let cursor = if self.cfg.chewing_tsf.phrase_choice_rearward {
                                        self.chewing_editor.cursor().saturating_sub(phrase_len - 1)
                                    } else {
                                        self.chewing_editor.cursor()
                                    };
                                    let syllables: Vec<Syllable> = self
                                        .chewing_editor
                                        .symbols()
                                        .iter()
                                        .skip(cursor)
                                        .take(phrase_len)
                                        .map_while(|s| s.to_syllable())
                                        .collect();
                                    if syllables.len() == phrase_len {
                                        if let Err(error) =
                                            self.chewing_editor.unlearn_phrase(&syllables, &phrase)
                                        {
                                            error!("failed to unlearn phrase: {error}");
                                        }
                                        if let Err(error) = self.update_candidates(context) {
                                            error!("{}", error.report());
                                        }
                                        // TODO: move this to editor
                                        self.show_message(
                                            context,
                                            &format!("刪除：{phrase}").into(),
                                            Duration::from_millis(500),
                                        )?;
                                        key_handled = true;
                                    }
                                }
                            }
                        }
                        act => {
                            error!("Unsupported keybinding action: {act}");
                        }
                    }
                }
            }

            if !key_handled {
                self.chewing_editor.process_keyevent(evt);
            }
        }

        let last_behavior = self.chewing_editor.last_key_behavior();

        // Handle UI display before early return
        if let Err(error) = self.update_candidates(context) {
            error!("{}", error.report());
        }
        if !self.chewing_editor.notification().is_empty() {
            let msg = HSTRING::from(self.chewing_editor.notification());
            self.show_message(context, &msg, Duration::from_millis(500))?;
        }
        debug!("updated candidates and notifications");

        if last_behavior == EditorKeyBehavior::Ignore {
            debug!("early return - chewing ignored key");
            return Ok(false);
        }

        if last_behavior == EditorKeyBehavior::Bell {
            if self.cfg.chewing_tsf.beep_on_error {
                let _ = unsafe { MessageBeep(MB_ICONWARNING) };
            }
        }

        // Not composing so we can commit the text immediately
        if !self.is_composing()
            && (last_behavior == EditorKeyBehavior::Commit || text_action.is_some())
        {
            let text = self.chewing_editor.display_commit().to_owned();
            self.chewing_editor.ack();
            debug!(text; "commit string");
            self.insert_text(context, &text)?;
            if let Some(param) = text_action {
                self.insert_text(context, &param)?;
            }
            debug!("commit string ok");
            return Ok(true);
        }

        let commit = if last_behavior == EditorKeyBehavior::Commit {
            let mut commit = self.chewing_editor.display_commit().to_owned();
            self.chewing_editor.ack();
            if let Some(param) = text_action {
                commit.push_str(&param);
            }
            commit
        } else {
            String::new()
        };

        self.update_preedit(context, commit)?;

        Ok(true)
    }

    pub(super) fn on_test_keyup(
        &mut self,
        context: &ITfContext,
        ev: SystemKeyboardEvent,
    ) -> Result<bool> {
        if self.lang_mode.get().is_disabled() {
            return Ok(false);
        }
        self.on_keyup(context, ev)
    }

    pub(super) fn on_keyup(
        &mut self,
        context: &ITfContext,
        ev: SystemKeyboardEvent,
    ) -> Result<bool> {
        let evt = ev.to_keyboard_event(self.keymap);

        let last_is_lshift = evt.ksym == SYM_LEFTSHIFT
            && self.lshift_key_state.release().is_some_and(|duration| {
                duration < Duration::from_millis(self.cfg.chewing_tsf.shift_key_sensitivity as u64)
            });
        let last_is_rshift = evt.ksym == SYM_RIGHTSHIFT
            && self.rshift_key_state.release().is_some_and(|duration| {
                duration < Duration::from_millis(self.cfg.chewing_tsf.shift_key_sensitivity as u64)
            });
        let switch_with_lshift = self.cfg.chewing_tsf.lshift_switches_lang();
        let switch_with_rshift = self.cfg.chewing_tsf.rshift_switches_lang();

        let last_is_capslock = evt.ksym == SYM_CAPSLOCK;

        debug!(last_is_lshift, last_is_rshift, last_is_capslock; "");

        if (last_is_lshift && switch_with_lshift) || (last_is_rshift && switch_with_rshift) {
            // TODO: simplify this
            if self.cfg.chewing_tsf.enable_caps_lock {
                // Locked by CapsLock
                let msg = match self.lang_mode.get() {
                    TsfLangMode::English => HSTRING::from("CapsLock 鎖定英數模式"),
                    TsfLangMode::Chinese => HSTRING::from("CapsLock 鎖定中文模式"),
                    _ => HSTRING::from("輸入法關閉中"), // unreachable
                };
                if self.cfg.chewing_tsf.show_notification {
                    self.show_message(context, &msg, Duration::from_millis(500))?;
                }
            } else {
                self.toggle_lang_mode()?;
                let msg = match self.lang_mode.get() {
                    TsfLangMode::English => HSTRING::from("英數模式"),
                    TsfLangMode::Chinese => HSTRING::from("中文模式"),
                    _ => HSTRING::from("輸入法關閉中"), // unreachable
                };
                if self.cfg.chewing_tsf.show_notification {
                    self.show_message(context, &msg, Duration::from_millis(500))?;
                }
            }
        }

        if self.cfg.chewing_tsf.enable_caps_lock && last_is_capslock {
            self.sync_lang_mode(true)?;
            let msg = match self.lang_mode.get() {
                TsfLangMode::English => HSTRING::from("英數模式"),
                TsfLangMode::Chinese => HSTRING::from("中文模式"),
                _ => HSTRING::from("輸入法關閉中"), // unreachable
            };
            if self.cfg.chewing_tsf.show_notification {
                self.show_message(context, &msg, Duration::from_millis(500))?;
            }
        }

        // It is usually harmless to bubble up the keyup event but can be problematic if
        // keyup of a corresponding keydown doesn't match. Shortcut might be stuck, and
        // key repeat might not stop. So we always return `false` and handle keyup in
        // `on_test_keyup`.
        Ok(false)
    }

    fn toggle_keyboard_openclose(&self) {
        self.lang_mode.update(|mode| match mode {
            TsfLangMode::Chinese => TsfLangMode::DisabledChinese,
            TsfLangMode::English => TsfLangMode::DisabledEnglish,
            TsfLangMode::DisabledChinese => TsfLangMode::Chinese,
            TsfLangMode::DisabledEnglish => TsfLangMode::English,
        });
    }

    pub(super) fn on_composition_terminated(
        &mut self,
        ecwrite: u32,
        composition: &ITfComposition,
    ) -> Result<()> {
        unsafe {
            let composition_range = composition
                .GetRange()
                .inspect_err(|_| debug!("failed to get composition range"))?;
            let doc_mgr = self
                .thread_mgr
                .GetFocus()
                .context("failed to get current ITfDocumentMgr")?;
            let context = doc_mgr
                .GetTop()
                .context("failed to get current ITfContext")?;

            // When a composition is interrupted by the application we only need to
            // clear the display attributes. When I tested this, clearing the display attribute
            // is not necessary, but this is what mozc was doing.
            //
            // In pure TSF mode, the composition string is automatically committed on termination.
            // In TSF/IMM32 bridge mode, the bridge sets a default property which we override to
            // have the same commit on unselect behavior. See [`TextService_Impl::Activate`].
            let disp_attr_prop =
                context.GetProperty(&windows::Win32::UI::TextServices::GUID_PROP_ATTRIBUTE)?;
            disp_attr_prop
                .Clear(ecwrite, &composition_range)
                .inspect_err(|_| debug!("failed to clear display attribute"))?;
        }
        self.on_composition_terminated_tail()
    }

    // SAFETY: this method must not cause TSF callback reentrant
    pub(super) fn on_composition_terminated_tail(&mut self) -> Result<()> {
        debug!(has_focus=self.has_focus; "on_composition_terminated_tail");
        self.mixed.reset();
        self.grave_pending = false;
        if self.candidate_list.is_some() {
            self.hide_candidates();
        }
        let editor = &mut self.chewing_editor;
        if editor.is_selecting() {
            let _ = editor.cancel_selecting();
        }
        editor.clear_syllable_editor();
        editor.clear_composition_editor();
        if let Some(cell) = self.pending_edit.upgrade() {
            debug!("Clear pending edits to avoid double commits");
            cell.replace(None);
        }
        self.pending_edit = Weak::new();
        self.composition.replace(None);
        Ok(())
    }

    pub(super) fn on_compartment_change_ro(&self, guid: &GUID) -> Result<()> {
        debug!(has_focus=self.has_focus; "on_compartment_change_ro");
        if guid == &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE
            && !self.pending_lang_mode_change.take()
            && self.has_focus
        {
            // Compartment change is caused by Ctrl+Space shortcut, starting
            // a sync_lang_mode cycle.
            self.toggle_keyboard_openclose();
            self.sync_lang_mode(false)?;
        }
        Ok(())
    }

    pub(super) fn on_compartment_change(&mut self, guid: &GUID) -> Result<()> {
        debug!(has_focus=self.has_focus; "on_compartment_change");
        if guid == &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE
            && !self.pending_lang_mode_change.take()
            && self.has_focus
        {
            // Compartment change is caused by Ctrl+Space shortcut, starting
            // a sync_lang_mode cycle.
            self.toggle_keyboard_openclose();
            self.sync_lang_mode(false)?;
            if self.is_composing() && self.lang_mode.get().is_disabled() {
                self.chewing_editor.commit()?;
                let commit = self.chewing_editor.display_commit().to_owned();
                self.chewing_editor.ack();
                debug!(commit; "commit string");
                unsafe {
                    let doc_mgr = self
                        .thread_mgr
                        .GetFocus()
                        .context("failed to get current ITfDocumentMgr")?;
                    let context = doc_mgr
                        .GetTop()
                        .context("failed to get current ITfContext")?;
                    self.set_composition_string(&context, &commit, "", vec![], 0)?;
                    self.end_composition(&context);
                }
                debug!("commit string ok");
            }
        }
        Ok(())
    }

    pub(super) fn on_command(&mut self, id: u32, cmd_type: CommandType) {
        if matches!(cmd_type, CommandType::RightClick) {
            if id == ID_MODE_ICON {
                // the settings window may have changed the Shift switch meanwhile
                if matches!(self.cfg.reload_if_needed(), Ok(true)) {
                    let _ = self.update_lang_buttons();
                }
                self.check_sync(true);
                let mut pos = POINT::default();
                let ret = unsafe {
                    let _ = GetCursorPos(&mut pos);
                    TrackPopupMenu(
                        self.popup_menu,
                        TPM_NONOTIFY
                            | TPM_RETURNCMD
                            | TPM_LEFTALIGN
                            | TPM_BOTTOMALIGN
                            | TPM_LEFTBUTTON,
                        pos.x,
                        pos.y,
                        None,
                        GetFocus(),
                        None,
                    )
                };
                if ret.as_bool() {
                    self.on_command(ret.0 as u32, CommandType::Menu);
                } else {
                    let last_error = unsafe { GetLastError() };
                    let hresult = last_error.to_hresult();
                    error!("unable to open popup menu: {}", hresult.message());
                }
            }
        } else {
            match id {
                ID_SWITCH_LANG => {
                    if let Err(error) = self.toggle_lang_mode() {
                        error!("unable to toggle lang mode: {error}");
                    }
                }
                ID_SWITCH_SHAPE => {
                    if let Err(error) = self.toggle_shape_mode() {
                        error!("unable to toggle shape mode: {error}");
                    }
                }
                ID_MODE_ICON => {
                    if let Err(error) = self.toggle_lang_mode() {
                        error!("unable to toggle lang mode: {error}");
                    }
                }
                ID_HASHED => open_url("luna-ime-editor://open"),
                ID_CONFIG => open_url("luna-ime-preferences://config"),
                ID_SYNC_TROUBLE => open_url("luna-ime-preferences://sync"),
                ID_OUTPUT_SIMP_CHINESE => {
                    if let Err(error) = self.toggle_simp_chinese() {
                        error!("unable to toggle simplified chinese: {error}");
                    }
                }
                ID_CHECK_NEW_VER => self.on_check_update_menu(),
                ID_ABOUT => open_url("luna-ime-preferences://about"),
                ID_WEBSITE => open_url("https://chewing.im/"),
                ID_GROUP => open_url("https://groups.google.com/group/chewing-devel"),
                ID_BUGREPORT => open_url("https://github.com/luna61ouo/windows-chewing-tsf/issues"),
                ID_SHIFT_SWITCH => self.toggle_shift_switch(),
                ID_DICT_BUGREPORT => {
                    open_url("https://codeberg.org/chewing/libchewing-data/issues")
                }
                ID_MOEDICT => open_url("https://www.moedict.tw/"),
                ID_DICT => open_url("https://dict.revised.moe.edu.tw/"),
                ID_SIMPDICT => open_url("https://dict.concised.moe.edu.tw/"),
                ID_LITTLEDICT => open_url("https://dict.mini.moe.edu.tw/"),
                ID_PROVERBDICT => open_url("https://dict.idioms.moe.edu.tw/"),
                ID_CHEWING_HELP => {
                    open_url("https://github.com/luna61ouo/windows-chewing-tsf/blob/main/USAGE.md")
                }
                _ => {}
            }
        }
    }

    fn update_preedit(&mut self, context: &ITfContext, commit: String) -> Result<()> {
        let mut composition_buf = String::new();
        let mut segments = vec![];
        let cursor = self.chewing_editor.cursor();
        // Mixed input: the pending English is shown right after the (empty) bopomofo buffer
        // plus a bopomofo hint of what the tail would become, e.g. "cl〔ㄏㄠ〕",
        // and a lone ` while waiting for the key after it.
        let mut mixed_display = self.mixed.pending().to_string();
        if self.grave_pending {
            mixed_display.push('`');
        }
        let mixed_len = mixed_display.chars().count();
        let bopomofo = self.chewing_editor.syllable_buffer_display() + &mixed_display;
        let bopomofo_len = bopomofo.chars().count();
        let mut need_push_bopomofo = !bopomofo.is_empty();

        for it in self.chewing_editor.intervals() {
            if (it.start <= cursor && it.end >= cursor) && need_push_bopomofo {
                // Bopomofo splits the segment
                let head_len = cursor - it.start;
                composition_buf.extend(it.text.chars().take(head_len));
                composition_buf.push_str(&bopomofo);
                composition_buf.extend(it.text.chars().skip(head_len));
                if cursor == it.start {
                    segments.push((cursor, cursor + bopomofo_len));
                    segments.push((it.start + bopomofo_len, it.end + bopomofo_len));
                } else if cursor == it.end {
                    segments.push((it.start, it.end));
                    segments.push((cursor, cursor + bopomofo_len));
                } else {
                    segments.push((it.start, cursor));
                    segments.push((cursor, cursor + bopomofo_len));
                    segments.push((cursor + bopomofo_len, it.end));
                }
                need_push_bopomofo = false;
            } else {
                composition_buf.push_str(&it.text);
                if it.start > cursor && !bopomofo.is_empty() {
                    segments.push((it.start + bopomofo_len, it.end + bopomofo_len));
                } else {
                    segments.push((it.start, it.end));
                }
            }
        }
        if need_push_bopomofo {
            segments.push((0, bopomofo_len));
            composition_buf.push_str(&bopomofo);
        }

        // has something in composition buffer
        if !composition_buf.is_empty() {
            self.set_composition_string(
                context,
                &commit,
                &composition_buf,
                segments,
                cursor + mixed_len,
            )?;
        } else {
            // nothing left in composition buffer, terminate composition status
            if self.is_composing() {
                self.set_composition_string(context, &commit, "", vec![], 0)?;
            } else if !commit.is_empty() {
                // Nothing on screen (e.g. a quote typed right after a commit): there is no
                // composition to commit through, so insert it directly or it is lost.
                self.insert_text(context, &commit)?;
            }
            // We also need to make sure that the candidate window is not
            // currently shown. When typing symbols with ` key, it's possible
            // that the composition string empty, while the candidate window is
            // shown. We should not terminate the composition in this case.
            if self.candidate_list.is_none() {
                self.end_composition(context);
            }
        }
        self.refresh_mixed_hint(context);
        Ok(())
    }

    fn insert_text(&self, context: &ITfContext, text: &str) -> Result<()> {
        let text = typeable(text);
        debug!(text; "going to request immediate text insertion");
        let htext = text.as_str().into();
        let session = InsertText::new(context.clone(), htext).into_object();
        request_edit_session(
            context,
            self.tid,
            session.as_interface(),
            TF_ES_ASYNC | TF_ES_READWRITE,
        );
        Ok(())
    }

    fn end_composition(&mut self, context: &ITfContext) {
        // Transfer the ownership of this composition to the EndComposition edit session.
        let composition = mem::replace(&mut self.composition, Rc::new(RefCell::new(None)));
        self.pending_edit = Weak::new();
        let session = EndComposition::new(context.clone(), composition).into_object();
        request_edit_session(
            context,
            self.tid,
            session.as_interface(),
            TF_ES_ASYNC | TF_ES_READWRITE,
        );
    }

    fn set_composition_string(
        &mut self,
        context: &ITfContext,
        commit: &str,
        preedit: &str,
        segments: Vec<(usize, usize)>,
        cursor: usize,
    ) -> Result<()> {
        let commit = typeable(commit);
        let commit = commit.as_str();
        debug!(commit, preedit; "set composition string");
        let commit = if self.output_simp_chinese {
            zhconv(commit, Variant::ZhHans).into()
        } else {
            commit.into()
        };
        let preedit = if self.output_simp_chinese {
            zhconv(preedit, Variant::ZhHans).into()
        } else {
            preedit.into()
        };
        if let Some(cell) = self.pending_edit.upgrade() {
            debug!(cursor, preedit:%; "Reuse existing edit session");
            cell.replace(Some(CompositionString {
                commit,
                preedit,
                segments,
                cursor,
            }));
        } else {
            let pending = Rc::new(RefCell::new(Some(CompositionString {
                commit,
                preedit,
                segments,
                cursor,
            })));
            let session = SetCompositionString::new(
                context.clone(),
                self.composition.clone(),
                self.composition_sink.clone(),
                self.input_da_atom.clone(),
                pending.clone(),
            )
            .into_object();
            self.pending_edit = Rc::downgrade(&pending);
            request_edit_session(
                context,
                self.tid,
                session.as_interface(),
                TF_ES_ASYNC | TF_ES_READWRITE,
            );
        }
        Ok(())
    }

    fn get_selection_rect(&self, context: &ITfContext) -> Result<RECT> {
        let session = SelectionRect::new(context.clone()).into_object();
        request_edit_session(
            context,
            self.tid,
            session.as_interface(),
            TF_ES_SYNC | TF_ES_READ,
        );
        Ok(session.rect())
    }

    fn show_message(
        &mut self,
        context: &ITfContext,
        text: &HSTRING,
        dur: Duration,
    ) -> Result<(), scoped_error::Error> {
        expect_error("Failed to show message", || {
            let hwnd = unsafe {
                let view = context.GetActiveView()?;
                // UILess console may not have valid HWND
                view.GetWnd().unwrap_or_default()
            };
            let notification = Notification::new(hwnd, self.thread_mgr.clone())?;
            notification.set_model(NotificationModel {
                text: text.clone(),
                font_family: HSTRING::from(&self.cfg.chewing_tsf.font_family),
                font_size: self.cfg.chewing_tsf.font_size as f32,
                fg_color: color_s(&self.cfg.chewing_tsf.notify_fg_color),
                bg_color: color_s(&self.cfg.chewing_tsf.notify_bg_color),
                border_color: color_s(&self.cfg.chewing_tsf.notify_border_color),
                compact: false,
            });
            if let Ok(rect) = self.get_selection_rect(context) {
                notification.set_position(rect.left + 50, rect.bottom + 50);
                // HACK set position again to use correct DPI setting
                notification.set_position(rect.left + 50, rect.bottom + 50);
            }
            notification.show();
            notification.set_timer(dur);
            self.notification = Some(notification);
            Ok(())
        })
    }

    /// Show (or hide) the bopomofo hint box under the caret while typing mixed English.
    fn refresh_mixed_hint(&mut self, context: &ITfContext) {
        self.drop_stale_converted();
        let hint = self.mixed.preview();
        let Some(hint) = hint else {
            if let Some(n) = self.mixed_hint.take() {
                self.mixed_hint_gen.set(self.mixed_hint_gen.get() + 1);
                n.set_timer(Duration::ZERO);
                n.end_ui_element();
            }
            return;
        };
        let result: Result<()> = (|| {
            if self.mixed_hint.is_none() {
                let hwnd = unsafe {
                    let view = context.GetActiveView()?;
                    view.GetWnd().unwrap_or_default()
                };
                self.mixed_hint = Some(Notification::new(hwnd, self.thread_mgr.clone())?);
            }
            let n = self.mixed_hint.as_ref().unwrap();
            n.set_model(NotificationModel {
                text: HSTRING::from(hint),
                font_family: HSTRING::from(&self.cfg.chewing_tsf.font_family),
                // Just a glance aid: noticeably smaller than the candidate text.
                font_size: (self.cfg.chewing_tsf.font_size as f32 * 0.65).max(9.0),
                fg_color: color_s("FFFFFFFF"),
                bg_color: color_s("0078D4FF"),
                border_color: color_s("0078D4FF"),
                compact: true,
            });
            // Always below the typed line, left-aligned with where the English being typed
            // starts (like the ASUS / Microsoft smart IMEs). Some apps report a caret rectangle
            // with too little height, so never trust it to be less than one text line.
            let dpi = unsafe {
                context
                    .GetActiveView()
                    .and_then(|view| view.GetWnd())
                    .map(|hwnd| GetDpiForWindow(hwnd))
                    .unwrap_or(96)
            };
            let dpi = if dpi == 0 { 96 } else { dpi as i32 };
            let min_line = (self.cfg.chewing_tsf.font_size.max(12) * dpi / 96) * 3 / 2;
            let place = move |n: &ComObject<Notification>, rect: RECT| {
                let below = rect.bottom.max(rect.top + min_line) + 4;
                n.set_position(rect.left, below);
                n.set_position(rect.left, below);
                // Near the bottom of the screen the window gets clamped back up into the
                // work area, right over the text; show it above the line instead.
                if let (Some(h), Some(work_bottom)) =
                    (n.window_height(), work_area_bottom(rect.left, rect.top))
                    && below + h > work_bottom
                {
                    let above = rect.top - 4 - h;
                    n.set_position(rect.left, above);
                    n.set_position(rect.left, above);
                }
            };
            if let Ok(rect) = self.get_selection_rect(context) {
                place(n, rect);
            }
            n.show();
            n.set_timer(Duration::from_secs(600));
            // The composition update above is asynchronous; place the box again once the
            // new text is actually in the document.
            let hint_obj = n.clone();
            let generation = self.mixed_hint_gen.clone();
            let my_generation = generation.get();
            // The English sits right after the cursor's bopomofo in the composition string
            // (see update_preedit); measure just that part.
            let english_start = (self.chewing_editor.cursor()
                + self.chewing_editor.syllable_buffer_display().chars().count())
                as i32;
            let english_len = self.mixed.pending().chars().count() as i32;
            let session = CompositionRect::new(
                context.clone(),
                self.composition.clone(),
                Some((english_start, english_start + english_len.max(1))),
                Box::new(move |rect| {
                    if generation.get() == my_generation {
                        place(&hint_obj, rect);
                    }
                }),
            )
            .into_object();
            request_edit_session(
                context,
                self.tid,
                session.as_interface(),
                TF_ES_ASYNC | TF_ES_READ,
            );
            Ok(())
        })();
        if let Err(error) = result {
            error!("unable to show mixed hint: {error}");
        }
    }

    fn hide_message(&mut self) {
        if let Some(notification) = self.notification.take() {
            notification.set_timer(Duration::ZERO);
            notification.end_ui_element();
        }
    }

    fn update_candidates(&mut self, context: &ITfContext) -> Result<(), scoped_error::Error> {
        expect_error("Failed to refresh candidate window", || {
            if !self.chewing_editor.is_selecting() {
                self.hide_candidates();
                return Ok(());
            }
            if self.candidate_list.is_none() {
                let view = unsafe { context.GetActiveView()? };
                // UILess console may not have valid HWND
                let hwnd = unsafe { view.GetWnd().unwrap_or_default() };
                let candidate_list = CandidateList::new(hwnd, self.thread_mgr.clone())?;
                self.candidate_list = Some(candidate_list);
            }

            let editor = &self.chewing_editor;
            if let Some(candidate_list) = &self.candidate_list {
                let cfg = &self.cfg.chewing_tsf;
                let sel_keys = SEL_KEYS[cfg.sel_key_type as usize];
                let n = editor.editor_options().candidates_per_page;
                let total_page = editor.total_page()? as u32;
                let current_page = editor.current_page_no()? as u32 + 1;
                let mut items = editor.paginated_candidates()?;
                if total_page == 0 {
                    // TODO: handle this properly in chewing-rs
                    self.chewing_editor.cancel_selecting()?;
                    self.hide_candidates();
                    return Ok(());
                }
                items.truncate(n);
                candidate_list.set_model(Model {
                    items,
                    selkeys: sel_keys.chars().take(n).map(|k| k as u16).collect(),
                    cand_per_row: cfg.cand_per_row as u32,
                    total_page,
                    current_page,
                    font_family: HSTRING::from(&cfg.font_family),
                    font_size: cfg.font_size as f32,
                    fg_color: color_s(&cfg.font_fg_color),
                    bg_color: color_s(&cfg.font_bg_color),
                    highlight_fg_color: color_s(&cfg.font_highlight_fg_color),
                    highlight_bg_color: color_s(&cfg.font_highlight_bg_color),
                    border_color: color_s(&cfg.cand_list_border_color),
                    selkey_color: color_s(&cfg.font_number_fg_color),
                    use_cursor: cfg.cursor_cand_list,
                    current_sel: 0,
                });

                candidate_list.show();

                if let Ok(rect) = self.get_selection_rect(context) {
                    candidate_list.set_position(rect.left, rect.bottom);
                    // HACK set position again to use correct DPI setting
                    candidate_list.set_position(rect.left, rect.bottom);
                }
            }

            Ok(())
        })
    }

    fn hide_candidates(&mut self) {
        if let Some(candidate_list) = self.candidate_list.take() {
            candidate_list.hide();
            candidate_list.end_ui_element();
        }
    }

    fn toggle_simp_chinese(&mut self) -> Result<()> {
        self.output_simp_chinese = !self.output_simp_chinese;
        debug!(
            "toggle output simplified chinese: {}",
            self.output_simp_chinese
        );
        let check_flag = if self.output_simp_chinese {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        unsafe {
            CheckMenuItem(self.popup_menu, ID_OUTPUT_SIMP_CHINESE, check_flag.0);
        }
        self.update_lang_buttons()?;
        Ok(())
    }

    fn toggle_shape_mode(&mut self) -> Result<()> {
        self.chewing_editor.set_editor_options(|opt| {
            opt.character_form = match opt.character_form {
                CharacterForm::Fullwidth => CharacterForm::Halfwidth,
                CharacterForm::Halfwidth => CharacterForm::Fullwidth,
            }
        });
        let check_flag = match self.chewing_editor.editor_options().character_form {
            CharacterForm::Fullwidth => MF_CHECKED,
            CharacterForm::Halfwidth => MF_UNCHECKED,
        };
        unsafe {
            CheckMenuItem(self.popup_menu, ID_SWITCH_SHAPE, check_flag.0);
        }
        self.update_lang_buttons()?;

        Ok(())
    }

    fn toggle_hsu_keyboard(&mut self, context: &ITfContext) -> Result<()> {
        if self.kbtype == KeyboardLayoutCompat::Hsu {
            self.kbtype = KeyboardLayoutCompat::Default;
            self.keymap = keymap_from_kbtype(self.kbtype);
            self.chewing_editor
                .set_syllable_editor(syl_editor_from_kbtype(KeyboardLayoutCompat::Default));
            self.show_message(
                context,
                &HSTRING::from("標準鍵盤"),
                Duration::from_millis(500),
            )?;
        } else {
            self.kbtype = KeyboardLayoutCompat::Hsu;
            self.keymap = keymap_from_kbtype(self.kbtype);
            self.chewing_editor
                .set_syllable_editor(syl_editor_from_kbtype(KeyboardLayoutCompat::Hsu));
            self.show_message(
                context,
                &HSTRING::from("許氏鍵盤"),
                Duration::from_millis(500),
            )?;
        }
        Ok(())
    }

    fn sync_lang_mode(&self, internal: bool) -> Result<()> {
        debug!("set pending_lang_mode_change to {internal}");
        self.pending_lang_mode_change.set(internal);
        if !self.lang_mode.get().is_disabled() {
            let cfg = &self.cfg.chewing_tsf;
            let evt = SystemKeyboardEvent::default().to_keyboard_event(self.keymap);
            if cfg.enable_caps_lock {
                let (locked_mode, unlocked_mode) = if cfg.lock_chinese_on_caps_lock {
                    (TsfLangMode::Chinese, TsfLangMode::English)
                } else {
                    (TsfLangMode::English, TsfLangMode::Chinese)
                };
                if evt.is_state_on(KeyState::CapsLock) {
                    self.lang_mode.set(locked_mode);
                } else {
                    self.lang_mode.set(unlocked_mode);
                }
            }
        }
        debug!("new lang_mode={:?}", self.lang_mode.get());
        self.update_lang_buttons()?;

        Ok(())
    }

    pub(crate) fn should_sync_keyboard_openclose(&self) -> bool {
        self.cfg.chewing_tsf.sync_lang_mode_openclose
    }

    fn init_openclose(&self, tid: u32) -> Result<()> {
        let compartment_mgr: ITfCompartmentMgr = self.thread_mgr.cast()?;
        unsafe {
            let compartment =
                compartment_mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)?;
            let _ = compartment.GetValue()?;
            let _ = compartment.SetValue(tid, &1i32.into());
        }
        Ok(())
    }

    fn toggle_lang_mode(&mut self) -> Result<()> {
        self.mixed.reset();
        self.grave_pending = false;
        let prev = self.lang_mode.get();
        self.lang_mode.update(|v| match v {
            TsfLangMode::English => TsfLangMode::Chinese,
            TsfLangMode::Chinese => TsfLangMode::English,
            TsfLangMode::DisabledEnglish => TsfLangMode::DisabledChinese,
            TsfLangMode::DisabledChinese => TsfLangMode::DisabledEnglish,
        });
        self.sync_lang_mode(true)?;

        if prev != self.lang_mode.get() {
            unsafe {
                let doc_mgr = self
                    .thread_mgr
                    .GetFocus()
                    .context("failed to get current ITfDocumentMgr")?;
                let context = doc_mgr
                    .GetTop()
                    .context("failed to get current ITfContext")?;
                self.chewing_editor.clear_syllable_editor();
                self.update_preedit(&context, String::new())?;
            }
        }

        Ok(())
    }

    fn get_lang_icon(&self) -> HICON {
        let icons = match (self.lang_mode.get(), self.output_simp_chinese) {
            (TsfLangMode::Chinese, true) => self.lang_icons.sc,
            (TsfLangMode::Chinese, false) => self.lang_icons.tc,
            _ => self.lang_icons.en,
        };
        info!(
            "current_update_info_url: {}",
            self.cfg.update_config.current_update_info_url
        );
        let show_dot = !self.cfg.update_config.current_update_info_url.is_empty();
        let theme = ThemeDetector::detect_theme();
        // Before the new version: that one can wait.
        if self.sync_health.trouble.is_some() {
            return match theme {
                WindowsTheme::Light | WindowsTheme::Unknown => icons.light_alert,
                WindowsTheme::Dark => icons.dark_alert,
            };
        }
        match (theme, show_dot) {
            (WindowsTheme::Light | WindowsTheme::Unknown, true) => icons.light_dot,
            (WindowsTheme::Light | WindowsTheme::Unknown, false) => icons.light,
            (WindowsTheme::Dark, true) => icons.dark_dot,
            (WindowsTheme::Dark, false) => icons.dark,
        }
    }

    // ---- 微軟新注音式標點（ms_style_symbols）----
    fn ms_symbols_active(&self) -> bool {
        self.cfg.chewing_tsf.ms_style_symbols
            && matches!(self.lang_mode.get(), TsfLangMode::Chinese)
            && !self.chewing_editor.is_selecting()
    }

    /// The key (after Ctrl, or after `) -> the ASCII key libchewing turns into the
    /// full-width punctuation (see libchewing SPECIAL_SYMBOLS).
    fn ms_punct_char(&self, evt: &KeyboardEvent) -> Option<char> {
        let shift = evt.is_state_on(KeyState::Shift);
        let code = evt.code;
        let ch = if code == keycode::KEY_COMMA {
            '<' // ，
        } else if code == keycode::KEY_DOT {
            '>' // 。
        } else if code == keycode::KEY_SEMICOLON {
            if shift { ':' } else { '"' } // ： ；
        } else if code == keycode::KEY_APOSTROPHE {
            '\'' // 、
        } else if code == keycode::KEY_SLASH {
            '?' // ？
        } else if code == keycode::KEY_LEFTBRACE {
            if shift { '{' } else { '[' } // 『 「
        } else if code == keycode::KEY_RIGHTBRACE {
            if shift { '}' } else { ']' } // 』 」
        } else if code == keycode::KEY_1 && shift {
            '!' // ！
        } else {
            return None;
        };
        Some(ch)
    }

    /// Feed one ASCII key to chewing (optionally as English) and refresh the screen.
    /// As English it always lands in the buffer (underlined, Enter commits it), like
    /// Chinese punctuation does; with auto_commit_symbols an empty buffer would send
    /// it straight out instead (` ( -> （ had no underline while ` , -> ， had one).
    fn feed_chewing_ascii(&mut self, context: &ITfContext, ch: char, english: bool) -> Result<()> {
        let evt = map_ascii(&QWERTY_MAP, ch as u8);
        if english {
            let old = self.chewing_editor.editor_options();
            self.chewing_editor.set_editor_options(|opt| {
                opt.language_mode = LanguageMode::English;
                opt.auto_commit_symbols = false;
            });
            self.chewing_editor.process_keyevent(evt);
            self.chewing_editor.set_editor_options(|opt| {
                opt.language_mode = old.language_mode;
                opt.auto_commit_symbols = old.auto_commit_symbols;
            });
        } else {
            self.chewing_editor.process_keyevent(evt);
        }
        let mut commit = String::new();
        if self.chewing_editor.last_key_behavior() == EditorKeyBehavior::Commit {
            commit = self.chewing_editor.display_commit().to_owned();
            self.chewing_editor.ack();
        }
        if let Err(error) = self.update_candidates(context) {
            error!("{}", error.report());
        }
        if !self.is_composing() && !commit.is_empty() {
            // nothing on screen yet: insert directly (update_preedit would drop it)
            self.insert_text(context, &commit)?;
            return Ok(());
        }
        self.update_preedit(context, commit)
    }

    /// Feed one ASCII key as a full-width English character (e.g. '<' -> '＜').
    fn feed_chewing_fullwidth(&mut self, context: &ITfContext, ch: char) -> Result<()> {
        let old_form = self.chewing_editor.editor_options().character_form;
        self.chewing_editor
            .set_editor_options(|opt| opt.character_form = CharacterForm::Fullwidth);
        let result = self.feed_chewing_ascii(context, ch, true);
        self.chewing_editor
            .set_editor_options(|opt| opt.character_form = old_form);
        result
    }

    /// Pending mixed English goes out before a punctuation mark.
    fn flush_mixed(&mut self, context: &ITfContext) -> Result<()> {
        if !self.mixed.is_empty() {
            let action = self.mixed.on_enter();
            self.apply_mixed_action(context, action)?;
        }
        Ok(())
    }

    /// Some(handled) when the key was used for punctuation; None to continue.
    fn handle_symbol_keys(
        &mut self,
        context: &ITfContext,
        evt: &KeyboardEvent,
    ) -> Result<Option<bool>> {
        if !self.ms_symbols_active() {
            self.grave_pending = false;
            return Ok(None);
        }
        if evt.is_state_on(KeyState::Alt) {
            return Ok(None);
        }
        if evt.is_state_on(KeyState::Control) {
            if let Some(ch) = self.ms_punct_char(evt) {
                self.flush_mixed(context)?;
                self.feed_chewing_ascii(context, ch, false)?;
                return Ok(Some(true));
            }
            return Ok(None);
        }
        // Shift + , . -> ＜ ＞ (Microsoft Bopomofo style; Shift+/ stays ？ via chewing)
        if !self.grave_pending
            && evt.is_state_on(KeyState::Shift)
            && (evt.code == keycode::KEY_COMMA || evt.code == keycode::KEY_DOT)
        {
            self.flush_mixed(context)?;
            let ch = if evt.code == keycode::KEY_COMMA { '<' } else { '>' };
            self.feed_chewing_fullwidth(context, ch)?;
            return Ok(Some(true));
        }
        if self.grave_pending {
            if evt.ksym == SYM_LEFTSHIFT || evt.ksym == SYM_RIGHTSHIFT {
                // still waiting, e.g. ` then Shift+1
                return Ok(Some(true));
            }
            self.grave_pending = false;
            if evt.ksym == keysym::SYM_ESC || evt.ksym == keysym::SYM_BACKSPACE {
                self.update_preedit(context, String::new())?;
                return Ok(Some(true));
            }
            if let Some(ch) = self.ms_punct_char(evt) {
                self.feed_chewing_ascii(context, ch, false)?;
                return Ok(Some(true));
            }
            if evt.code == keycode::KEY_GRAVE
                || evt.ksym == SYM_SPACE
                || evt.ksym == keysym::SYM_RETURN
            {
                self.feed_chewing_ascii(context, '`', true)?;
                return Ok(Some(true));
            }
            // any other printable key: its full-width form, e.g. ` a -> ａ, ` 1 -> １
            if evt.ksym.is_unicode() && evt.ksym.is_ascii() {
                let mut c = evt.ksym.to_unicode();
                if c.is_ascii_alphabetic() {
                    c = if evt.is_state_on(KeyState::Shift) {
                        c.to_ascii_uppercase()
                    } else {
                        c.to_ascii_lowercase()
                    };
                }
                if c.is_ascii_graphic() {
                    self.feed_chewing_fullwidth(context, c)?;
                    return Ok(Some(true));
                }
            }
            // anything else (arrows etc.): the ` itself, then that key as usual
            self.feed_chewing_ascii(context, '`', true)?;
            return Ok(None);
        }
        // ' and " give paired full-width quotes (‘ ’ / “ ”); 、 is ` then ' (or Ctrl+').
        if evt.code == keycode::KEY_APOSTROPHE
            && self.kbtype == KeyboardLayoutCompat::Default
            && self.chewing_editor.syllable_buffer_display().is_empty()
        {
            self.flush_mixed(context)?;
            let quote = if evt.is_state_on(KeyState::Shift) {
                self.dquote_open = !self.dquote_open;
                if self.dquote_open { "“" } else { "”" }
            } else {
                self.squote_open = !self.squote_open;
                if self.squote_open { "‘" } else { "’" }
            };
            // into the buffer at the caret like other punctuation (underlined until Enter)
            let commit = self.push_into_chewing(quote);
            if let Err(error) = self.update_candidates(context) {
                error!("{}", error.report());
            }
            self.update_preedit(context, commit)?;
            return Ok(Some(true));
        }
        if evt.code == keycode::KEY_GRAVE
            && !evt.is_state_on(KeyState::Shift)
            && self.kbtype == KeyboardLayoutCompat::Default
        {
            self.flush_mixed(context)?;
            self.grave_pending = true;
            self.update_preedit(context, String::new())?;
            return Ok(Some(true));
        }
        Ok(None)
    }

    // ---- 中英混打（enable_mixed_input），規則見 mixed.rs ----
    fn mixed_active(&self, evt: &KeyboardEvent) -> bool {
        self.cfg.chewing_tsf.enable_mixed_input
            && matches!(self.lang_mode.get(), TsfLangMode::Chinese)
            && self.kbtype == KeyboardLayoutCompat::Default
            && !self.chewing_editor.is_selecting()
            && self.chewing_editor.syllable_buffer_display().is_empty()
            && !evt.is_state_on(KeyState::Control)
            && !evt.is_state_on(KeyState::Alt)
    }

    /// Some(handled) when mixed input took the key; None to continue the normal path.
    fn handle_mixed_input(
        &mut self,
        context: &ITfContext,
        evt: &KeyboardEvent,
    ) -> Result<Option<bool>> {
        if !self.mixed_active(evt) {
            return Ok(None);
        }
        self.drop_stale_converted();
        self.watch_for_eaten_english(context, evt);
        let shift = evt.is_state_on(KeyState::Shift);
        let action = if evt.ksym == SYM_SPACE {
            if shift {
                return Ok(None);
            }
            self.mixed.on_space()
        } else if evt.ksym == keysym::SYM_RETURN {
            if shift {
                return Ok(None);
            }
            if !self.mixed.is_empty() && !self.chewing_editor.is_empty() {
                // Chinese is still composing around the English: put the English into
                // that buffer where it is drawn, then chewing's own Enter commits it all
                // in on-screen order (it used to land after everything).
                self.settle_mixed_in_buffer(context)?;
                return Ok(None);
            }
            self.mixed.on_enter()
        } else if evt.ksym == keysym::SYM_BACKSPACE {
            self.mixed.on_backspace()
        } else if evt.ksym.is_unicode() && evt.ksym.is_ascii() {
            let c = evt.ksym.to_unicode();
            let c = if shift && c.is_ascii_alphabetic() {
                c.to_ascii_uppercase()
            } else if c.is_ascii_alphabetic() {
                c.to_ascii_lowercase()
            } else if shift {
                // Shift + symbol: send pending English first, then let chewing make the
                // full-width punctuation as usual.
                if !self.mixed.is_empty() {
                    let text = self.mixed.on_enter();
                    self.apply_mixed_action(context, text)?;
                }
                return Ok(None);
            } else {
                c
            };
            if !self.mixed.wants_char(c) {
                return Ok(None);
            }
            self.mixed.on_char(c)
        } else {
            if !self.mixed.is_empty() && is_caret_key(evt.ksym) {
                // Moving the caret: the pending English is only drawn at the cursor, so
                // it would follow it. Fix it in place first, then let the key move.
                self.settle_mixed_in_buffer(context)?;
            } else if !self.mixed.is_empty() && is_keypad_key(evt.ksym) {
                // Numpad keys are not ASCII keysyms, so chewing would commit them right
                // away, ahead of the pending English (LM3886 came out as 3886lm). Put the
                // English into the buffer first; chewing then appends the digit after it.
                self.settle_mixed_in_buffer(context)?;
            }
            return Ok(None);
        };
        self.apply_mixed_action(context, action)
    }

    /// The characters mixed input just made can be turned back into an English word from the
    /// user's list, but only while nothing else (caret, candidates, commit) touched them.
    fn drop_stale_converted(&mut self) {
        if self.mixed.has_converted()
            && self.mixed_mark != (self.chewing_editor.cursor(), self.chewing_editor.display())
        {
            self.mixed.forget_converted();
        }
    }

    /// exp_learn_english_words: did the user just delete a character that had swallowed the
    /// English typed before it? Call before each key does anything.
    fn watch_for_eaten_english(&mut self, context: &ITfContext, evt: &KeyboardEvent) {
        let deletes = evt.ksym == keysym::SYM_BACKSPACE && self.mixed.is_empty();
        let deleted = self.eaten_english.before_key(
            self.chewing_editor.len(),
            self.chewing_editor.cursor(),
            deletes,
        );
        if let Some(deleted) = deleted {
            self.learn_english(context, |log, now, known| log.deleted(deleted, now, known));
            self.last_eaten = Some(Instant::now());
        }
    }

    /// exp_learn_english_words: English sent on purpose right after such a mistake tells where
    /// the word ends.
    fn english_typed_alone(&mut self, context: &ITfContext, text: &str) {
        let answer_within = Duration::from_secs(learn::ANSWER_WITHIN);
        if self.last_eaten.is_some_and(|at| at.elapsed() < answer_within) {
            self.learn_english(context, |log, now, known| log.typed_alone(text, now, known));
        }
    }

    /// The log is a file because every application runs its own copy of the input method.
    fn learn_english(
        &mut self,
        context: &ITfContext,
        change: impl FnOnce(&mut learn::Log, u64, &dyn Fn(&str) -> bool) -> Option<Learned>,
    ) {
        if !self.cfg.chewing_tsf.exp_learn_english_words {
            return;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let saved = Config::load_text(learn::LOG_FILENAME).unwrap_or_default();
        let mut log = learn::Log::parse(&saved, now);
        let learned = change(&mut log, now, &|word| self.mixed.is_library_word(word));
        let result = (|| -> std::result::Result<(), ConfigError> {
            let log = log.render();
            if log != saved {
                Config::save_text(learn::LOG_FILENAME, &log)?;
            }
            let Some(Learned { word, instead_of }) = &learned else {
                return Ok(());
            };
            let words = Config::load_text(english_words::LEARNED_FILENAME)?;
            let mut words: Vec<&str> = words
                .lines()
                .filter(|w| Some(*w) != instead_of.as_deref())
                .collect();
            words.push(word);
            Config::save_learned_words(&words.join("\n"))?;
            Ok(())
        })();
        if let Err(error) = result {
            error!("unable to remember an English word: {}", error.report());
            return;
        }
        if let Some(Learned { word, .. }) = learned {
            self.load_english_words();
            let said = format!("學會了：{word}");
            if let Err(error) = self.show_message(context, &said.into(), Duration::from_millis(1500))
            {
                error!("unable to show the learned word: {}", error.report());
            }
        }
    }

    /// Read every time: the files are small, and a sync tool may replace them with ones whose
    /// timestamp is older.
    fn load_english_words(&mut self) {
        let mut words = HashMap::new();
        if self.cfg.chewing_tsf.exp_learn_english_words {
            let learned = Config::load_text(english_words::LEARNED_FILENAME);
            words = english_words::lookup_table(&learned.unwrap_or_default());
        }
        // how the user spelled it wins
        words.extend(english_words::lookup_table(&Config::load_english_words()));
        self.mixed.set_words(words);
    }

    /// Move the pending English into libchewing's own buffer at its cursor, as plain
    /// characters, so it stays where it was typed and goes out in order with the
    /// Chinese around it.
    fn settle_mixed_in_buffer(&mut self, context: &ITfContext) -> Result<()> {
        let MixedAction::CommitText(raw) = self.mixed.on_enter() else {
            return Ok(());
        };
        self.english_typed_alone(context, &raw);
        let committed = self.push_into_chewing(&raw);
        self.update_preedit(context, committed)
    }

    /// Insert text into libchewing's buffer at its cursor (English mode, never
    /// auto-committed), returning whatever libchewing pushed out of the front meanwhile.
    fn push_into_chewing(&mut self, text: &str) -> String {
        let old = self.chewing_editor.editor_options();
        self.chewing_editor.set_editor_options(|opt| {
            opt.language_mode = LanguageMode::English;
            opt.auto_commit_symbols = false;
            opt.character_form = CharacterForm::Halfwidth;
        });
        let mut committed = String::new();
        for c in text.chars() {
            self.chewing_editor
                .process_keyevent(KeyboardEvent::builder().ksym(Keysym::from(c)).build());
            if self.chewing_editor.last_key_behavior() == EditorKeyBehavior::Commit {
                committed.push_str(self.chewing_editor.display_commit());
                self.chewing_editor.ack();
            }
        }
        self.chewing_editor.set_editor_options(|opt| {
            opt.language_mode = old.language_mode;
            opt.auto_commit_symbols = old.auto_commit_symbols;
            opt.character_form = old.character_form;
        });
        committed
    }

    /// Put English out at the caret; returns what has to be committed to the application.
    fn commit_mixed_text(&mut self, text: &str) -> Result<String> {
        let buffer_end = self
            .chewing_editor
            .intervals()
            .into_iter()
            .map(|it| it.end)
            .max()
            .unwrap_or(0);
        if !self.chewing_editor.is_empty() && self.chewing_editor.cursor() < buffer_end {
            // Caret moved back into the Chinese: insert there and keep composing,
            // instead of committing it all with the text tacked on at the end.
            return Ok(self.push_into_chewing(text));
        }
        // already-converted Chinese goes out first, then the English
        let mut commit = String::new();
        if !self.chewing_editor.is_empty() {
            self.chewing_editor.commit()?;
            commit.push_str(self.chewing_editor.display_commit());
            self.chewing_editor.ack();
        }
        commit.push_str(text);
        Ok(commit)
    }

    fn apply_mixed_action(
        &mut self,
        context: &ITfContext,
        action: MixedAction,
    ) -> Result<Option<bool>> {
        let mut commit = String::new();
        match action {
            MixedAction::PassThrough => return Ok(None),
            MixedAction::Pending => {}
            MixedAction::Convert(syllable) => {
                let len_before = self.chewing_editor.len();
                if !syllable.kept.is_empty() {
                    commit = self.push_into_chewing(&syllable.kept);
                }
                let len = self.chewing_editor.len();
                for key in syllable.keys.chars() {
                    let evt = map_ascii(&QWERTY_MAP, key as u8);
                    self.chewing_editor.process_keyevent(evt);
                }
                if self.chewing_editor.last_key_behavior() == EditorKeyBehavior::Commit {
                    commit.push_str(self.chewing_editor.display_commit());
                    self.chewing_editor.ack();
                }
                if self.chewing_editor.len() != len + 1 {
                    // not the plain "one more character" case: nothing safe to take back
                    self.mixed.forget_converted();
                }
                self.mixed_mark = (self.chewing_editor.cursor(), self.chewing_editor.display());
                if !commit.is_empty() {
                    // the front of the buffer went out: every position moved
                    self.eaten_english.forget();
                } else if self.cfg.chewing_tsf.exp_learn_english_words {
                    self.eaten_english.converted(&syllable, len_before);
                }
            }
            MixedAction::CommitText(text) => {
                self.english_typed_alone(context, text.trim_end());
                commit = self.commit_mixed_text(&text)?;
            }
            MixedAction::Replace { undo, text } => {
                for _ in 0..undo {
                    self.chewing_editor.process_keyevent(
                        KeyboardEvent::builder().ksym(keysym::SYM_BACKSPACE).build(),
                    );
                }
                commit = self.commit_mixed_text(&text)?;
            }
        }
        if let Err(error) = self.update_candidates(context) {
            error!("{}", error.report());
        }
        self.update_preedit(context, commit)?;
        Ok(Some(true))
    }

    fn is_composing(&self) -> bool {
        // when candidate window is shown we are composing even without a composition
        self.composition.borrow().is_some() || self.candidate_list.is_some()
    }

    fn init_chewing_context(&mut self) -> Result<()> {
        self.apply_init_config()?;
        self.sync_lang_mode(true)?;
        Ok(())
    }

    fn build_editor_from_cfg(cfg: &ChewingTsfConfig) -> Result<Editor> {
        // Recreate editor to load latest user files
        let mut editor = Editor::chewing(None, None)?;
        editor.set_editor_options(|opt| {
            opt.easy_symbol_input = cfg.easy_symbols_with_shift || cfg.easy_symbols_with_shift_ctrl;
            // NB: Historically the config was inverted
            opt.user_phrase_add_dir = if cfg.add_phrase_forward {
                UserPhraseAddDirection::Backward
            } else {
                UserPhraseAddDirection::Forward
            };
            opt.phrase_choice_rearward = cfg.phrase_choice_rearward;
            opt.auto_shift_cursor = cfg.advance_after_selection;
            opt.auto_wrap_cursor = cfg.auto_wrap_cursor;
            opt.keep_invalid_zhuyin = cfg.keep_invalid_zhuyin;
            opt.candidates_per_page = cfg.cand_per_page as usize;
            opt.esc_clear_all_buffer = cfg.esc_clean_all_buf;
            opt.space_is_select_key = cfg.show_cand_with_space_key;
            opt.cycle_first_n_selects = cfg.cycle_first_n_selects.max(0) as usize;
            opt.disable_auto_learn_phrase = !cfg.enable_auto_learn;
            opt.auto_learn_user_history = cfg.auto_learn_user_history;
            opt.auto_learn_new_words = cfg.auto_learn_new_words;
            opt.auto_commit_threshold = cfg.auto_commit_threshold;
            opt.enable_fullwidth_toggle_key = cfg.enable_fullwidth_toggle_key;
            opt.sort_candidates_by_frequency = cfg.sort_candidates_by_frequency;
            opt.conversion_engine = match cfg.conv_engine {
                0 => ConversionEngineKind::SimpleEngine,
                2 => ConversionEngineKind::FuzzyChewingEngine,
                _ => ConversionEngineKind::ChewingEngine,
            };
        });
        let kbtype = KeyboardLayoutCompat::try_from(cfg.keyboard_layout as u8)
            .unwrap_or(KeyboardLayoutCompat::Default);
        editor.set_syllable_editor(syl_editor_from_kbtype(kbtype));
        Ok(editor)
    }

    /// Initializes the config to the user default
    fn apply_init_config(&mut self) -> Result<()> {
        let cfg = &self.cfg.chewing_tsf;
        self.output_simp_chinese = cfg.output_simp_chinese;
        let check_flag = if self.output_simp_chinese {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        unsafe {
            CheckMenuItem(self.popup_menu, ID_OUTPUT_SIMP_CHINESE, check_flag.0);
        }
        self.lang_mode.set(if self.cfg.chewing_tsf.default_english {
            TsfLangMode::English
        } else {
            TsfLangMode::Chinese
        });
        self.apply_runtime_config()?;
        self.chewing_editor.set_editor_options(|opt| {
            if self.cfg.chewing_tsf.default_full_space {
                opt.character_form = CharacterForm::Fullwidth;
            }
        });
        Ok(())
    }

    /// Applys config changes that should be effective at runtime
    fn apply_runtime_config(&mut self) -> Result<()> {
        if !self.cfg.chewing_tsf.enable_mixed_input {
            self.mixed.reset();
        }
        self.user_files = UserFiles::locate();
        self.load_english_words();
        self.eaten_english.forget();
        let cfg = &self.cfg.chewing_tsf;
        self.mixed.set_avoid_lone(cfg.exp_avoid_lone_bopomofo);
        self.kbtype = KeyboardLayoutCompat::try_from(cfg.keyboard_layout as u8)
            .unwrap_or(KeyboardLayoutCompat::Default);
        self.keymap = keymap_from_kbtype(self.kbtype);
        if cfg.simulate_english_layout != 0 {
            let sim = SimulatedKeyboard::from(cfg.simulate_english_layout);
            self.keymap = sim.into();
        }
        self.chewing_editor = Self::build_editor_from_cfg(cfg)?;
        let _ = self.update_lang_buttons();
        let keybindings = cfg
            .keybind
            .iter()
            .filter_map(|kb| Keybinding::try_from(kb).ok())
            .collect();
        self.keybindings = keybindings;
        Ok(())
    }

    /// Rereads the user's words; everything else stays as it is.
    fn reload_user_words(&mut self) -> Result<()> {
        self.user_files = UserFiles::locate();
        let form = self.chewing_editor.editor_options().character_form;
        self.chewing_editor = Self::build_editor_from_cfg(&self.cfg.chewing_tsf)?;
        self.chewing_editor
            .set_editor_options(|opt| opt.character_form = form);
        self.load_english_words();
        self.eaten_english.forget();
        Ok(())
    }

    /// Tray menu「使用 Shift 切換中英」: the master switch; left/right stay as settings.
    fn toggle_shift_switch(&mut self) {
        let _ = self.cfg.reload_if_needed();
        let c = &mut self.cfg.chewing_tsf;
        c.switch_lang_with_shift = !c.switch_lang_with_shift;
        if c.switch_lang_with_shift && !c.switch_lang_with_lshift && !c.switch_lang_with_rshift {
            c.switch_lang_with_lshift = true;
            c.switch_lang_with_rshift = true;
        }
        c.shift_switch_nested = true;
        if let Err(error) = self.cfg.save_file() {
            error!("unable to save config: {}", error.report());
        }
        if let Err(error) = self.update_lang_buttons() {
            error!("unable to update menu: {error}");
        }
    }

    fn update_lang_buttons(&self) -> Result<()> {
        let icon = self.get_lang_icon();
        self.switch_lang_button.set_icon(icon)?;
        self.ime_mode_button.set_icon(icon)?;
        let _ = self
            .ime_mode_button
            .set_enabled(!self.lang_mode.get().is_disabled());
        // TODO extract shape mode change to dedicated method
        let shape_mode = self.chewing_editor.editor_options().character_form;
        let icon = if shape_mode == CharacterForm::Fullwidth {
            self.lang_icons.full_shape
        } else {
            self.lang_icons.half_shape
        };
        self.switch_shape_button.set_icon(icon)?;

        unsafe {
            CheckMenuItem(
                self.popup_menu,
                ID_SWITCH_SHAPE,
                if shape_mode == CharacterForm::Fullwidth {
                    MF_CHECKED.0
                } else {
                    MF_UNCHECKED.0
                },
            );
            let tsf = &self.cfg.chewing_tsf;
            CheckMenuItem(
                self.popup_menu,
                ID_SHIFT_SWITCH,
                if tsf.switch_lang_with_shift && !tsf.enable_caps_lock {
                    MF_CHECKED.0
                } else {
                    MF_UNCHECKED.0
                },
            );
            let _ = EnableMenuItem(
                self.popup_menu,
                ID_SHIFT_SWITCH,
                if tsf.enable_caps_lock {
                    windows::Win32::UI::WindowsAndMessaging::MF_GRAYED
                } else {
                    MF_ENABLED
                },
            );
        }
        self.update_sync_menu();
        // Always clickable: "check for updates" normally, "new version available" once found.
        let has_update = !self.cfg.update_config.current_update_info_url.is_empty();
        let label = HSTRING::from(if has_update {
            "有新版本可以下載(&U)"
        } else {
            "檢查更新(&U)"
        });
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ModifyMenuW(
                self.popup_menu,
                ID_CHECK_NEW_VER,
                windows::Win32::UI::WindowsAndMessaging::MF_BYCOMMAND
                    | windows::Win32::UI::WindowsAndMessaging::MF_STRING,
                ID_CHECK_NEW_VER as usize,
                windows_core::PCWSTR(label.as_ptr()),
            );
            let _ = EnableMenuItem(self.popup_menu, ID_CHECK_NEW_VER, MF_ENABLED);
        }
        Ok(())
    }

    fn on_check_update_menu(&mut self) {
        use chewing_tip_core::update::{
            UpdateCheck, check_for_update_now, newer_installer, start_installer_update,
        };
        // Already known from the hourly check, or ask the server once now.
        let result = if self.cfg.update_config.current_update_info_url.is_empty() {
            check_for_update_now(&self.cfg.chewing_tsf, &mut self.cfg.update_config)
        } else {
            UpdateCheck::Available
        };
        let has_update = result == UpdateCheck::Available;
        let _ = self.update_lang_buttons();
        if has_update {
            // Say what is new and let the user decide; only then download (with a
            // progress window), verify the fingerprint and install.
            match newer_installer(&self.cfg.chewing_tsf) {
                Some(offer) => {
                    let mut text = format!(
                        "有新版本可以更新。\n\n目前版本：{}\n新版本：{}\n",
                        offer.current_version, offer.version
                    );
                    if !offer.notes.is_empty() {
                        text.push_str("\n這一版的改變：\n");
                        for line in offer.notes.lines() {
                            text.push_str("・");
                            text.push_str(line.trim_start_matches(['-', '・', ' ']));
                            text.push('\n');
                        }
                    }
                    text.push_str("\n要現在下載並安裝嗎？\n（下載完成後，Windows 會詢問是否允許變更）");
                    if message_box(&text, true) && start_installer_update(&offer).is_err() {
                        open_url(&self.cfg.update_config.current_update_info_url);
                    }
                }
                None => {
                    // The list has no installer for it: offer the release page instead.
                    if message_box("有新版本可以下載。\n\n要開啟下載頁面嗎？", true) {
                        open_url(&self.cfg.update_config.current_update_info_url);
                    }
                }
            }
            return;
        }
        let text = match result {
            UpdateCheck::Available => return,
            UpdateCheck::UpToDate => "目前已經是最新版本。",
            UpdateCheck::Failed => "連不上更新伺服器，請稍後再試。",
            UpdateCheck::Skipped => "檢查更新已關閉，可以到設定視窗的「檢查更新」打開。",
        };
        message_box(text, false);
    }

    fn map_sel_key(&self, mut evt: KeyboardEvent) -> KeyboardEvent {
        if let Some(idx) = SEL_KEYS[self.cfg.chewing_tsf.sel_key_type as usize]
            .chars()
            .position(|it| it == evt.ksym.to_unicode())
        {
            match idx {
                0..9 => {
                    evt.code = Keycode(keycode::KEY_1.0 + idx as u8);
                    evt.ksym = Keysym(keysym::SYM_1.0 + idx as u32);
                }
                _ => {
                    evt.code = keycode::KEY_0;
                    evt.ksym = keysym::SYM_0;
                }
            }
        };
        evt
    }
}

/// Reentrant prone operations can only be done via this type to ensure
/// we don't hold mutable borrow while performing reentrant operations.
pub(crate) struct ReentrantOps<'a> {
    tip: Ref<'a, Option<ChewingTextService>>,
}

impl<'a> ReentrantOps<'a> {
    pub(crate) fn from_ref(
        cell: &'a RefCell<Option<ChewingTextService>>,
        tip_ref: Ref<'a, Option<ChewingTextService>>,
    ) -> ReentrantOps<'a> {
        let _ = cell;
        ReentrantOps { tip: tip_ref }
    }
    pub(crate) fn from_mut(
        cell: &'a RefCell<Option<ChewingTextService>>,
        tip_mut: RefMut<'_, Option<ChewingTextService>>,
    ) -> ReentrantOps<'a> {
        // Drop the only mutabble reference so we can create an immutable one
        drop(tip_mut);
        ReentrantOps { tip: cell.borrow() }
    }

    pub(crate) fn sync_keyboard_openclose(&self, force: bool) -> Result<()> {
        let Some(tip) = self.tip.as_ref() else {
            bail!("chewing_tip is not initialized");
        };
        debug!(force, pending_lang_mode_change=tip.pending_lang_mode_change.get(); "sync_keyboard_openclose");
        if !force && !tip.pending_lang_mode_change.get() {
            return Ok(());
        }
        if !tip.cfg.chewing_tsf.sync_lang_mode_openclose {
            // sync openclose is disabled by default
            tip.pending_lang_mode_change.set(false);
            return Ok(());
        }
        let compartment_mgr: ITfCompartmentMgr = tip.thread_mgr.cast()?;
        unsafe {
            let compartment =
                compartment_mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)?;
            let openclose: i32 = match tip.lang_mode.get() {
                TsfLangMode::Chinese => 1,
                TsfLangMode::English => 0,
                _ => 0,
            };
            // NB: recursively call this inside compartment callback will fail
            let _ = compartment.SetValue(tip.tid, &openclose.into());
        }

        Ok(())
    }
}

fn syl_editor_from_kbtype(kbtype: KeyboardLayoutCompat) -> Box<dyn SyllableEditor> {
    use zhuyin_layout::*;
    match kbtype {
        KeyboardLayoutCompat::Default => Box::new(Standard::new()),
        KeyboardLayoutCompat::Hsu => Box::new(Hsu::new()),
        KeyboardLayoutCompat::Ibm => Box::new(Ibm::new()),
        KeyboardLayoutCompat::GinYieh => Box::new(GinYieh::new()),
        KeyboardLayoutCompat::Et => Box::new(Et::new()),
        KeyboardLayoutCompat::Et26 => Box::new(Et26::new()),
        KeyboardLayoutCompat::Dvorak => Box::new(Standard::new()),
        KeyboardLayoutCompat::DvorakHsu => Box::new(Hsu::new()),
        KeyboardLayoutCompat::DachenCp26 => Box::new(DaiChien26::new()),
        KeyboardLayoutCompat::HanyuPinyin => Box::new(Pinyin::hanyu()),
        KeyboardLayoutCompat::ThlPinyin => Box::new(Pinyin::thl()),
        KeyboardLayoutCompat::Mps2Pinyin => Box::new(Pinyin::mps2()),
        KeyboardLayoutCompat::Carpalx
        | KeyboardLayoutCompat::ColemakDhAnsi
        | KeyboardLayoutCompat::ColemakDhOrth
        | KeyboardLayoutCompat::Workman
        | KeyboardLayoutCompat::Colemak => Box::new(Standard::new()),
    }
}

fn keymap_from_kbtype(kbtype: KeyboardLayoutCompat) -> KeymapOp {
    match kbtype {
        KeyboardLayoutCompat::Dvorak => KeymapOp::Ksym(&INVERTED_DVORAK_MAP),
        KeyboardLayoutCompat::DvorakHsu => KeymapOp::Ksym(&DVORAK_MAP),
        KeyboardLayoutCompat::Carpalx => KeymapOp::Ksym(&INVERTED_QGMLWY_MAP),
        KeyboardLayoutCompat::ColemakDhAnsi => KeymapOp::Ksym(&INVERTED_COLEMAK_DH_ANSI_MAP),
        KeyboardLayoutCompat::ColemakDhOrth => KeymapOp::Ksym(&INVERTED_COLEMAK_DH_ORTH_MAP),
        KeyboardLayoutCompat::Workman => KeymapOp::Ksym(&INVERTED_WORKMAN_MAP),
        KeyboardLayoutCompat::Colemak => KeymapOp::Ksym(&INVERTED_COLEMAK_MAP),
        _ => KeymapOp::None,
    }
}

/// A message box in front of everything; with `ask`, Yes/No and true for Yes.
fn message_box(text: &str, ask: bool) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
        MB_YESNO, MessageBoxW,
    };
    let text = HSTRING::from(text);
    let caption = HSTRING::from("露娜輸入法");
    let buttons = if ask {
        MB_YESNO | MB_ICONQUESTION
    } else {
        MB_OK | MB_ICONINFORMATION
    };
    let style = buttons | MB_SETFOREGROUND | MB_TOPMOST;
    let answer = unsafe {
        MessageBoxW(
            None,
            windows_core::PCWSTR(text.as_ptr()),
            windows_core::PCWSTR(caption.as_ptr()),
            style,
        )
    };
    answer == IDYES
}

/// Keys that move the caret or edit around it; pending English is settled before them.
fn is_keypad_key(ksym: Keysym) -> bool {
    use chewing::input::keysym::*;
    [
        SYM_KP0, SYM_KP1, SYM_KP2, SYM_KP3, SYM_KP4, SYM_KP5, SYM_KP6, SYM_KP7, SYM_KP8, SYM_KP9,
        SYM_KPDECIMAL, SYM_KPDIVIDE, SYM_KPMULTIPLY, SYM_KPSUBTRACT, SYM_KPADD,
    ]
    .contains(&ksym)
}

fn is_caret_key(ksym: Keysym) -> bool {
    use keysym::{
        SYM_DELETE, SYM_DOWN, SYM_END, SYM_HOME, SYM_LEFT, SYM_PAGEDOWN, SYM_PAGEUP,
        SYM_RIGHT, SYM_TAB, SYM_UP,
    };
    [
        SYM_LEFT, SYM_RIGHT, SYM_UP, SYM_DOWN, SYM_HOME, SYM_END, SYM_PAGEUP, SYM_PAGEDOWN,
        SYM_DELETE, SYM_TAB,
    ]
    .contains(&ksym)
}

/// Bottom edge of the work area (screen minus taskbar) of the monitor at (x, y).
fn work_area_bottom(x: i32, y: i32) -> Option<i32> {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut mi).as_bool() {
            Some(mi.rcWork.bottom)
        } else {
            None
        }
    }
}
