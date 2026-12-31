//! Window input of the running game: the OS cursor and grab, the harness's scripted mouse,
//! and key and text events on their way to the console, GameUI and the client.

use super::*;
use crate::mouse_parms::MouseParms;

/// How often client.dll re-reads `m_rawinput` (seconds of `realtime`).
const RAW_INPUT_CHECK: f64 = 1.0;

/// The OS cursor and the window's hold on it.
pub(super) struct Mouse {
    /// A transparent cursor: `SDL_ShowCursor(0)` while the grab still lets it move.
    blank: Option<CustomCursor>,
    /// The OS cursor is hidden and grabbed: the window is active and no popup takes mouse input;
    /// whether the grab is SDL's relative mode (`m_rawinput != 0` when it was taken).
    pub grabbed: bool,
    relative: bool,
    /// client.dll `m_bRawInput` and the realtime it was last re-read from `m_rawinput`.
    raw_input: bool,
    raw_input_checked: f64,
    /// Window cursor position in pixels.
    pub cursor: (i32, i32),
    /// client.dll's Windows mouse parameters (the acceleration `IN_ActivateMouse` forces).
    pub parms: MouseParms,
}

impl Mouse {
    pub(super) fn new(blank: Option<CustomCursor>, parms: MouseParms) -> Mouse {
        Mouse { blank, grabbed: false, relative: false, raw_input: false, raw_input_checked: 0.0, cursor: (0, 0), parms }
    }

    /// client.dll `m_bRawInput` at `now`, re-read from `m_rawinput` at most once a second.
    fn raw_input(&mut self, now: f64, m_rawinput: impl FnOnce() -> bool) -> bool {
        if now - self.raw_input_checked >= RAW_INPUT_CHECK || now < self.raw_input_checked {
            self.raw_input_checked = now;
            self.raw_input = m_rawinput();
        }
        self.raw_input
    }
}

impl Running {
    /// The SDL cursor and window grab (`BaseUISurface::SetCursor`); `mouseactive` is separate.
    /// With `m_rawinput` the grab is SDL's relative mode (the cursor stays put, raw motion
    /// only); without it the cursor is hidden but moves inside the client area
    /// (`SDL_ShowCursor(0)` + `SDL_SetWindowGrab`) and is warped to the centre.
    pub(super) fn os_grab(&mut self, grab: bool) {
        if grab && self.output.hidden {
            return;
        }
        let relative = self.console.cvars.value("m_rawinput") != 0.0;
        // The cursor goes to the window's centre first: hiding it without m_rawinput warps it
        // there (CalculateMouseVisible), and SDL's relative mode clips it there
        // (WIN_UpdateClipCursor). winit's lock holds the cursor where it is, which may be over
        // another window: the taskbar button the window was just restored from, which a click
        // (a shot) then presses, minimising the window again.
        if grab {
            self.output.center_cursor();
        }
        let window = &self.output.window;
        let result = if !grab {
            window.set_cursor_grab(CursorGrabMode::None)
        } else if relative {
            window.set_cursor_grab(CursorGrabMode::Locked).or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined))
        } else if self.console.cvars.value("cl_mousegrab") != 0.0 {
            // SDL_SetWindowGrab only with cl_mousegrab (vgui-surface.md §7.1).
            window.set_cursor_grab(CursorGrabMode::Confined)
        } else {
            window.set_cursor_grab(CursorGrabMode::None)
        };
        if let Err(err) = result {
            log::warn!("cursor grab: {err}");
        }
        // winit pins a hidden grabbed cursor to one pixel; a transparent one keeps moving.
        match &self.mouse.blank {
            Some(blank) if grab && !relative => {
                window.set_cursor(blank.clone());
                window.set_cursor_visible(true);
            }
            _ => {
                window.set_cursor(CursorIcon::Default);
                window.set_cursor_visible(!grab);
            }
        }
        self.mouse.grabbed = grab;
        self.mouse.relative = relative;
    }

    /// `vgui2::surface()->IsCursorVisible()`: a popup takes mouse input (or a plugin does).
    pub(super) fn vgui_cursor_visible(&self) -> bool {
        self.hud.cursor_visible() || self.gameui.is_game_ui_active() || self.plugins.wants_cursor(self.chat.is_open())
    }

    /// client.dll `m_bRawInput`.
    pub(super) fn raw_input(&mut self) -> bool {
        self.mouse.raw_input(self.clock.realtime, || self.console.cvars.value("m_rawinput") != 0.0)
    }

    /// `CalculateMouseVisible` with the window's focus: the cursor hides and the window grabs it
    /// while the window is active and no popup takes mouse input. The client's own input skips
    /// mouse motion meanwhile (`MoveParams::cursor_visible`) but `mouseactive` stays set.
    /// Windows activates a minimised window before restoring it, and SDL takes no focus until it
    /// is restored (its `WM_ACTIVATE` passes a minimised activation by): a grab then would clip
    /// the cursor to the minimised window's off-screen rect, which winit keeps after the restore,
    /// so the grab waits for the window to come back.
    pub(super) fn sync_menu_cursor(&mut self) {
        let window = &self.output.window;
        let grab = self.input.mouse_active && !self.vgui_cursor_visible() && window.has_focus() && window.is_minimized() != Some(true);
        // SetCursor also switches SDL's relative mode when m_rawinput changed.
        let relative = self.console.cvars.value("m_rawinput") != 0.0;
        if grab != self.mouse.grabbed || grab && relative != self.mouse.relative {
            self.os_grab(grab);
        }
    }

    /// `--click`: the window's cursor-move and mouse-button paths for a scripted action
    /// (vgui2 sees the event first; the client menu only while GameUI is hidden).
    pub(super) fn scripted_mouse(&mut self, x: i32, y: i32, button: ScriptedMouse) {
        self.mouse.cursor = (x, y);
        self.hud.set_cursor(x, y);
        self.gameui.ui.cursor_moved(x, y);
        if button == ScriptedMouse::Move {
            return;
        }
        let code = if button == ScriptedMouse::Left { gs_vgui::keys::MOUSE_LEFT } else { gs_vgui::keys::MOUSE_RIGHT };
        let (t, s) = (self.console.cvars.value("sdl_double_click_time"), self.console.cvars.value("sdl_double_click_size"));
        self.vgui_input.mouse_down(&mut self.gameui.ui, code, (x, y), t, s);
        self.gameui.ui.mouse_released(code);
        if self.gameui.is_game_ui_active() {
            return;
        }
        if !self.hud.cursor_visible() {
            log::info!("mouse: no cursor, click ignored");
            return;
        }
        let (hud, mut eng) = self.hud_host();
        hud.click(x, y, button == ScriptedMouse::Left, &mut eng);
        if button == ScriptedMouse::Left {
            hud.release(x, y, &mut eng);
        }
    }

    /// `CGame::AppActivate`: activation runs ClearIOStates (every key released, the swallow
    /// marks cleared, IN_ClearStates); the client's mouse is activated or deactivated only while
    /// GameUI is hidden.
    pub(super) fn app_activate(&mut self, active: bool) {
        eprintln!("AppActive: {}", if active { "active" } else { "not active" });
        let game_ui = self.gameui.is_game_ui_active();
        if active {
            for key in 0..=255u8 {
                self.key_input(key, false, false);
            }
            self.swallowed = [false; 256];
            self.input.clear_mouse();
            if !game_ui {
                self.input.mouse_active = true;
                self.mouse.parms.activate();
            }
        } else if !game_ui && !self.output.hidden {
            self.input.mouse_active = false;
            self.mouse.parms.deactivate();
        }
        self.active_app = active || self.output.hidden;
        if !active && self.mouse.grabbed {
            self.os_grab(false);
        }
        if let Some(audio) = &mut self.audio {
            audio.music_pause(!active);
        }
    }

    /// While the MOTD page has the keyboard, the window gets no focus events: leaving the
    /// application and coming back (Windows gives the focus back to the page) show only in the
    /// foreground window.
    pub(super) fn poll_page_focus(&mut self) {
        if self.output.hidden || !self.engine.motd.shows_pages() {
            return;
        }
        let front = crate::ffi::is_foreground(&self.output.window);
        if self.page_focus && !front {
            self.page_focus = false;
            self.app_activate(false);
        } else if !self.active_app && front {
            self.page_focus = true;
            self.app_activate(true);
        }
    }

    /// SDL_TEXTINPUT: typed characters (no control codes) for the chat line and vgui2.
    pub(super) fn text_input(&mut self, text: &str) {
        if self.chat.is_open() {
            self.chat.text(text);
        }
        for ch in text.chars() {
            self.gameui.ui.key_typed(ch);
        }
    }

    /// `cle_Key_Event`: with the chat line open (`key_dest == key_message`) presses go to
    /// `Key_Message` (auto-repeat only for backspace). Otherwise `ClientDLL_Key_Event` runs for
    /// presses and for the release of a key it swallowed: BaseUI's VGUI filter, then the
    /// client's HUD menus; a swallowed press records `clientSwallowedDown` and a swallowed
    /// release runs no `-command`.
    pub(super) fn key_input(&mut self, key: u8, down: bool, repeat: bool) {
        if down && self.chat.is_open() {
            if (!repeat || key == 127)
                && let Some((line, privileged)) = self.chat.key(key)
            {
                if privileged { self.console.add_text(&line) } else { self.console.add_filtered_text(&line) }
            }
            if !repeat {
                self.key_taken(key, true, "the chat line");
            }
            return;
        }
        let k = usize::from(key);
        // With a plugin's buy menu up, escape is its back key, before GameUI's; with its team
        // menu up it closes it once a team is joined (before, GameUI comes up).
        let plugin_escape = key == gs_console::keys::K_ESCAPE
            && !self.gameui.is_game_ui_active()
            && match self.hud.viewport.open_menu() {
                Some(28 | 34) => self.plugins.replaces(cs_client::hud::HudElement::BuyMenu),
                Some(2) => self.plugins.replaces(cs_client::hud::HudElement::TeamMenu) && {
                    let (hud, eng) = self.hud_host();
                    hud.view_state(&eng).local_team != 0
                },
                _ => false,
            };
        if plugin_escape {
            if down {
                let (hud, mut eng) = self.hud_host();
                hud.menu_key(key, "cancelselect", &mut eng);
            }
            self.swallowed[k] = down && !repeat;
            return;
        }
        if !self.chat.is_open() && (down || self.swallowed[k]) {
            let toggle_key = self.toggle_console_engine_key();
            let filter = {
                let mut loader = hud_host::Loader { renderer: &mut self.renderer, fs: &self.fs };
                let mut s = gameui_host::VguiSurface::new(&mut self.vgui, &mut self.screen, &mut loader);
                self.gameui.key_event(down, i32::from(key), toggle_key, &mut s)
            };
            let consumed = match filter {
                gs_gameui::KeyFilter::Pass => false,
                gs_gameui::KeyFilter::SwallowedActivate => {
                    self.on_game_ui_activated();
                    true
                }
                gs_gameui::KeyFilter::Swallowed | gs_gameui::KeyFilter::SwallowedHide(_) => true,
            };
            let consumed = consumed || (down && self.hud.cursor_visible() && {
                let binding = self.console.bindings.get(key).to_owned();
                let (hud, mut eng) = self.hud_host();
                hud.menu_key(key, &binding, &mut eng)
            });
            if consumed {
                if !repeat {
                    self.key_taken(key, down, "the menu");
                }
                if down && !repeat {
                    self.swallowed[k] = true;
                }
                if !down {
                    self.swallowed[k] = false;
                }
                return;
            }
        }
        if !down {
            self.swallowed[k] = false;
        }
        // cle_Key_Event in a playback (not HLTV): a console key's press toggles the console
        // instead of running its binding.
        if down && self.client.demo_playing() && !self.client.spectator() && self.chat_key_dest_game() && is_console_key(key) {
            self.ui_ops.push(UiOp::ToggleConsole);
            return;
        }
        self.console.key_event(key, down, repeat);
    }

    /// A key transition something before the bindings took (`by`): a release still ends the
    /// `+command` its press started (`cle_Key_Event` runs every release); otherwise a key bound
    /// to `+use` gets a console line saying who took it.
    pub(super) fn key_taken(&mut self, key: u8, down: bool, by: &str) {
        if !down && self.console.release(key) {
            return;
        }
        if self.console.bindings.get(key).eq_ignore_ascii_case("+use") {
            crate::notify::con_printf(&format!("{}use {} ({key}): taken by {by}\n", if down { '+' } else { '-' }, gs_console::keys::key_name(key)));
        }
    }

    /// `g_ToggleConsoleKey`: the first engine key bound to `toggleconsole`.
    pub(super) fn toggle_console_engine_key(&self) -> i32 {
        (0..=255u8).find(|&k| self.console.bindings.get(k).eq_ignore_ascii_case("toggleconsole")).map_or(0, i32::from)
    }

    /// `CBaseUI::ActivateGameUI`'s client side: `HideClientUI` + `HideScoreBoard`.
    pub(super) fn on_game_ui_activated(&mut self) {
        let (hud, mut eng) = self.hud_host();
        hud.score(false, &mut eng);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m_rawinput_is_read_once_a_second_and_when_the_clock_goes_back() {
        let mut mouse = Mouse::new(None, MouseParms::startup(false));
        assert!(!mouse.raw_input(0.5, || true), "off until first read");
        assert!(mouse.raw_input(1.0, || true));
        assert!(mouse.raw_input(1.9, || false), "not read again within the second");
        assert!(!mouse.raw_input(2.0, || false));
        assert!(mouse.raw_input(1.5, || true));
    }
}
