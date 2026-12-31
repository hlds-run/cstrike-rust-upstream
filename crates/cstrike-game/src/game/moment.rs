//! What goes on in every host frame, its picture drawn or not: `CL_EmitEntities` (entity
//! linking, link effects, temp entity update, the client events with their sounds) and
//! `V_CalcRefdef`.

use super::*;
use cs_client::view::RefDef;
use cs_client::weapons::damage::Attack;
use gs_protocol::messages::MoveVars;
use gs_protocol::structs::ClientData;

/// `OBS_IN_EYE` and `OBS_ROAMING`.
const IN_EYE: i32 = 4;
const ROAMING: i32 = 3;
/// `spec_pip`'s `INSET_IN_EYE`: the inset looks through the eyes of the player watched.
const PIP_IN_EYE: f32 = 2.0;
/// `MOVETYPE_FOLLOW`.
const MOVETYPE_FOLLOW: i32 = 12;

/// A camera's place and angles.
type Camera = ([f32; 3], [f32; 3]);
/// A bullet's way: from where to where.
type Line = ([f32; 3], [f32; 3]);

/// Whom the view looks at (`HUD_ProcessPlayerState`, or chosen locally on an HLTV connection).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Watch {
    /// `g_iUser1..3`: the observer mode (0: playing), the player watched, the second one.
    pub users: [i32; 3],
    /// The connection is HLTV's.
    pub hltv: bool,
}

impl Watch {
    pub(super) fn playing(self) -> bool {
        self.users[0] == 0
    }

    /// Through the eyes of the player watched.
    fn in_eye(self) -> bool {
        self.users[0] == IN_EYE
    }

    /// The player watched.
    pub(super) fn target(self) -> Option<usize> {
        usize::try_from(self.users[1]).ok()
    }

    /// The player the view is of: the `local` one, or the one watched in-eye (0: none).
    fn viewed(self, local: usize) -> usize {
        if self.playing() {
            local
        } else {
            self.target().filter(|_| self.in_eye()).unwrap_or(0)
        }
    }

    /// The player the view looks out of (the `local` one while `alive`, or the one watched
    /// in-eye, with `pip` for `spec_pip`), whom the engine does not draw.
    fn looks_out_of(self, local: usize, alive: bool, pip: f32) -> Option<usize> {
        if self.playing() {
            alive.then_some(local)
        } else {
            self.target().filter(|&p| self.in_eye() && pip != PIP_IN_EYE && p != 0)
        }
    }

    /// `HUD_AddEntity` hides entity `index`: in-eye, the observed player's own model.
    fn hides(self, index: usize, pip: f32) -> bool {
        !self.playing() && (self.in_eye() || pip == PIP_IN_EYE) && index as i32 == self.users[1]
    }
}

/// The local player as the view goes by them (`cl.simorg` & co.).
#[derive(Debug, Clone, Copy)]
pub(super) struct Movement {
    pub origin: [f32; 3],
    pub velocity: [f32; 3],
    viewheight: [f32; 3],
    /// The engine's punch, which the shots go by; the view may show another
    /// ([`Moment::view_punch`]).
    pub punch: [f32; 3],
    pub onground: bool,
    waterlevel: i32,
    /// The view model's index.
    viewmodel: i32,
}

/// The client's state a host frame goes by.
pub(super) struct Now {
    /// `cl.time`.
    pub time: f64,
    /// The newest packet's client data and the level's `movevars`.
    pub cd: ClientData,
    pub movevars: MoveVars,
    /// The local player's number, and `cl.viewentity`.
    pub local: usize,
    pub view_entity: usize,
    pub watch: Watch,
    /// `CL_IsThirdPerson`: the camera, or watching one's own body.
    third_person: bool,
    /// `spec_pip`.
    pip: f32,
    pub own: Movement,
}

/// The entities linked this frame.
pub(super) struct Linked {
    pub all: Vec<(usize, LinkKind)>,
    /// Those of them to draw, and the player posed for the plugins alone.
    pub drawn: Vec<(usize, LinkKind)>,
    pub unseen: Option<usize>,
}

/// What a host frame comes to before anything of it is drawn ([`Running::advance`]).
pub(super) struct Moment {
    pub now: Now,
    pub entities: Linked,
    /// The view, the picture-in-picture's, and the view cone's camera in each.
    pub refdef: RefDef,
    pub inset: Option<RefDef>,
    pub cones: [Option<Camera>; 2],
    /// `cl.viewangles`, and the punch the view shows (the plugins').
    pub cl_viewangles: [f32; 3],
    pub view_punch: [f32; 3],
    /// The view model's index, and the weapon held when it is the local player's own.
    pub viewmodel: i32,
    pub held: Option<i32>,
    /// A shot of the view's flashed (`EV_MuzzleFlash`).
    pub muzzle_flash: bool,
}

impl Moment {
    /// The pass that shows the world, and the view model in it.
    pub(super) fn world_pass(&self) -> Option<RefDef> {
        world_pass(self.refdef, self.inset)
    }
}

/// Of a frame's two passes the one that shows the world, and draws the view model: the main
/// view, or the inset under a map view.
fn world_pass(refdef: RefDef, inset: Option<RefDef>) -> Option<RefDef> {
    if refdef.only_client_draw { inset.filter(|r| !r.only_client_draw) } else { Some(refdef) }
}

impl Running {
    /// What goes on in every host frame.
    pub(super) fn advance(&mut self) -> Moment {
        let now = self.now();
        let idealpitch = self.client.sim().idealpitch;
        self.client_events.observer = (now.watch.users[0], now.watch.users[1]);
        let entities = self.link(&now);
        // CL_EmitEntities draws nothing and updates no temporary entity without a valid frame.
        if self.client.emit_frame_valid() {
            let env = self.models.env(&self.client);
            effects::link_effects(&mut self.effects, &env, &entities.all, now.view_entity, self.last_view_angles, now.own.viewheight, now.time);
            self.effects.update_tents(&env, now.movevars.gravity);
        }
        // CL_FireEvents, last in CL_EmitEntities.
        let (bullets, muzzle_flash) = self.run_events(&now, &entities.all);
        // The hits' blood for a plugin showing it, each with its shot once that is fired here.
        if self.plugins.takes(cs_plugin::Takeover::Blood) {
            self.bleeds(&bullets, now.watch.viewed(now.local));
        }
        self.client_events.think(now.time);
        (self.client_events.max_shells, self.client_events.max_smoke_puffs) = self.hud.effect_queue_limits;
        // The MOTD browser's page, once its navigation finished.
        if let Some(page) = self.engine.motd.poll() {
            self.hud.viewport.motd_page(&page);
        }
        self.drift_pitch(&now, idealpitch);
        let cl_viewangles = self.angles.to_array();
        let roaming = self.roaming_camera(&now, cl_viewangles);
        // The punch the view turns by (the plugins'); the recorded `punchangle` stays the engine's.
        let view_punch = self.plugins.view_punch(&self.console.cvars, now.own.punch, self.clock.frametime as f32);
        let (mut refdef, inset, cones) = self.calc_refdef(&now, cl_viewangles, view_punch, roaming);
        // cl_predlog's frame line (nothing without the log).
        if !self.client.demo_playing() {
            self.client.pred_log_view(refdef.vieworg);
        }
        // v_origin / v_angles (the last pass's) for the director's sounds, spec_decal and the
        // map pan.
        let last = inset.unwrap_or(refdef);
        self.hud.v_origin = last.vieworg;
        self.hud.v_angles = last.viewangles;
        self.apply_observer_requests();
        // HLTV / in-eye inset: the target's view model (pfnWeaponAnim(0, 0) when it changes).
        let mut viewmodel = now.own.viewmodel;
        if let Some(pass) = world_pass(refdef, inset)
            && let Some(index) = pass.view_model_index
        {
            viewmodel = index;
            if pass.weapon_anim_reset {
                self.client.entities_and_level().1.set_weapon_anim(0, 0);
            }
        }
        self.demo_hooks(&now, cl_viewangles, idealpitch, &mut refdef, &mut viewmodel);
        let users = now.watch.users;
        if !now.watch.playing() {
            let target = now.watch.target().and_then(|i| self.client.entities().get(i)).map(|e| (e.origin, e.angles, e.curstate.solid()));
            log::trace!(
                "observer mode {} target {} ({target:?}) second {}: simorg {:?} view {:?} {:?}",
                users[0],
                users[1],
                users[2],
                now.own.origin,
                refdef.vieworg,
                refdef.viewangles
            );
        }
        self.last_view_angles = refdef.v_angles;
        self.engine.view = (refdef.vieworg, refdef.viewangles);
        {
            // IEngineWrapper::GetViewOrigin / GetViewAngles read r_refdef.
            let mut h = self.gameui.host.borrow_mut();
            h.view_origin = refdef.vieworg;
            h.view_angles = refdef.viewangles;
        }
        // A view model animation started since the last frame, and what the weapon code named of
        // those it started (the local player's own).
        let held = (now.watch.playing() && !now.watch.hltv).then(|| now.cd.m_id());
        let named = self.weapons.take_actions();
        let level = self.client.level();
        self.weapon_anim.follow(level.weapon_anim_serial, level.weapon_sequence, if held.is_some() { &named } else { &[] }, now.time);
        Moment { now, entities, refdef, inset, cones, cl_viewangles, view_punch, viewmodel, held, muzzle_flash }
    }

    /// The client's state this host frame goes by.
    fn now(&self) -> Now {
        let cd = self.client.protocol().current_frame().clientdata.clone();
        let local = self.local_player();
        // g_iUser1..3 (HUD_ProcessPlayerState, or chosen locally on an HLTV connection).
        let watch = Watch { users: [self.hud.state.user1, self.hud.state.user2, self.hud.state.user3], hltv: self.client.spectator() };
        let own = self.own_movement(&cd, watch);
        let level = self.client.level();
        Now {
            time: self.client.time(),
            cd,
            movevars: level.movevars.clone(),
            local,
            view_entity: if level.view_entity > 0 { level.view_entity as usize } else { local },
            watch,
            third_person: self.input.cam.thirdperson || (!watch.playing() && watch.users[1] == local as i32),
            pip: self.console.cvars.value("spec_pip"),
            own,
        }
    }

    /// `cl.simorg` & co. from prediction, or in a playback from the last replayed refdef; the raw
    /// clientdata until either exists.
    fn own_movement(&self, cd: &ClientData, watch: Watch) -> Movement {
        let sim = self.client.sim();
        let waterlevel = if sim.valid { sim.waterlevel } else { cd.waterlevel() };
        let replay = self.replay.filter(|_| self.client.demo_playing());
        let own = if let Some((rp, viewmodel)) = replay {
            Movement { origin: rp.simorg, velocity: rp.simvel, viewheight: rp.viewheight, punch: rp.punchangle, onground: rp.onground != 0, waterlevel, viewmodel }
        } else if sim.valid {
            Movement { origin: sim.origin, velocity: sim.velocity, viewheight: sim.viewheight, punch: sim.punchangle, onground: sim.onground != -1, waterlevel, viewmodel: sim.viewmodel }
        } else {
            Movement { origin: cd.origin(), velocity: cd.velocity(), viewheight: cd.view_ofs(), punch: cd.punchangle(), onground: cd.flags() & FL_ONGROUND != 0, waterlevel, viewmodel: cd.viewmodel() }
        };
        // Watching through a player's eyes: their punch, which the server's client data carries
        // (`UpdateClientData` fills it from the target); the prediction of a spectator has none.
        if watch.in_eye() && !watch.hltv && replay.is_none() { Movement { punch: cd.punchangle(), ..own } } else { own }
    }

    /// The frame's entities linked, and which of them to draw.
    fn link(&mut self, now: &Now) -> Linked {
        let (watch, pip) = (now.watch, now.pip);
        // The player the view looks out of, whom the engine does not draw: posed all the same for
        // a plugin that draws something of them.
        let unseen = if self.plugins.takes(cs_plugin::Takeover::UnseenBody) && !now.third_person { watch.looks_out_of(now.local, now.cd.health() > 0.0, pip) } else { None };
        let mut all = self.client.link_entities(now.own.origin, now.third_person || unseen == Some(now.local));
        let unseen = unseen.filter(|&p| all.iter().any(|&(i, kind)| kind == LinkKind::Player && i == p));
        if unseen == Some(now.local) {
            all.retain(|&(i, kind)| kind != LinkKind::Player || i != now.local);
        }
        // A plugin's own players drawn where it has them now, not where the packets
        // interpolate them a moment back (`cs_plugin::Plugin::shown_at`).
        for &(i, kind) in &all {
            if kind == LinkKind::Player
                && let Some(origin) = self.plugins.shown_at(i)
                && let Some(e) = self.client.entities_mut().get_mut(i)
            {
                e.origin = origin;
            }
        }
        // HUD_AddEntity: in-eye hides the observed player's own model; an HLTV client also
        // drops what is outside the PVS around cl.simorg (ClientDLL_AddEntity).
        let hltv_pvs = watch.hltv.then(|| self.client.world().map(|w| (w.clone(), w.leaf_pvs(w.point_leaf(now.own.origin))))).flatten();
        let drawn = all
            .iter()
            .copied()
            .filter(|&(i, _)| !watch.hides(i, pip))
            .filter(|&(i, kind)| {
                let Some((world, pvs)) = &hltv_pvs else { return true };
                let Some(e) = self.client.entities().get(i) else { return false };
                if kind == LinkKind::Beam || e.curstate.movetype() == MOVETYPE_FOLLOW {
                    return true;
                }
                let Some(m) = self.models.registry.precached(e.curstate.modelindex()) else { return false };
                let mins = [0, 1, 2].map(|k| e.origin[k] + m.info.mins[k]);
                let maxs = [0, 1, 2].map(|k| e.origin[k] + m.info.maxs[k]);
                world.box_in_pvs(pvs, mins, maxs)
            })
            .collect();
        Linked { all, drawn, unseen }
    }

    /// `CL_FireEvents`: the client events with their sounds, decals and shots, among the entities
    /// `linked`; the bullets they fired, and whether a shot of the view's flashed
    /// (`EV_MuzzleFlash`).
    fn run_events(&mut self, now: &Now, linked: &[(usize, LinkKind)]) -> (Vec<Line>, bool) {
        let fired = self.client.fire_events();
        if fired.is_empty() {
            return (Vec::new(), false);
        }
        let viewed = now.watch.viewed(now.local);
        let (show_events, cl_time) = (self.console.cvars.value("cl_showevents") != 0.0, self.client.time());
        let env = self.models.env(&self.client);
        let mut host = EventHost::new(&self.client, &mut self.effects, env, now.own.viewheight, self.studio.view_model_attachments());
        host.solid_players = self.console.cvars.value("cl_solid_players") != 0.0;
        host.plugin_strikes = self.plugins.impact_reach().map(|reach| (self.engine.view.0, reach));
        let tracers = self.plugins.takes(cs_plugin::Takeover::Tracers);
        // The command the local player's shots went with: the newest one sent.
        let command = self.client.netchan().map_or(0, |chan| chan.outgoing_sequence.wrapping_sub(1));
        for e in &fired {
            let Some(name) = e.name.as_deref().filter(|n| ClientEvents::is_hooked(n)) else {
                notify::con_dprintf(&format!("CL_FireEvents:  Unknown event {}:{}\n", e.index, e.name.as_deref().unwrap_or("(null)")));
                continue;
            };
            if show_events {
                let text = format!("{} {cl_time:.6} {name}", e.slot);
                self.nprint.nxprintf((e.slot & 31) as i32, 4.0, [1.0, 1.0, 1.0], &text, self.clock.realtime);
            }
            let entity = usize::try_from(e.args.entindex()).unwrap_or(0);
            let own = now.watch.playing() && entity == now.local;
            let shot = (tracers || own).then(|| ClientEvents::shot_of(name, &e.args)).flatten();
            let attack = shot.as_ref().filter(|_| own).and_then(|(gun, silenced, _)| Attack::of(gun, *silenced));
            host.shot = shot.filter(|_| tracers).map(|(weapon, silenced, left)| cs_plugin::Shot { entity, viewed: !now.third_person && entity == viewed, weapon, silenced, left, bullets: Vec::new() });
            let before = host.out.bullets.len();
            self.client_events.fire(&mut host, name, &e.args);
            host.out.shots.extend(host.shot.take());
            if let Some(attack) = attack {
                let wall = |from: [f32; 3], to: [f32; 3]| {
                    let tr = self.client.trace(from, to, 2, 0).filter(|tr| tr.fraction < 1.0 && !tr.startsolid)?;
                    let texture = self.client.trace_hit_texture(tr.ent, from, to);
                    Some((Vec3::from(tr.endpos).distance(from.into()), texture.map_or(0, |t| cs_client::events::surface_type(&host, &t))))
                };
                let others = linked.iter().filter(|&&(i, kind)| kind == LinkKind::Player && i != entity);
                let players = others.filter_map(|&(i, _)| self.client.entities().get(i).map(|p| (i, p.origin, p.curstate.usehull() == 1)));
                self.fights.fired(command, attack, &host.out.bullets[before..], players, &wall);
            }
        }
        let out = host.out;
        self.happened.strikes.extend(out.strikes);
        self.happened.shots.extend(out.shots);
        self.play_requests(&out.sounds);
        if let Some((sequence, body)) = out.weapon_anim {
            self.client.entities_and_level().1.set_weapon_anim(sequence, body);
        }
        if out.remove_all_decals {
            self.renderer.decal_remove_all();
            self.happened.remove_decals();
            // A server's own clouds a plugin drew the smokes of go with those smokes (the
            // engine's sprites of them would outlive the round).
            let drawn = &self.client_events.particleman.drawn_elsewhere;
            self.effects.remove_fields(|field| drawn.iter().any(|&at| cs_client::smokes::same_place(field, at)));
        }
        let plugin_impacts = self.plugins.takes(cs_plugin::Takeover::ImpactDecals);
        for (name, entity, origin, impact) in out.decals {
            // A plugin placing the impacts' decals takes those on the world.
            if let Some(i) = impact.filter(|_| plugin_impacts && entity == 0) {
                self.happened.impacts.push(cs_plugin::Impact { origin: i.origin, normal: i.normal, texture_type: i.texture_type });
                continue;
            }
            let texture = self.renderer.decal_index(&name);
            self.shoot_decal(texture, entity, 0, origin, 0);
        }
        (out.bullets, out.muzzle_flash)
    }

    /// `V_CalcNormalRefdef` starts with `V_DriftPitch`; the engine copies `rp.cl_viewangles` back
    /// into `cl.viewangles`, so the drift reaches the next usercmd.
    fn drift_pitch(&mut self, now: &Now, idealpitch: f32) {
        if self.client.level().intermission != 0 || !now.watch.playing() || now.watch.hltv || self.paused {
            return;
        }
        let cv = &self.console.cvars;
        let params = DriftParams {
            time: self.client.time(),
            frametime: self.clock.frametime as f32,
            noclip: self.client.entities().get(now.local).is_some_and(|e| e.curstate.movetype() == MOVETYPE_NOCLIP),
            onground: now.own.onground,
            demoplayback: self.client.demo_playing(),
            spectator: now.watch.hltv,
            forwardmove: self.client.next_cmd.forwardmove,
            forwardspeed: cv.value("cl_forwardspeed"),
            centermove: cv.value("v_centermove"),
            centerspeed: cv.value("v_centerspeed"),
            idealpitch,
        };
        let mut va = self.angles.to_array();
        self.input.drift.drift(&params, &mut va);
        self.angles = Vec3::from(va);
        self.client.viewangles = va;
    }

    /// `CHudSpectator::GetDirectorCamera` for the roaming view, then the observer flags the
    /// chase cameras read.
    fn roaming_camera(&mut self, now: &Now, cl_viewangles: [f32; 3]) -> Camera {
        let (mut pos, mut ang) = (now.own.origin, cl_viewangles);
        if now.watch.users[0] == ROAMING {
            let (hud, mut eng) = self.hud_host();
            hud.director_camera(&mut pos, &mut ang, &mut eng);
        }
        self.view_state.observer_flags = self.hud.observer.observer_flags;
        (pos, ang)
    }

    /// `V_CalcRefdef`: the frame's view, turned by `punch`, the picture-in-picture's
    /// (`V_RenderView`'s second pass, when `V_CalcSpectatorRefdef` asked for it), and the view
    /// cone's camera in each map pass (`DrawOverviewEntities`).
    fn calc_refdef(&mut self, now: &Now, cl_viewangles: [f32; 3], punch: [f32; 3], roaming: Camera) -> (RefDef, Option<RefDef>, [Option<Camera>; 2]) {
        let (users, pip) = (now.watch.users, now.pip);
        let cone_wanted = !now.watch.playing() && pip != 0.0 && self.console.cvars.value("spec_drawcone_internal") != 0.0;
        let force_camera = self.hud.viewport.force_camera;
        // V_CalcShake mutates gVShake; it is lent out of the client while the view is built.
        let mut shake = std::mem::take(&mut self.client.shake);
        let spec_view = (!now.watch.playing() || now.watch.hltv).then(|| SpecView::new(&self.client));
        let mut view_host = ViewHost { client: &self.client, shake: &mut shake, rng: self.client.rng().clone() };
        let params = RefParams {
            time: now.time as f32,
            frametime: self.clock.frametime as f32,
            simorg: now.own.origin,
            simvel: now.own.velocity,
            viewheight: now.own.viewheight,
            cl_viewangles,
            punchangle: punch,
            health: now.cd.health(),
            onground: now.own.onground,
            movevars: &now.movevars,
            viewentity: now.view_entity as i32,
            viewentity_pose: self.client.entities().get(now.view_entity).map(|e| (e.origin, e.angles)),
            intermission: self.client.level().intermission != 0,
            paused: self.paused,
            waterlevel: now.own.waterlevel,
            crosshair_angle: self.client.level().crosshair_angle,
            idle_scale: self.hud.idle_scale(),
            waterdist: self.console.cvars.value("cl_waterdist"),
            spectator: spec_view.as_ref().map(|env| SpecParams {
                user1: users[0],
                user2: users[1],
                user3: users[2],
                local_index: now.local as i32,
                autodirector: self.console.cvars.value("spec_autodirector_internal") != 0.0,
                chase_dist: self.console.cvars.value("cl_chasedist"),
                map_origin: self.hud.observer.map_origin,
                map_zoom: self.hud.observer.map_zoom,
                env: env as &dyn SpecEnv,
                hltv: now.watch.hltv,
                jump: (self.hud.observer.jump_origin, self.hud.observer.jump_angles),
                roaming,
                camera: (self.hud.observer.camera_origin, self.hud.observer.camera_angles),
                pip: pip as i32,
            }),
            cam_ofs: self.input.cam.thirdperson.then_some(self.input.cam.ofs),
            bob: ["cl_bob", "cl_bobcycle", "cl_bobup"].map(|n| self.console.cvars.value(n)),
            scr_ofs: ["scr_ofsx", "scr_ofsy", "scr_ofsz"].map(|n| self.console.cvars.value(n)),
            maxclients: i32::from(self.client.protocol().maxclients),
        };
        let main = self.view_state.calc_refdef(&params, &mut view_host);
        let inset = if main.next_view { self.view_state.calc_spectator_inset(&params, &main, &mut view_host) } else { None };
        let cone_main = if cone_wanted && matches!(users[0], 5 | 6) { self.view_state.overview_cone(&params) } else { None };
        let map_inset = inset.is_some_and(|r| r.only_client_draw) && pip >= 3.0 && force_camera == 0;
        let cone_inset = if cone_wanted && map_inset { self.view_state.overview_cone(&params) } else { None };
        self.client.shake = shake;
        (main, inset, [cone_main, cone_inset])
    }

    /// `V_RenderView`'s demo hooks (pass 0, not HLTV): a playback replaces the client's view
    /// with the recorded one and copies it back into `cl.*`; otherwise the snapshot every
    /// recorded network frame carries.
    fn demo_hooks(&mut self, now: &Now, cl_viewangles: [f32; 3], idealpitch: f32, refdef: &mut RefDef, viewmodel: &mut i32) {
        if let Some(replay) = self.client.demo_view() {
            let rp = replay.rp;
            refdef.vieworg = rp.vieworg;
            refdef.viewangles = rp.viewangles;
            refdef.gun_angles = [-rp.viewangles[0], rp.viewangles[1], rp.viewangles[2]];
            if let Some(view) = replay.view {
                refdef.gun_origin = view;
            }
            if let Some(vm) = replay.viewmodel {
                *viewmodel = vm;
            }
            if rp.intermission != 0 {
                refdef.view_model = false;
            }
            self.angles = Vec3::from(rp.cl_viewangles);
            self.replay = Some((rp, *viewmodel));
            return;
        }
        if self.client.demo_playing() {
            return;
        }
        let (forward, right, up) = angle_vectors(cl_viewangles);
        let proto = self.client.protocol();
        let rp = RefParamsRaw {
            vieworg: refdef.vieworg,
            viewangles: refdef.viewangles,
            forward,
            right,
            up,
            frametime: self.clock.frametime as f32,
            time: now.time as f32,
            intermission: i32::from(self.client.level().intermission != 0),
            paused: i32::from(self.paused),
            spectator: i32::from(now.watch.hltv),
            onground: i32::from(now.own.onground),
            waterlevel: now.own.waterlevel,
            simvel: now.own.velocity,
            simorg: now.own.origin,
            viewheight: now.own.viewheight,
            idealpitch,
            cl_viewangles,
            health: now.cd.health() as i32,
            crosshairangle: self.client.level().crosshair_angle,
            viewsize: 120.0,
            punchangle: now.own.punch,
            maxclients: i32::from(proto.maxclients),
            viewentity: now.view_entity as i32,
            playernum: i32::from(proto.playernum),
            max_entities: proto.max_edicts as i32,
            demoplayback: 0,
            hardware: 1,
            smoothing: 0,
            cmd: 0,
            movevars: 0,
            viewport: [0, 0, self.output.vid.0 as i32, self.output.vid.1 as i32],
            next_view: 0,
            only_client_draw: 0,
        };
        let info = DemoInfo::snapshot(rp, &self.client.next_cmd, &now.movevars, refdef.gun_origin, *viewmodel);
        self.client.demo_snapshot(info);
    }

    /// A host frame whose picture is not drawn (the window is minimised, or gives no image to
    /// draw to). `_Host_Frame` skips only `SCR_UpdateScreen` then: what happens goes on, is
    /// heard, and leaves its marks on the level; what was only to be seen in this frame's
    /// picture goes with it, rather than all at once in the next one drawn.
    pub(super) fn skip_scene(&mut self) {
        let m = self.advance();
        // As [`Running::draw_hud`] redraws it.
        if self.client.state() == State::Active && !self.gameui.is_game_ui_active() {
            self.hud.pass(m.now.time as f32);
        }
        self.apply_effect_events();
        self.happened.undrawn();
        self.client_events.brass_elsewhere = 0;
        // The smokes' puffs drift and age; no weather falls.
        let input = particleman::FrameInput {
            time: m.now.time as f32,
            view_angles: m.refdef.viewangles,
            cl_viewangles: m.cl_viewangles,
            player_origin: m.now.own.origin,
            view_projection: None,
            elsewhere_too: false,
            gravity: m.now.movevars.gravity,
            weather_old_time: self.client_events.environment.old_time(),
        };
        let host = ParticleHost { env: self.models.env(&self.client), styles: &[gs_render::camera::NORMAL_STYLE; 64] };
        self.client_events.particleman.update(&mut self.effects, &host, &input);
        self.update_audio(m.refdef.vieworg, angle_vectors(m.refdef.viewangles), m.now.view_entity);
        self.console_text();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: usize = 3;

    fn watch(mode: i32, target: i32) -> Watch {
        Watch { users: [mode, target, 0], hltv: false }
    }

    #[test]
    fn the_view_is_of_oneself_or_of_the_one_watched_through_their_eyes() {
        assert_eq!(watch(0, 0).viewed(LOCAL), LOCAL);
        assert_eq!(watch(IN_EYE, 7).viewed(LOCAL), 7);
        // Chasing or roaming, and with no one to watch: of no one.
        assert_eq!([watch(1, 7), watch(ROAMING, 7), watch(IN_EYE, -1)].map(|w| w.viewed(LOCAL)), [0; 3]);
    }

    #[test]
    fn the_body_the_view_looks_out_of_is_a_living_ones_and_not_the_insets() {
        assert_eq!(watch(0, 0).looks_out_of(LOCAL, true, 0.0), Some(LOCAL));
        assert_eq!(watch(0, 0).looks_out_of(LOCAL, false, 0.0), None, "dead");
        assert_eq!(watch(IN_EYE, 7).looks_out_of(LOCAL, false, 0.0), Some(7));
        assert_eq!(watch(IN_EYE, 7).looks_out_of(LOCAL, false, PIP_IN_EYE), None);
        assert_eq!([watch(IN_EYE, 0), watch(1, 7), watch(ROAMING, 7)].map(|w| w.looks_out_of(LOCAL, true, 0.0)), [None; 3]);
    }

    #[test]
    fn in_eye_only_the_watched_players_own_model_is_hidden() {
        let hidden = |w: Watch, pip: f32| (0..10).filter(|&i| w.hides(i, pip)).collect::<Vec<_>>();
        assert_eq!(hidden(watch(IN_EYE, 7), 0.0), [7]);
        assert_eq!(hidden(watch(1, 7), PIP_IN_EYE), [7], "chasing, with them in-eye in the inset");
        assert!(hidden(watch(1, 7), 1.0).is_empty() && hidden(watch(0, 7), PIP_IN_EYE).is_empty());
    }

    #[test]
    fn the_world_and_the_gun_are_in_the_inset_under_a_map_view() {
        let pass = |vieworg: [f32; 3], only_client_draw: bool| RefDef {
            vieworg,
            viewangles: [0.0; 3],
            gun_origin: [0.0; 3],
            gun_angles: [0.0; 3],
            view_model: true,
            view_model_index: None,
            weapon_anim_reset: false,
            only_client_draw,
            next_view: false,
            v_angles: [0.0; 3],
        };
        let (view, map, inset) = (pass([1.0; 3], false), pass([2.0; 3], true), pass([3.0; 3], false));
        assert_eq!(world_pass(view, Some(inset)), Some(view));
        assert_eq!(world_pass(map, Some(inset)), Some(inset));
        assert_eq!(world_pass(map, Some(map)), None);
        assert_eq!(world_pass(map, None), None);
    }
}
