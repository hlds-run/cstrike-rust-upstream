//! The host frame: its rate, `_Host_Frame`'s tick, the screen update, the profiling cvars, and
//! screenshots.

use super::*;
use super::clock::Step;
use super::script::Act;

/// `gl_texturemode` and `r_prefertexturefiltering` as their change hooks last saw them.
#[derive(Debug)]
pub(super) struct Filtering {
    mode: String,
    preferred: f32,
}

impl Default for Filtering {
    /// Empty: the first frame applies `gl_texturemode` with the configured `gl_ansio`, as
    /// config.cfg's `Cvar_Set` of it does.
    fn default() -> Self {
        Filtering { mode: String::new(), preferred: 1.0 }
    }
}

impl Running {
    /// `Host_FilterTime`'s rate: `fps_max`, 31 while connecting, at least 0.5, at most 100
    /// unless `fps_override`, at least 20 on a multiplayer server, 100 with `gl_vsync` unless
    /// `fps_override`.
    fn host_fps(&self) -> f64 {
        let cv = &self.console.cvars;
        let mut fps = f64::from(cv.value("fps_max"));
        if !matches!(
            self.client.state(),
            gs_client::State::Disconnected | gs_client::State::Active
        ) {
            fps = 31.0;
        }
        fps = fps.max(0.5);
        let no_override = cv.value("fps_override") == 0.0;
        if no_override {
            fps = fps.min(100.0);
        }
        if self.client.protocol().maxclients > 1 {
            fps = fps.max(20.0);
        }
        if cv.value("gl_vsync") != 0.0 && no_override {
            fps = 100.0;
        }
        fps
    }

    /// How the host frames step now: `host_framerate` fixes the step in single player and in
    /// demo playback, without the limiter.
    fn step(&self) -> Step {
        let framerate = f64::from(self.console.cvars.value("host_framerate"));
        if framerate > 0.0 && (self.client.protocol().maxclients == 1 || self.client.demo_playing()) {
            Step::Fixed(framerate)
        } else if self.client.demo.timedemo() {
            Step::Free
        } else {
            Step::Limited(self.host_fps())
        }
    }

    /// `CEngine::Frame` → `Host_FilterTime`: whether this loop iteration is a host frame.
    pub(super) fn filter_time(&mut self) -> bool {
        let (timescale, step) = (f64::from(self.client.sys_timescale()), self.step());
        self.clock.filter(Instant::now(), timescale, step)
    }

    /// When the next loop iteration is due.
    pub(super) fn next_loop(&self) -> Instant {
        self.clock.next_loop(self.active_app, f64::from(self.client.sys_timescale()), self.step())
    }

    /// `CL_CreateMove` for this frame into the client's next command. The view turns every
    /// frame; what frames that made no command pressed (a plugin's run) goes into the next one.
    fn create_move(&mut self, command: Option<f64>) {
        let frame = self.client.protocol().current_frame();
        let cd = &frame.clientdata;
        let playernum = usize::from(self.client.protocol().playernum);
        let noclip = self
            .client
            .entities()
            .get(playernum + 1)
            .is_some_and(|e| e.curstate.movetype() == MOVETYPE_NOCLIP);
        let cvars = &self.console.cvars;
        let default_fov = cvars.value("default_fov") as i32;
        let params = MoveParams {
            cvars,
            frametime: self.clock.frametime as f32,
            active: self.client.state() == State::Active,
            maxspeed: cd.maxspeed(),
            health: self.hud.health(),
            intermission: self.client.level().intermission != 0,
            hud_sensitivity: hud_mouse_sensitivity(cvars, self.last_fov as i32),
            hud_fov: if self.hud.fov != 0 {
                self.hud.fov
            } else {
                default_fov
            },
            noclip,
            time: self.client.time(),
            cursor_visible: self.vgui_cursor_visible(),
        };
        let mut va = self.angles.to_array();
        let mut cmd = self.input.create_move(&params, &mut va);
        self.between.merge(&mut cmd, command.is_some());
        self.angles = Vec3::from(va);
        self.client.viewangles = va;
        self.client.next_cmd = cmd;
    }

    /// [`cs_plugin::Plugin::drive`]: in the game, a plugin may take this frame's command over
    /// (its view, moves, buttons, and the seconds it covers, or none made this frame), or else
    /// turn the yaw the player's own goes out with ([`cs_plugin::Plugin::steer`]); the command
    /// and the frame time to send it with.
    fn drive(&mut self, command: Option<f64>, dt: f64) -> (Option<f64>, f64) {
        // The newest command's own state: the view's is lerped past it toward now and smoothed.
        let sim = self.client.predicted();
        if self.client.state() != State::Active || self.client.spectator() || !sim.valid {
            return (command, dt);
        }
        let map = self
            .client
            .server_info()
            .map_or("", |i| i.map_model.as_str());
        let map = map.strip_prefix("maps/").unwrap_or(map);
        let client = &self.client;
        // PM_STUDIO_IGNORE: the world and the solid brush entities.
        let clear = |a: [f32; 3], b: [f32; 3], hull: i32| {
            client
                .trace(a, b, hull, 1)
                .is_some_and(|t| t.fraction >= 1.0 && !t.startsolid)
        };
        let player = cs_plugin::DriveIn {
            realtime: self.clock.realtime,
            frametime: dt,
            map: map.strip_suffix(".bsp").unwrap_or(map),
            origin: sim.origin,
            velocity: sim.velocity,
            angles: self.angles.to_array(),
            on_ground: sim.onground != -1,
            ducked: sim.usehull == 1,
            free: sim.waterlevel >= 2 || sim.movetype == gs_pmove::movetype::FLY,
            maxspeed: self.client.protocol().current_frame().clientdata.maxspeed(),
            airaccelerate: self.client.airaccelerate(),
            in_flight: self.client.netchan().map_or(0, |c| {
                c.outgoing_sequence.wrapping_sub(c.incoming_acknowledged)
            }),
            stamina: sim.stamina,
            server: self.client.netchan().map(|c| c.remote),
            clear: &clear,
        };
        let host = self.output.plugin_host(&self.fs, &self.console, &self.screen.localize, &self.plugin_commands);
        let Some(drive) = self.plugins.drive(&host, &player) else {
            let cmd = &self.client.next_cmd;
            let mut own = cs_plugin::DriveCommand {
                forwardmove: cmd.forwardmove,
                sidemove: cmd.sidemove,
                buttons: cmd.buttons,
                seconds: dt,
            };
            self.plugins.adjust_move(&host, &player, &mut own);
            let yaw = self.plugins.steer(&host, &player, &own);
            self.client.next_cmd.forwardmove = own.forwardmove;
            self.client.next_cmd.sidemove = own.sidemove;
            self.client.next_cmd.buttons = own.buttons;
            if let Some(yaw) = yaw {
                self.client.next_cmd.viewangles[1] = yaw;
            }
            return (command, dt);
        };
        self.angles = Vec3::from(drive.angles);
        self.client.viewangles = drive.angles;
        let cmd = &mut self.client.next_cmd;
        cmd.viewangles = drive.angles;
        cmd.upmove = 0.0;
        match drive.command {
            Some(c) => {
                (cmd.forwardmove, cmd.sidemove, cmd.buttons) =
                    (c.forwardmove, c.sidemove, c.buttons);
                (Some(c.seconds), c.seconds)
            }
            None => {
                (cmd.forwardmove, cmd.sidemove, cmd.buttons) = (0.0, 0.0, 0);
                (None, dt)
            }
        }
    }

    fn tick(&mut self, event_loop: &ActiveEventLoop) {
        // host_frametime from Host_FilterTime (filter_time ran first).
        let dt = self.clock.frametime;
        let t = self.clock.realtime;
        self.engine.frametime = dt;
        self.engine.realtime = t;
        // SCR_CalcRefdef: viewsize's value is forced back to 120 (the string stays).
        self.console.cvars.set_value_only("viewsize", 120.0);
        if let Some((pitch, yaw)) = self.script.look(t) {
            self.angles = Vec3::new(pitch, yaw, 0.0);
        }
        // Console input: the terminal, then the script.
        while let Ok(line) = self.terminal.try_recv() {
            self.console.add_text(&format!("{line}\n"));
        }
        for act in self.script.input(t) {
            self.act(act);
        }
        // _Host_Frame: SystemWrapper_RunFrame, CL_CheckClientState, Cbuf_Execute, HUD think,
        // CL_Move, then packets.
        self.run_demo_modules(dt);
        self.client.check_client_state();
        self.run_console();
        self.drain_module_log();
        self.hud_think();
        self.sync_menu_cursor();
        // CL_Move makes the frame's command; an HLTV camera is moved by it every frame too.
        let command = Some(dt);
        // ClientDLL_CreateMove runs only inside CL_Move from ca_uninitialized on (impulse and
        // weapon select typed before then wait for it).
        if self.client.state() >= State::Uninitialized {
            self.create_move(command);
        }
        // A plugin driving the player (a run played for them) takes the command and its time.
        let (command, dt) = self.drive(command, dt);
        // cl_predfix: the server switches weapons on a `lastinv` that goes with this frame's
        // command before running it; the prediction runs that switch as the command's own.
        if std::mem::take(&mut self.engine.lastinv) && self.client.config.pred_fix {
            self.client.next_switch = u8::try_from(self.weapons.last_inv_target()).unwrap_or(0);
        }
        // The client DLL's globals HUD_PostRunCmd reads during this frame's prediction.
        let cd_user1 = self.hud.state.user1;
        self.weapons.inputs = WeaponInputs {
            v_angles: self.last_view_angles,
            viewheight: self.client.sim().viewheight,
            health: self.hud.health(),
            observer_mode: cd_user1,
            last_fov: self.last_fov as i32,
        };
        // Con_Printf records the notify line with developer on in any client state but 0.
        let record = self.console.cvars.value("developer") != 0.0
            && self.client.state() != State::Disconnected;
        notify::set_frame(t, record);
        gs_common::conprint::set_developer(self.console.cvars.value("developer") != 0.0);
        let loopback = self.console.cvars.value("voice_loopback") != 0.0;
        // HUD_TxferPredictionData's source for an HLTV client.
        self.client.hud_users = [
            self.hud.state.user1,
            self.hud.state.user2,
            self.hud.state.user3,
        ];
        self.client.filter_stuff_cmd = self.console.cvars.value("cl_filterstuffcmd") > 0.0;
        let next_sequence = self.client.netchan().map_or(0, |chan| chan.outgoing_sequence);
        let buttons = self.client.next_cmd.buttons;
        self.client.move_sequence = self.plugins.move_sequence(next_sequence, buttons);
        // Not in the original: a plugin may hold this frame's command back.
        self.client.choke = self.plugins.choke(&self.console.cvars);
        self.client.zero_msec = self.plugins.zero_msec(&self.console.cvars);
        self.client.move_new_commands = self.plugins.move_new_commands(&self.console.cvars);
        self.client.move_ack_latency = self.plugins.move_ack_latency();
        self.client
            .set_plugin_resources(self.plugins.custom_resources());
        self.client.send(
            t,
            dt,
            command,
            &mut self.weapons,
            &mut VoiceSendHost {
                audio: self.audio.as_mut(),
                loopback,
                plugins: Some(&mut self.plugins),
            },
        );
        if self.client.take_sent_move() {
            self.plugins.move_sent();
        }
        // ClientDLL_Frame (HUD_Frame → CVoiceStatus::Frame) after CL_Move: what it queues leaves
        // with the next frame's command.
        {
            let (hud, mut eng) = self.hud_host();
            hud.frame(&mut eng);
        }
        let console = &self.console;
        self.client.receive(&mut self.weapons, &|name| {
            console::cvar_reply(console, name)
        });
        // The plugins' frame, with the game's connection as this frame left it.
        {
            let host = self.output.plugin_host(&self.fs, &self.console, &self.screen.localize, &self.plugin_commands);
            let connected = self.client.state() >= State::Connected;
            let sim = self.client.sim();
            let player =
                (self.client.state() == State::Active && !self.client.spectator() && sim.valid)
                    .then(|| cs_plugin::PlayerMove {
                        entity: usize::from(self.client.protocol().playernum) + 1,
                        origin: sim.origin,
                        velocity: sim.velocity,
                        angles: self.angles.to_array(),
                        buttons: self.client.next_cmd.buttons,
                        forwardmove: self.client.next_cmd.forwardmove,
                        sidemove: self.client.next_cmd.sidemove,
                        on_ground: sim.onground != -1,
                        ducked: sim.usehull == 1,
                    });
            let client = &self.client;
            let seen = |n: usize| client.player_in_view(n).map(cs_plugin::PlayerSeen::of);
            let frame = cs_plugin::ClientFrame {
                realtime: t,
                frametime: dt,
                server: self.client.server_addr().filter(|_| connected),
                config: &self.client.config,
                ex_interp: self.client.ex_interp,
                cvar_reply: &|name| console::cvar_reply(console, name),
                player,
                seen: &seen,
            };
            self.plugins.frame(&host, &frame);
        }
        self.plugin_world_images();
        self.drain_module_log();
        if self.client.take_connection_problem() {
            self.nprint
                .nxprintf(0, 1.0, [1.0, 0.2, 0.0], "WARNING:  Connection Problem", t);
        }
        self.client_events.holding_shield = self.weapons.globals.holding_shield;
        self.client_events.gun_smoke = self.hud.render_gun_smoke;
        // cl.time / cl.oldtime for this frame's effects (CL_DecayLights runs after the screen
        // update); the effect cvars and r_decals as they stand now.
        self.effects
            .set_time(self.client.time(), self.client.old_time());
        self.client_events
            .smokes
            .run(self.client.time(), t, self.paused);
        {
            let cv = &self.console.cvars;
            let c = &mut self.effects.cvars;
            c.tracerspeed = cv.value("tracerspeed");
            c.traceroffset = cv.value("traceroffset");
            c.tracerlength = cv.value("tracerlength");
            c.tracerred = cv.value("tracerred");
            c.tracergreen = cv.value("tracergreen");
            c.tracerblue = cv.value("tracerblue");
            c.traceralpha = cv.value("traceralpha");
            c.violence_hblood = cv.value("violence_hblood") != 0.0;
            c.violence_ablood = cv.value("violence_ablood") != 0.0;
            c.r_decals = cv.value("r_decals") != 0.0;
            self.renderer
                .set_decal_limit((cv.value("r_decals").max(0.0) as usize).min(4096));
        }
        self.handle_events();
        // HUD_ProcessPlayerState for the local player: g_iUser1..3 from its state, whose iuser
        // fields HUD_TxferLocalOverrides took from the clientdata.
        if self.client.take_local_player_update() {
            let cd = &self.client.protocol().current_frame().clientdata;
            let users = [cd.iuser1(), cd.iuser2(), cd.iuser3()];
            self.hud.process_player_state(users);
        }
        // MsgFunc_ViewMode → CAM_ToFirstPerson.
        if std::mem::take(&mut self.hud.view_mode) {
            let effect = self.input.cam.enter_first_person();
            console::apply_cam_effect(&mut self.console, effect);
        }
        // ClientDLL_CAM_Think from cls.state 2 on; the ideal angles and distance are value-only
        // writes.
        if self.client.state() >= gs_client::State::Connecting {
            let maxclients = i32::from(self.client.protocol().maxclients);
            let center = self.output.window_center();
            let (effect, ideal) = self.input.cam.think(
                &self.console.cvars,
                maxclients,
                self.angles.to_array(),
                center,
            );
            console::apply_cam_effect(&mut self.console, effect);
            if let Some([pitch, yaw, dist]) = ideal {
                self.console.cvars.set_value_only("cam_idealpitch", pitch);
                self.console.cvars.set_value_only("cam_idealyaw", yaw);
                self.console.cvars.set_value_only("cam_idealdist", dist);
            }
        }
        // CL_MoveSpectatorCamera (after CAM_Think): the HLTV camera pmove.
        let mut jump = self.hud.take_spectator_jump();
        self.client
            .move_spectator_camera(&mut jump, &mut self.weapons);
        self.hud.restore_spectator_jump(jump);
        self.apply_observer_requests();
        // Voice_Idle after this frame's packets, then the HUD_VoiceStatus calls it queued.
        if let Some(audio) = &mut self.audio {
            audio.voice_idle(&self.console, dt as f32);
        }
        self.voice_output();
        self.tell_plugins();
        self.pending_shots.extend(self.script.shots(t));
        self.quit |= self.script.quits(t);
        if self.quit {
            self.shutdown();
            event_loop.exit();
        }
    }

    /// An act of the script, as the window's events and the terminal bring the player's.
    fn act(&mut self, act: Act) {
        match act {
            Act::Console(text) => self.console.add_text(&text),
            Act::Key(key) => {
                log::info!("key: {}", gs_console::keys::key_name(key));
                // As `window_event`: the engine's Key_Event, then vgui2's KEYDOWN/KEYUP.
                let vcode = gameui_host::engine_key_to_vgui(i32::from(key));
                for down in [true, false] {
                    self.key_input(key, down, false);
                    self.vgui_input
                        .key(&mut self.gameui.ui, vcode, KeyCode::Fn, down);
                }
            }
            Act::Type(ch) => {
                log::info!("type: {ch:?}");
                self.text_input(ch.encode_utf8(&mut [0; 4]));
            }
            Act::Mouse(x, y, button) => {
                log::info!("mouse: {button:?} at {x},{y}");
                self.scripted_mouse(x, y, button);
            }
        }
    }

    /// `Host_Shutdown`: `Host_WriteConfiguration` (`config.cfg`; the windowless test harness
    /// does not persist its test settings), `Voice_Deinit` (recording stopped, capture files
    /// written), disconnect, the client DLL's static destructors (`CVoiceStatus` saves the voice
    /// bans), then `VGui_Shutdown` (GameUI's platform modules and user config; not persisted by
    /// the test harness either).
    pub(super) fn shutdown(&mut self) {
        // Sys_ShutdownGame: IN_DeactivateMouse before Host_Shutdown.
        self.input.mouse_active = false;
        self.mouse.parms.deactivate();
        if !self.output.hidden {
            // Host_WriteConfiguration's registry side: `rate`, and the name unless a placeholder.
            crate::registry::set_steam_string("Rate", self.console.cvars.string("rate"));
            let name = self.console.cvars.string("name");
            if !name.is_empty()
                && !name.eq_ignore_ascii_case("unnamed")
                && !name.eq_ignore_ascii_case("player")
            {
                crate::registry::set_steam_string("LastGameNameUsed", name);
            }
            match self.console.config_text(&self.client.config.userinfo) {
                Some(text) => {
                    if let Err(e) = self.fs.write(
                        "config.cfg",
                        PathId::GameConfig,
                        &gs_common::bytestr::encode(&text),
                    ) {
                        log::warn!("Couldn't write config.cfg: {e}");
                    }
                }
                None => notify::con_printf("skipping config.cfg output, no keys bound\n"),
            }
        }
        if let Some(audio) = &mut self.audio {
            audio.voice_shutdown();
            audio.music_shutdown();
        }
        self.voice_output();
        self.client.disconnect("quit");
        self.client.demo_shutdown();
        self.end_plugins();
        let (hud, mut eng) = self.hud_host();
        hud.shutdown(&mut eng);
        if !self.output.hidden {
            let mut loader = hud_host::Loader {
                renderer: &mut self.renderer,
                fs: &self.fs,
            };
            let mut s =
                gameui_host::VguiSurface::new(&mut self.vgui, &mut self.screen, &mut loader);
            self.gameui.shutdown(&mut s);
        }
    }

    /// The voice engine's queued `HUD_VoiceStatus` calls (in order) and console prints.
    fn voice_output(&mut self) {
        let Some(audio) = &mut self.audio else { return };
        let (events, prints) = audio.take_voice_output();
        prints.iter().for_each(|p| notify::con_printf(p));
        if events.is_empty() {
            return;
        }
        let (hud, mut eng) = self.hud_host();
        for (ent, talking) in events {
            hud.voice_status(ent, talking, &mut eng);
        }
    }

    /// The change hooks of `r_prefertexturefiltering` (0 → `gl_texturemode GL_NEAREST`, else
    /// `GL_LINEAR_MIPMAP_LINEAR`) and `gl_texturemode` (`Draw_TextureMode_f`: the filters and
    /// `gl_ansio` onto every mipmapped texture), run when either value changed
    /// (render.md §A.13.3).
    fn texture_mode_hooks(&mut self) {
        let prefer = self.console.cvars.value("r_prefertexturefiltering");
        if prefer != self.filtering.preferred {
            self.filtering.preferred = prefer;
            let mode = if prefer == 0.0 {
                "GL_NEAREST"
            } else {
                "GL_LINEAR_MIPMAP_LINEAR"
            };
            self.console.cvars.direct_set("gl_texturemode", mode);
        }
        let name = self.console.cvars.string("gl_texturemode");
        if name == self.filtering.mode {
            return;
        }
        self.filtering.mode = name.to_owned();
        let Some(mode) = TextureMode::from_name(name) else {
            notify::con_printf("bad filter name\n");
            return;
        };
        let nearest = name.eq_ignore_ascii_case("GL_NEAREST");
        self.renderer
            .set_texture_mode(mode, self.console.cvars.value("gl_ansio"));
        // GL_NEAREST turns r_prefertexturefiltering off; its hook sets GL_NEAREST once more.
        if nearest && self.console.cvars.value("r_prefertexturefiltering") == 1.0 {
            self.console
                .cvars
                .direct_set("r_prefertexturefiltering", "0");
            self.filtering.preferred = 0.0;
        }
    }

    /// One host frame: `_Host_Frame`'s work, the screen update, then `CL_DecayLights` and the
    /// frame's end (`startmovie`'s snapshot, `CL_GGSpeeds`, `host_framecount++`,
    /// `CL_AdjustClock`).
    pub(super) fn host_frame(&mut self, event_loop: &ActiveEventLoop) {
        let t1 = Instant::now();
        // No local server: SV_Frame's two stamps are back to back.
        let t2 = Instant::now();
        self.tend_plugins();
        self.tick(event_loop);
        let t3 = Instant::now();
        self.texture_mode_hooks();
        self.draw();
        let t4 = Instant::now();
        self.effects.decay_lights();
        let end = Instant::now();
        self.host_speeds([self.clock.speeds_prev_end, t1, t2, t3, t4, end]);
        self.clock.speeds_prev_end = end;
        self.client.end_frame(self.clock.realtime as f32, false);
    }

    /// `host_speeds`: the frame's stamps as milliseconds, from the previous frame's end
    /// (engine-core.md §4); `ents` counts a local server's edicts, so it is 0 here.
    fn host_speeds(&self, [prev_end, t1, t2, t3, t4, end]: [Instant; 6]) {
        if self.console.cvars.value("host_speeds") == 0.0 {
            return;
        }
        let ms =
            |a: Instant, b: Instant| (b.saturating_duration_since(a).as_secs_f64() * 1000.0) as f32;
        let (host, sv, cl, gfx, snd) = (
            ms(prev_end, t1),
            ms(t1, t2),
            ms(t2, t3),
            ms(t3, t4),
            ms(t4, end),
        );
        let total = f64::from(host + sv + cl + gfx + snd) / 1000.0;
        let fps = if total >= 0.0001 { 1.0 / total } else { 999.0 };
        // `%3.0f` of the MSVC CRT rounds halves away from zero.
        let f = |v: f32| format!("{:3.0}", f64::from(v).round());
        notify::con_printf(&format!(
            "{:3} fps -- host({}) sv({}) cl({}) gfx({}) snd({}) ents(0)\n",
            fps as i32,
            f(host),
            f(sv),
            f(cl),
            f(gfx),
            f(snd)
        ));
    }

    /// `Host_Frame`'s `host_profile`: every call (also one the limiter skips) is timed, and
    /// each 1000 print their average; a remote client has no server clients to count.
    pub(super) fn host_profile(&mut self, elapsed: Duration) {
        if self.console.cvars.value("host_profile") == 0.0 {
            return;
        }
        if let Some(avg) = self.clock.profiled(elapsed) {
            notify::con_printf(&format!("host_profile: {:2} clients {avg:2} msec\n", 0));
        }
    }

    /// `V_CheckGamma`'s per-frame twin (`sub_10232360`, at the top of `SCR_UpdateScreen`): in
    /// Counter-Strike `lightgamma 2.5` and `texgamma 2.0` are forced, `gamma` is held to
    /// [1.8, 3], `brightness` to [0, 100] (2 with more than one client), all by DirectSet; the
    /// renderer rebuilds its tables and lightmaps when any changed (render.md §A.3).
    fn check_gamma(&mut self) {
        let multiplayer = self.client.protocol().maxclients > 1;
        let cvars = &mut self.console.cvars;
        let raw = gs_render::gamma::GammaSettings {
            gamma: cvars.value("gamma"),
            lightgamma: 2.5,
            texgamma: 2.0,
            brightness: cvars.value("brightness"),
        };
        let settings = raw.clamped(multiplayer);
        for (name, value) in [
            ("gamma", settings.gamma),
            ("lightgamma", settings.lightgamma),
            ("texgamma", settings.texgamma),
            ("brightness", settings.brightness),
        ] {
            if cvars.value(name) != value {
                cvars.direct_set(name, &gs_console::cvar::format_value(value));
            }
        }
        self.renderer.set_gamma(settings);
    }

    fn draw(&mut self) {
        self.check_gamma();
        let size = self.output.vid;
        if let Some(offscreen) = &self.output.offscreen {
            // Windowless: the same frame into an invisible target, nothing presented.
            let target = offscreen.create_view(&Default::default());
            let frame = self.build_scene();
            self.renderer.render(&target, size, &frame.view, &frame.scene, frame.inset());
            self.draw_plugin_overlay(&target, size);
            self.take_screenshots(&frame);
            self.output.offscreen_frame_latency();
            return;
        }
        let Some(image) = self.output.window_frame(&self.console.cvars) else {
            self.skip_scene();
            return;
        };
        let target = image.texture.create_view(&Default::default());
        let frame = self.build_scene();
        // GL_EndRendering: a mode-sized FBO goes into the letterbox rectangle of the window.
        let fbo = self.output.fbo.as_ref().map(|(fbo, _)| fbo.create_view(&Default::default()));
        self.renderer.render(fbo.as_ref().unwrap_or(&target), size, &frame.view, &frame.scene, frame.inset());
        let letterbox = fbo.and_then(|picture| self.output.present_fbo(&picture, &target, &self.console.cvars));
        self.place_motd_page(letterbox);
        self.draw_plugin_overlay(&target, (self.output.config.width, self.output.config.height));
        self.output.swap(image, self.clock.start, &self.console.cvars);
        self.take_screenshots(&frame);
    }

    /// What the plugins draw over the frame; one that takes or gives back the mouse does so at
    /// once.
    fn draw_plugin_overlay(&mut self, target: &wgpu::TextureView, size: (u32, u32)) {
        let chat_open = self.chat.is_open();
        let cursor = self.plugins.wants_cursor(chat_open);
        let host = self.output.plugin_host(&self.fs, &self.console, &self.screen.localize, &self.plugin_commands);
        self.plugins.overlay(&host, target, size);
        if self.plugins.wants_cursor(chat_open) != cursor {
            self.sync_menu_cursor();
        }
    }

    /// The MOTD page over the `Message` control where this frame shows it, or where a plugin's
    /// text window in its place shows it (through the letterbox rectangle `letterbox`, its
    /// position and size, in fullscreen), hidden while GameUI or the console is up: the original
    /// draws them over it.
    fn place_motd_page(&mut self, letterbox: Option<(i32, i32, i32, i32)>) {
        if !self.engine.motd.shows_pages() {
            return;
        }
        let covered = self.gameui.is_game_ui_active() || self.gameui.is_console_visible();
        let (vw, vh) = (self.output.vid.0.max(1) as i32, self.output.vid.1.max(1) as i32);
        let page = if self
            .plugins
            .replaces(cs_client::hud::HudElement::TextWindow)
        {
            self.plugins.motd_page_rect()
        } else {
            self.hud.viewport.motd_rect()
        };
        let rect = page
            .filter(|_| !covered)
            .map(|(x, y, w, h)| match letterbox {
                Some((lx, ly, lw, lh)) => {
                    (lx + x * lw / vw, ly + y * lh / vh, w * lw / vw, h * lh / vh)
                }
                None => (x, y, w, h),
            });
        self.engine.motd.place(rect);
        if rect.is_none() && self.page_focus {
            self.engine.motd.focus_game();
        }
    }

    fn take_screenshots(&mut self, frame_scene: &FrameScene) {
        for path in std::mem::take(&mut self.pending_shots) {
            match self.screenshot(frame_scene, &path) {
                Ok(()) => println!("screenshot {}", path.display()),
                Err(e) => log::error!("screenshot: {e:#}"),
            }
        }
        for op in std::mem::take(&mut self.engine.captures) {
            // The original's write failures are Sys_Errors; here they are printed.
            if let Err(e) = self.engine_capture(op, frame_scene) {
                notify::con_printf(&format!("{e:#}\n"));
            }
        }
        // startmovie: VID_TakeSnapshot("%s%05d.bmp") after each screen update.
        let movie_name = self.movie.as_mut().map(|movie| {
            movie.counter += 1;
            format!("{}{:05}.bmp", movie.name, movie.counter - 1)
        });
        if let Some(name) = movie_name {
            let res = self
                .fs
                .write_path(&name, PathId::GameConfig)
                .map_err(anyhow::Error::from)
                .and_then(|path| Ok((self.capture_window(frame_scene)?, path)))
                .and_then(|(image, path)| save_bmp(&image, &path));
            if let Err(e) = res {
                log::warn!("startmovie {name}: {e:#}");
            }
        }
    }

    /// The picture `VID_TakeSnapshot` / `SCR_ScreenShot_f` read back: the presented window
    /// (the letterboxed FBO in fullscreen), else the frame at `vid`.
    fn capture_window(&mut self, frame: &FrameScene) -> Result<gs_assets::RgbaImage> {
        Ok(match &self.output.fbo {
            Some((_, present)) => {
                let (rect, _) = self.output.letterbox(&self.console.cvars);
                capture::capture_presented(
                    &mut self.renderer,
                    present,
                    self.output.vid,
                    (self.output.config.width, self.output.config.height),
                    rect,
                    &frame.view,
                    &frame.scene,
                    frame.inset(),
                )?
            }
            None => capture::capture(
                &mut self.renderer,
                self.output.vid,
                &frame.view,
                &frame.scene,
                frame.inset(),
            )?,
        })
    }

    /// A capture an engine command queued (`snapshot`, `screenshot`, `envmap`, `timerefresh`),
    /// from the frame just drawn.
    fn engine_capture(
        &mut self,
        op: crate::engine_cmds::CaptureOp,
        frame: &FrameScene,
    ) -> Result<()> {
        use crate::engine_cmds::CaptureOp;
        let size = self.output.vid;
        match op {
            CaptureOp::Snapshot(name) => {
                let path = self.fs.write_path(&name, PathId::GameConfig)?;
                let image = self.capture_window(frame)?;
                save_bmp(&image, &path)
            }
            CaptureOp::Screenshot(name) => {
                let path = self.fs.write_path(&name, PathId::GameConfig)?;
                let image = self.capture_window(frame)?;
                crate::shot::save_tga(&image, &path)?;
                notify::con_printf(&format!("Wrote {name}\n"));
                Ok(())
            }
            // Six S×S views (S = gl_envmapsize, 256) from the current origin without the view
            // model; the angles are left at the last view's (yaw 0, pitch 90).
            CaptureOp::Envmap(base) => {
                const S: u32 = 256;
                let mut scene = frame.scene.clone();
                scene.studios.retain(|s| !s.view_model);
                for (pitch, yaw, suffix) in [
                    (0.0, 0.0, "rt"),
                    (0.0, 90.0, "bk"),
                    (0.0, 180.0, "lf"),
                    (0.0, 270.0, "ft"),
                    (-90.0, 0.0, "up"),
                    (90.0, 0.0, "dn"),
                ] {
                    let mut view = frame.view.clone();
                    view.angles = Vec3::new(pitch, yaw, 0.0);
                    let name = format!("{base}{suffix}.bmp");
                    let path = self.fs.write_path(&name, PathId::GameConfig)?;
                    let image = capture::capture(&mut self.renderer, (S, S), &view, &scene, None)?;
                    save_bmp(&image, &path)?;
                }
                Ok(())
            }
            // 128 views around the yaw between two GPU waits; the times are floats.
            CaptureOp::TimeRefresh => {
                let views: Vec<_> = (0..128)
                    .map(|i| {
                        let mut view = frame.view.clone();
                        view.angles.y = (f64::from(i) * 0.0078125 * 360.0) as f32;
                        view
                    })
                    .collect();
                capture::render_views(&mut self.renderer, size, &[], &frame.scene)?;
                let t0 = self.clock.start.elapsed().as_secs_f64() as f32;
                capture::render_views(&mut self.renderer, size, &views, &frame.scene)?;
                let dt = self.clock.start.elapsed().as_secs_f64() as f32 - t0;
                notify::con_printf(&format!(
                    "{:.6} seconds ({:.6} fps)\n",
                    f64::from(dt),
                    f64::from(128.0f32 / dt)
                ));
                Ok(())
            }
        }
    }

    fn screenshot(&mut self, frame: &FrameScene, path: &std::path::Path) -> Result<()> {
        let size = self.output.vid;
        let image = capture::capture(
            &mut self.renderer,
            size,
            &frame.view,
            &frame.scene,
            frame.inset(),
        )?;
        let (o, a) = (frame.view.origin, frame.view.angles);
        log::info!(
            "{}: pos {:.1} {:.1} {:.1} ang {:.1} {:.1} {:.1}, {} models",
            path.display(),
            o.x,
            o.y,
            o.z,
            a.x,
            a.y,
            a.z,
            frame.scene.studios.len()
        );
        save_png(&image, path)
    }
}

/// What frames between commands pressed, for the next command: buttons that were not down in
/// the last command (a tap between commands still reaches the server), and the impulse and
/// weapon selection.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Between {
    buttons: u16,
    last_buttons: u16,
    impulse: u8,
    weaponselect: u8,
}

impl Between {
    /// Adds the presses of the frames since the last command to this frame's `cmd`; the frame
    /// that `makes` the command starts over.
    fn merge(&mut self, cmd: &mut gs_protocol::structs::UserCmd, makes: bool) {
        cmd.buttons |= self.buttons;
        if cmd.impulse == 0 {
            cmd.impulse = self.impulse;
        }
        if cmd.weaponselect == 0 {
            cmd.weaponselect = self.weaponselect;
        }
        *self = if makes {
            Between {
                last_buttons: cmd.buttons,
                ..Between::default()
            }
        } else {
            Between {
                buttons: cmd.buttons & !self.last_buttons,
                impulse: cmd.impulse,
                weaponselect: cmd.weaponselect,
                ..*self
            }
        };
    }
}
