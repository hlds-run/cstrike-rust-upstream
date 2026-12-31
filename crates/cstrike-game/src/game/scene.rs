//! A frame's presentation: the view, studio models, sprites, effects and particles into the
//! renderer's scene, the level's map and overview, sound spatialization, and the effects' decals.

use super::*;
use cs_client::models::{StudioEvent, StudioFrame};
use cs_client::view::RefDef;
use cs_plugin::{OverheadIcon, OverheadKind, SoundFrom, Takeover, WorldFlash};
use gs_effects::{BeamEntity, tent_flags};

use super::models::Shells;
use super::moment::Moment;
use super::shown::Left;

/// `R_SetupGL`'s far plane for a client-only (map) view.
const MAP_VIEW_FAR: f32 = 16000.0;
/// How far over a talking player `CVoiceStatusHud`'s icon is, and its size.
const VOICE_ICON_ABOVE: f32 = 45.0;
const VOICE_ICON_SCALE: f32 = 0.5;

/// The view of the pass `r`: what the frame's passes share of theirs (`shared`: the field of view,
/// the time, the fog, the light styles, the waves) from where it looks, as far as the level goes
/// (`zmax`: `movevars.zmax`).
fn pass_view(r: &RefDef, shared: &View, zmax: f32) -> View {
    let mut view = View {
        fov: shared.fov,
        time: shared.time,
        light_styles: shared.light_styles,
        wave_height: shared.wave_height,
        fog: shared.fog,
        ..View::new(Vec3::from(r.vieworg), Vec3::from(r.viewangles))
    };
    if zmax > 0.0 {
        view.zfar = zmax;
    }
    if r.only_client_draw {
        view.zfar = MAP_VIEW_FAR;
    }
    view
}

/// Where the electric sparks among a model's `events` fly, taken out of them.
fn take_sparks(events: &mut Vec<StudioEvent>) -> Vec<[f32; 3]> {
    effects::take_events(events, |e| if let StudioEvent::Sparks { origin, .. } = e { Some(*origin) } else { None })
}

impl Running {
    /// One frame's presentation: [`Running::advance`], the studio renderer with its client
    /// events, sprites, brush entities, temp entities, and `R_DrawParticles` geometry.
    pub(super) fn build_scene(&mut self) -> FrameScene {
        self.load_overview_map();
        let m = self.advance();
        let (time, refdef) = (m.now.time, m.refdef);
        if m.muzzle_flash {
            self.studio.view_model_muzzle_flash();
        }
        if !m.now.watch.playing() {
            self.offer_to_overview(&m.entities.all);
        }
        let view = self.main_view(&m);
        let axes = angle_vectors(refdef.viewangles);
        let times = self.frame_times(&m, &view, axes.0);
        let mut posed = self.pose_models(&m, &view, &times);
        let (mut brushes, mut sprites) = effects::entity_draws(self.client.entities_mut(), &self.models.registry, &mut self.studio, &m.entities.drawn, &times);
        let vm_path = usize::try_from(m.viewmodel).ok().and_then(|i| self.client.level().models.get(i).cloned().flatten());
        let mut left = Left::default();
        self.model_events(&mut posed, vm_path.as_deref(), m.held, time, &mut left);
        // Temp entities after the studio events, so this frame's muzzle flashes are drawn.
        let mut tents = effects::tent_draws(&self.effects, &self.models.registry, &mut self.studio, self.client.level(), &times);
        self.temp_entity_events(&mut tents, time, &mut left);
        brushes.extend(tents.brushes);
        sprites.extend(tents.sprites);
        self.voice_icons(&m, &mut sprites, &mut left);
        // The smoke grenades' smokes, which a plugin may draw in place of their clouds, and the
        // sprites that are of a server's own cloud.
        left.smokes = self.client_events.smokes.standing();
        let fields: Vec<Option<[f32; 3]>> = if left.smokes.is_empty() { Vec::new() } else { sprites.iter().map(|p| p.field).collect() };
        let mut sprites: Vec<SpriteDraw> = sprites.into_iter().map(|p| self.glow(p, refdef.vieworg)).collect();
        let shadows = effects::shadow_batches(&posed.shadows, self.models.shadow_sprite, &self.models.registry, &self.client);
        let shells = Shells { sprite: self.models.registry.sprite_named("sprites/shellchrome.spr"), time, freq: f64::from(self.console.cvars.value("r_glowshellfreq")) };
        let mut models = self.frame_models(&m, &view, posed.draws.into_iter().chain(tents.studios), vm_path.as_deref(), shells);
        let beams = effects::beam_entities(&mut self.client, &mut self.studio, &m.entities.all, &times);

        let mut claims = self.show_plugins(&m, &view, &models, &brushes, &left);
        models.tint(&claims.tints, shells);
        // The clouds of the smokes a plugin drew: the original's puffs and a server's own.
        let clouds = &mut self.client_events.particleman.drawn_elsewhere;
        clouds.clear();
        clouds.extend(left.smokes.iter().zip(&claims.smokes).filter(|(_, taken)| **taken).map(|(s, _)| s.origin));
        // (The inset view and the overview map show the engine's: no plugin draws there.)
        let inset_sprites = if m.inset.is_some() { sprites.clone() } else { Vec::new() };
        effects::leave_clouds(&mut sprites, &fields, clouds);
        // The inset showing the world, which no plugin draws, keeps the engine's models of what
        // they took; not a view model the main view shows.
        let inset_shows_world = m.inset.is_some_and(|r| !r.only_client_draw);
        let inset_studios = if inset_shows_world { models.for_inset(claims.view_model && !refdef.only_client_draw) } else { Vec::new() };
        let studios = models.left_by(&claims);

        let world_to_screen = gs_render::camera::view_projection(&view, self.output.vid.0, self.output.vid.1).to_cols_array();
        let view_params = ViewParams { origin: refdef.vieworg, forward: axes.0, right: axes.1, up: axes.2, world_to_screen, gravity: m.now.movevars.gravity };
        let (particles, effects) = self.effect_geometry(&view_params, &beams, std::mem::take(&mut claims.triangles));
        self.apply_effect_events();
        // R_MarkLeaves: the view leaf's PVS, used by the particle manager now and by the next
        // frame's temp entity update.
        if let Some(world) = self.client.world() {
            self.models.pvs = world.leaf_pvs(world.point_leaf(refdef.vieworg));
        }
        let (transparent, inset_transparent) = self.particle_batches(&m, &view, world_to_screen);
        let dlights = effects::world_dlights(&self.effects, time);
        // HUD_DrawNormalTriangles of each pass (the overview in a map view), before HUD_Redraw
        // reads the name anchors.
        let normal = self.overview_batches(0, refdef.viewangles, &view, self.output.vid, m.cones[0]);
        let mut scene = Scene { brushes, studios, sprites, shadows, transparent, particles, effects, normal, only_client_draw: refdef.only_client_draw, dlights, ..Scene::default() };
        let inset = m.inset.map(|r| {
            let rect = self.hud.overview.window;
            let iview = pass_view(&r, &view, m.now.movevars.zmax);
            let normal = self.overview_batches(1, r.viewangles, &iview, (rect[2].max(1) as u32, rect[3].max(1) as u32), m.cones[1]);
            let own = Scene { transparent: inset_transparent, normal, only_client_draw: r.only_client_draw, ..Scene::default() };
            let shown = if r.only_client_draw {
                own
            } else {
                Scene {
                    brushes: scene.brushes.clone(),
                    studios: inset_studios,
                    sprites: inset_sprites,
                    shadows: scene.shadows.clone(),
                    particles: scene.particles.clone(),
                    effects: scene.effects.clone(),
                    dlights: scene.dlights.clone(),
                    ..own
                }
            };
            (iview, shown, rect)
        });
        scene.overlay = self.draw_hud(&world_to_screen);
        self.update_audio(refdef.vieworg, axes, m.now.view_entity);
        if let Some(over) = self.plugin_scene() {
            return FrameScene { view: over.view, scene: Scene { overlay: scene.overlay, layers: over.layers, hdr: over.hdr, skip_world: true, ..Scene::default() }, inset: None };
        }
        // V_RenderView needs cls.state == active and signon 2: otherwise only the frame clear and
        // the 2D layers (the loading dialog over black while reconnecting).
        if self.client.state() != State::Active {
            return FrameScene { view, scene: Scene { overlay: scene.overlay, only_client_draw: true, ..Scene::default() }, inset: None };
        }
        // The brushes a plugin draws (the inset view, which no plugin draws, keeps them).
        for (b, &taken) in scene.brushes.iter_mut().zip(&claims.brushes) {
            b.elsewhere = taken;
        }
        FrameScene { view, scene: Scene { layers: claims.layers, skip_world: claims.world, hdr: claims.hdr, ..scene }, inset }
    }

    /// A plugin's scene over the whole frame: in place of the level's (the level goes on), or
    /// behind the main menu, while no level is loaded or loading.
    fn plugin_scene(&mut self) -> Option<cs_plugin::MenuScene> {
        if !matches!(self.client.state(), State::Active | State::Disconnected) {
            return None;
        }
        let host = self.output.plugin_host(&self.fs, &self.console, &self.screen.localize, &self.plugin_commands);
        self.plugins.menu_scene(&host, self.output.vid)
    }

    /// `HUD_AddEntity` while observing: `CHudSpectator::AddOverviewEntity` for every entity the
    /// engine offers (before the HLTV PVS cull).
    fn offer_to_overview(&mut self, linked: &[(usize, LinkKind)]) {
        let offered: Vec<(i32, i32, bool, String)> = linked
            .iter()
            .filter_map(|&(i, kind)| {
                let kind = match kind {
                    LinkKind::Player => 1,
                    LinkKind::Normal => 0,
                    LinkKind::Beam => return None,
                };
                let e = self.client.entities().get(i)?;
                let model = usize::try_from(e.curstate.modelindex()).ok().and_then(|m| self.client.level().models.get(m).cloned().flatten()).unwrap_or_default();
                Some((kind, i as i32, e.curstate.solid() != 0, model))
            })
            .collect();
        let (hud, eng) = self.hud_host();
        for (kind, index, solid, model) in offered {
            hud.overview_add_entity(kind, index, solid, &model, &eng);
        }
    }

    /// The main view.
    fn main_view(&self, m: &Moment) -> View {
        let waterlevel = self.client.sim().waterlevel;
        // RenderFog's tri_Fog (on only with gl_fog) and the engine's underwater fog.
        let fog = self.hud.fog;
        let user = (fog.active(waterlevel) && self.console.cvars.value("gl_fog") > 0.0).then(|| (fog.color.map(|c| f32::from(c) / 255.0), fog.density));
        let shared = View {
            // SCR_CalcRefdef clamps scr_fov_value to 10..150.
            fov: self.scr_fov.clamp(10.0, 150.0),
            time: m.now.time,
            light_styles: animate_styles(&self.client.level().lightstyles, m.now.time),
            wave_height: m.now.movevars.wave_height,
            fog: gs_render::Fog { user, underwater: waterlevel > 2 },
            ..View::new(Vec3::ZERO, Vec3::ZERO)
        };
        pass_view(&m.refdef, &shared, m.now.movevars.zmax)
    }

    /// What the studio renderer goes by this frame, looking `forward`.
    fn frame_times(&self, m: &Moment, view: &View, forward: [f32; 3]) -> FrameTimes {
        // StudioCheckBBox: the frustum in multiplayer with r_cullsequencebox, else the eye plane;
        // nothing culled while a picture-in-picture view reuses these draws.
        let cull = m.inset.is_none().then(|| StudioCull {
            world_to_screen: gs_render::camera::view_projection(view, self.output.vid.0, self.output.vid.1).to_cols_array(),
            frustum: self.client.protocol().maxclients > 1 && self.console.cvars.value("r_cullsequencebox") != 0.0,
        });
        FrameTimes { time: m.now.time, old_time: self.client.old_time(), frametime: self.clock.frametime, view_origin: m.refdef.vieworg, view_forward: forward, cull }
    }

    /// The studio models of the frame's entities posed, with the view model in the pass that
    /// draws it.
    fn pose_models(&mut self, m: &Moment, view: &View, times: &FrameTimes) -> StudioFrame {
        let gun = m.world_pass();
        let placed = gun.unwrap_or(m.refdef);
        let vm = ViewModelInput {
            modelindex: m.viewmodel,
            weapon_id: m.now.cd.m_id(),
            fov: view.fov,
            health: m.now.cd.health(),
            origin: placed.gun_origin,
            angles: placed.gun_angles,
            right_hand: self.console.cvars.value("cl_righthand"),
            muzzleflash: self.client.entities().get(m.now.view_entity).is_some_and(|e| e.curstate.effects() & EF_MUZZLEFLASH != 0),
        };
        // R_DrawViewModel: cl.light_level = (r+g+b)/3 of R_LightPoint at the view entity every
        // rendered frame, drawn or not; the next command carries it.
        let o = vm.origin;
        let light = self.client.world().map(|world| world.light_vec(&view.light_styles, o, [o[0], o[1], o[2] - 2048.0]));
        if let Some(c) = light {
            self.client.light_level = (c[0] + c[1] + c[2]) / 3;
        }
        let maxclients = usize::from(self.client.protocol().maxclients);
        let (entities, level) = self.client.entities_and_level();
        let mut weapon_starttime = level.weapon_starttime;
        let vm = gun.is_some_and(|r| r.view_model).then_some(&vm);
        let posed = self.studio.draw(entities, level, maxclients, &m.entities.drawn, times, vm, &mut weapon_starttime, m.entities.unseen);
        level.weapon_starttime = weapon_starttime;
        posed
    }

    /// The posed models' animation events: what a plugin shows its own way is `left` to it — the
    /// flashes and shells of the view model it stands in for (precached as `vm_path`, for the
    /// weapon `held`), the players' guns' flashes, the electric sparks — and the engine shows and
    /// sounds the rest.
    fn model_events(&mut self, posed: &mut StudioFrame, vm_path: Option<&str>, held: Option<i32>, time: f64, left: &mut Left) {
        let gun_takes = |what: Takeover| vm_path.is_some_and(|path| self.plugins.view_model_takes(path, held, what));
        if gun_takes(Takeover::ViewModelFlashes) {
            left.gun_flashes = effects::take_events(&mut posed.view_model_events, |e| if let StudioEvent::MuzzleFlash { attachment, .. } = e { Some(*attachment) } else { None });
        }
        // Its shells likewise: the local player's, left out from the next events on, counted.
        self.client_events.local_brass_elsewhere = gun_takes(Takeover::ViewModelShells);
        left.shells = std::mem::take(&mut self.client_events.brass_elsewhere);
        if self.plugins.takes(Takeover::WorldFlashes) {
            let (entities, level) = (self.client.entities(), self.client.level());
            left.flashes = effects::take_events(&mut posed.events, |e| {
                let StudioEvent::MuzzleFlash { origin, entity, .. } = e else { return None };
                let ent = usize::try_from(*entity).ok().and_then(|i| entities.get(i));
                let weapon = ent.and_then(|e| level.model_name(e.curstate.weaponmodel())).unwrap_or("").to_owned();
                Some(WorldFlash { entity: *entity, origin: *origin, angles: ent.map_or([0.0; 3], |e| e.angles), weapon })
            });
        }
        if self.plugins.takes(Takeover::Sparks) {
            self.happened.sparks.extend(take_sparks(&mut posed.events));
            self.happened.sparks.extend(take_sparks(&mut posed.view_model_events));
        }
        let env = self.models.env(&self.client);
        effects::studio_events(&mut self.effects, &env, self.audio.as_mut(), &posed.events, SoundFrom::Model, time);
        effects::studio_events(&mut self.effects, &env, self.audio.as_mut(), &posed.view_model_events, SoundFrom::ViewModel, time);
    }

    /// The temp entities' animation events, and the radio's icons over the players, which are
    /// among the temp entities: `left` to the plugins that show them.
    fn temp_entity_events(&mut self, tents: &mut effects::TentDraws, time: f64, left: &mut Left) {
        if self.plugins.takes(Takeover::Sparks) {
            self.happened.sparks.extend(take_sparks(&mut tents.events));
        }
        if self.plugins.takes(Takeover::OverheadIcons)
            && let Some(radio) = self.models.registry.sprite_named("sprites/radio.spr")
        {
            tents.sprites.retain(|s| s.draw.sprite != radio);
            let registry = &self.models.registry;
            let of_radio = |t: &&gs_effects::Tent| t.flags & tent_flags::PLYRATTACHMENT != 0 && t.model.and_then(|m| registry.get(m.id)).is_some_and(|e| matches!(e.data, effects::ModelData::Sprite(s) if s == radio));
            let icons = self.effects.visible_tents().filter(of_radio);
            left.icons.extend(icons.map(|t| OverheadIcon { player: usize::try_from(t.client_index).unwrap_or(0), kind: OverheadKind::Radio, origin: t.origin }));
        }
        let env = self.models.env(&self.client);
        effects::studio_events(&mut self.effects, &env, self.audio.as_mut(), &tents.events, SoundFrom::Model, time);
    }

    /// `HUD_CreateEntities`: `CVoiceStatusHud`'s speaker sprite over every talking player that
    /// came in the last packet (players linked this frame), never the local one
    /// (`cam_thirdperson` is off); `left` to a plugin that draws the icons.
    fn voice_icons(&mut self, m: &Moment, sprites: &mut Vec<PendingSprite>, left: &mut Left) {
        let Some(sprite) = self.models.registry.sprite_named("sprites/voiceicon.spr") else { return };
        let speaking = {
            let (hud, eng) = self.hud_host();
            hud.voice_speaking_mask(&eng)
        };
        let plugin_icons = self.plugins.takes(Takeover::OverheadIcons);
        for &(player, _) in m.entities.all.iter().filter(|(i, kind)| *kind == LinkKind::Player && *i != m.now.local && speaking & 1 << (i - 1) != 0) {
            let Some(e) = self.client.entities().get(player) else { continue };
            let origin = [e.origin[0], e.origin[1], e.origin[2] + VOICE_ICON_ABOVE];
            if plugin_icons {
                left.icons.push(OverheadIcon { player, kind: OverheadKind::Voice, origin });
                continue;
            }
            let draw = SpriteDraw { sprite, frame: 0.0, origin, angles: [0.0; 3], scale: VOICE_ICON_SCALE, rendermode: RenderMode::TransAdd, blend: 1.0, color: [0; 3] };
            sprites.push(PendingSprite { draw, renderfx: RENDERFX_NO_DISSIPATION, renderamt: 255, field: None });
        }
    }

    /// `R_DrawParticles`' geometry: the particles, and the tracers and `beams` with the plugins'
    /// plain `triangles` (a white texel's).
    fn effect_geometry(&mut self, view: &ViewParams, beams: &[BeamEntity], triangles: Vec<(EffectBlend, Vec<StudioVertex>)>) -> (Vec<StudioVertex>, Vec<EffectBatch>) {
        let geometry = self.effects.draw(&self.models.env(&self.client), view, beams);
        let (particles, mut batches) = effects::scene_geometry(&geometry, &self.models.registry);
        if !triangles.is_empty() {
            let sprite = self.models.white(&mut self.renderer);
            batches.extend(triangles.into_iter().map(|(blend, vertices)| EffectBatch { sprite, frame: 0, blend, vertices }));
        }
        (particles, batches)
    }

    /// `HUD_DrawTransparentTriangles`: the particle manager's SetVariables + Update, then
    /// `CEnvironment::Update` (new weather particles show from the next frame); its particles for
    /// the main view and for the inset.
    fn particle_batches(&mut self, m: &Moment, view: &View, world_to_screen: [f32; 16]) -> (Vec<EffectBatch>, Vec<EffectBatch>) {
        let (mode, whole) = (m.now.watch.users[0], m.refdef.only_client_draw);
        let input = particleman::FrameInput {
            time: m.now.time as f32,
            view_angles: if mode != 0 && mode != 3 { m.refdef.viewangles } else { self.angles.to_array() },
            cl_viewangles: self.angles.to_array(),
            player_origin: m.now.own.origin,
            view_projection: Some(world_to_screen),
            elsewhere_too: whole || m.inset.is_some(),
            gravity: m.now.movevars.gravity,
            weather_old_time: self.client_events.environment.old_time(),
        };
        let host = ParticleHost { env: self.models.env(&self.client), styles: &view.light_styles };
        let events = &mut self.client_events;
        let quads = events.particleman.update(&mut self.effects, &host, &input);
        let weather = WeatherInput {
            time: m.now.time as f32,
            origin: m.now.own.origin,
            observer: (mode, m.now.watch.users[1]),
            cl_weather: self.console.cvars.value("cl_weather"),
            player_velocity: m.now.own.velocity,
            weather_elsewhere: self.plugins.takes(Takeover::Weather),
        };
        if let Some(v) = events.environment.update(&mut events.particleman, &mut self.effects, &host, &weather) {
            self.console.cvars.direct_set("cl_weather", &v.to_string());
        }
        let main = effects::particle_batches(quads.iter().filter(|q| whole || !q.elsewhere), &self.models.registry);
        (main, if m.inset.is_some() { effects::particle_batches(quads.iter(), &self.models.registry) } else { Vec::new() })
    }

    /// The level's world for the renderer (`Mod_ForName` of the map); `R_NewMap`'s view reset.
    pub(super) fn load_map(&mut self, map_model: &str) {
        let name = map_model.trim_start_matches("maps/").trim_end_matches(".bsp").to_owned();
        match MapAssets::load(&self.fs, &name).map_err(anyhow::Error::from).and_then(|m| {
            self.renderer.load_map(&m)?;
            Ok(m)
        }) {
            Ok(m) => {
                // The plugins see the level's geometry and textures (one drawing the world its
                // own way builds it from them).
                self.plugged.images.clear();
                let host = self.output.plugin_host(&self.fs, &self.console, &self.screen.localize, &self.plugin_commands);
                self.plugins.level(&host, &m, &self.renderer);
                self.map = Some(m);
                // R_NewMap → V_ResetShakeFade; v_dark is one-shot.
                let v_dark = self.console.cvars.value("v_dark") != 0.0;
                self.client.new_map_view_reset(v_dark);
                if v_dark && self.console.cvars.direct_set("v_dark", "0") == gs_console::cvar::SetResult::Missing {
                    log::debug!("Cvar_Set: variable v_dark not found");
                }
            }
            Err(e) => log::error!("loading {name}: {e:#}"),
        }
    }

    /// `DrawOverview` of one pass, as triangle batches with this level's sprites.
    fn overview_batches(&mut self, cycle: i32, angles: [f32; 3], view: &View, proj: (u32, u32), cone: Option<([f32; 3], [f32; 3])>) -> Vec<EffectBatch> {
        let pass = OverviewPass { cycle, angles, world_to_screen: gs_render::camera::view_projection(view, proj.0, proj.1).to_cols_array(), cone };
        let batches = {
            let (hud, mut eng) = self.hud_host();
            hud.draw_overview(&pass, &mut eng)
        };
        batches
            .into_iter()
            .filter_map(|b| {
                let (sprite, frame) = match b.texture {
                    OverviewTexture::Map(f) => (self.models.overview?, f),
                    OverviewTexture::Sprite(name) => (self.models.registry.sprite_named(name)?, 0),
                };
                let vertices = b.vertices.iter().map(|v| StudioVertex { pos: v.pos, uv: v.st, color: b.color }).collect();
                Some(EffectBatch { sprite, frame, blend: if b.additive { EffectBlend::Additive } else { EffectBlend::AlphaDepth }, vertices })
            })
            .collect()
    }

    /// `cle_LoadMapSprite` for the image `CHudSpectator::Reset` asked for: an 8-bit BMP or a
    /// TGA cut into 128×128 tiles.
    fn load_overview_map(&mut self) {
        let Some(image) = self.hud.take_overview_image() else { return };
        let lower = image.to_ascii_lowercase();
        let decoded = if lower.ends_with(".bmp") {
            self.fs.read(&lower).ok().and_then(|d| decode_map_bmp(&d))
        } else if lower.ends_with(".tga") {
            gs_assets::RgbaImage::load(&self.fs, &lower).ok().map(|i| (i.width, i.height, i.pixels))
        } else {
            // The original stops with Sys_Error("Unsupported map image file format.").
            log::error!("{image}: Unsupported map image file format.");
            None
        };
        match decoded.and_then(|(w, h, rgba)| map_tiles(w, h, &rgba)) {
            Some(tiles) => {
                self.models.overview = Some(self.renderer.upload_tiles(&lower, &tiles));
                self.hud.set_overview_frames(Some(tiles.len() as u32));
            }
            None => {
                crate::notify::con_printf(&format!("Wrong map image dimensions or file could not be loaded in {lower}\n"));
                self.models.overview = None;
                self.hud.set_overview_frames(None);
            }
        }
    }

    /// `cl.viewent.attachment[]` for client events.
    pub(super) fn view_attachments(&self) -> [[f32; 3]; 4] {
        self.studio.view_model_attachments()
    }

    /// Sounds requested by client code (events, temp entities).
    pub(super) fn play_requests(&mut self, requests: &[SoundRequest]) {
        if let Some(audio) = &mut self.audio {
            for r in requests {
                audio.request(r, SoundFrom::Client);
            }
        }
    }

    /// `S_Update(r_origin, vpn, vright, vup)` after the frame's view: the predicted movement's
    /// `PM_PlaySound`s on the local player first, then spatialization from the entities of the
    /// latest packet (brush models at their centre) and the mix.
    pub(super) fn update_audio(&mut self, origin: [f32; 3], (forward, right, up): ([f32; 3], [f32; 3], [f32; 3]), view_entity: usize) {
        let pm_sounds = self.client.take_pmove_sounds();
        let Some(audio) = &mut self.audio else { return };
        let player = i32::from(self.client.protocol().playernum) + 1;
        let sim = *self.client.sim();
        for s in pm_sounds {
            let PmSound { channel, sample, volume, attenuation } = s;
            audio.request(&SoundRequest::Play { ent: player, origin: sim.origin, channel, sample, volume, attenuation, flags: 0, pitch: 100 }, SoundFrom::Movement);
        }
        let entities = self.client.entities();
        let mut entity_origins = Vec::new();
        for state in &self.client.protocol().current_frame().entities {
            let Ok(index) = usize::try_from(state.number()) else { continue };
            let Some(ent) = entities.get(index).filter(|e| index > 0 && e.curstate.modelindex() != 0) else { continue };
            let mut o = ent.origin;
            if let Some(m) = self.models.registry.precached(ent.curstate.modelindex()).filter(|m| m.info.kind == ModelKind::Brush) {
                o = [0, 1, 2].map(|i| o[i] + (m.info.mins[i] + m.info.maxs[i]) * 0.5);
            }
            if entity_origins.len() <= index {
                entity_origins.resize(index + 1, None);
            }
            entity_origins[index] = Some(o);
        }
        let listener = Listener { origin, right, view_entity: view_entity as i32, entity_origins, underwater: sim.waterlevel > 2, paused: self.paused };
        // R_ForceCVars, every rendered view of a multiplayer game: snd_show 0.
        let maxclients = self.client.protocol().maxclients;
        if self.client.state() == State::Active && maxclients > 1 && self.console.cvars.value("snd_show") != 0.0 {
            self.console.cvars.direct_set("snd_show", "0");
        }
        // The plugins' sounds trace through the world alone (with the point hull).
        let trace = |a: [f32; 3], b: [f32; 3]| self.client.trace(a, b, 2, gs_pmove::trace::trace_flags::WORLD_ONLY).map_or(1.0, |tr| tr.fraction);
        let view = crate::audio::PluginView { forward, up, realtime: self.clock.realtime, trace: &trace };
        if let Some(p) = audio.update(&self.console, listener, &view, self.client.sys_timescale()) {
            // SX_RoomFX: the new preset's values into the room cvars.
            let values = [
                ("room_lp", p.lp),
                ("room_mod", p.modulation),
                ("room_size", p.size),
                ("room_refl", p.refl),
                ("room_rvblp", p.rvblp),
                ("room_delay", p.delay),
                ("room_feedback", p.feedback),
                ("room_dlylp", p.dlylp),
                ("room_left", p.left),
            ];
            for (name, v) in values {
                self.console.cvars.direct_set(name, &gs_console::cvar::format_value(v));
            }
        }
        // S_PrintChannels, right after S_Update: a fresh 4 s Con_NPrintf line per channel slot.
        if self.console.cvars.value("s_show") != 0.0 && maxclients <= 2 {
            for (i, line) in audio.channel_lines().iter().enumerate() {
                self.nprint.nxprintf((i & 31) as i32, 4.0, [1.0; 3], line.as_deref().unwrap_or(""), self.clock.realtime);
            }
        }
    }

    /// Side effects of the engine effects: decals and sounds.
    pub(super) fn apply_effect_events(&mut self) {
        for event in self.effects.take_events() {
            match event {
                gs_effects::Event::Decal { decal, entity, model, origin, flags } => {
                    if let Some(texture) = self.server_decal(decal) {
                        self.shoot_decal(texture, entity, model, origin, flags as u16);
                    }
                }
                // TE_PLAYERDECAL (engine-misc §5.4): the player's logo; a customization without a
                // valid logo draws nothing; no customization at all uses decals.wad.
                gs_effects::Event::PlayerDecal { player, origin, entity, decal } => {
                    let slot = usize::from(player).wrapping_sub(1);
                    if usize::try_from(entity).is_ok_and(|e| e >= self.client.protocol().max_edicts) {
                        log::warn!("Decal: entity = {entity}");
                        continue;
                    }
                    let decal_for = if slot <= 31 { self.client.player_decal(slot) } else { gs_client::PlayerDecal::None };
                    match decal_for {
                        gs_client::PlayerDecal::Logo(texture, md5) => {
                            let texture = texture.clone();
                            let index = self.renderer.custom_decal(slot, md5, &texture);
                            self.shoot_decal(index, entity, 0, origin, gs_render::decal::flags::CUSTOM);
                        }
                        gs_client::PlayerDecal::Invalid => {}
                        gs_client::PlayerDecal::None => {
                            if let Some(texture) = self.server_decal(i32::from(decal)) {
                                self.shoot_decal(texture, entity, 0, origin, gs_render::decal::flags::CUSTOM);
                            }
                        }
                    }
                }
                // TE sounds: S_StartDynamicSound(-1, CHAN_AUTO, …, flags 0, pitch).
                gs_effects::Event::Sound { sample, origin, volume, attenuation, pitch } => {
                    self.play_requests(&[SoundRequest::Play { ent: -1, origin, channel: 0, sample, volume, attenuation, flags: 0, pitch }]);
                }
                // TE_TEXTMESSAGE (render.md §D.11, client-hud.md §2.3.6): the channel's engine slot
                // `__NETMESSAGE__<channel+1>` takes the message, then CL_HudMessage dispatches
                // HudText with that name; the HUD resolves it through TextMessageGet.
                gs_effects::Event::TextMessage(m) => {
                    const NET_MESSAGES: [&str; 4] = ["__NETMESSAGE__1", "__NETMESSAGE__2", "__NETMESSAGE__3", "__NETMESSAGE__4"];
                    let name = NET_MESSAGES[usize::from(m.channel & 3)];
                    // fxtime is on the wire only for effect 2; otherwise the slot keeps its own.
                    let fxtime = if m.effect == 2 { m.fx_time } else { self.titles.get(name).map_or(0.0, |t| t.fxtime) };
                    self.titles.set(gs_draw::titles::TextMessage {
                        effect: i32::from(m.effect),
                        color1: m.color1,
                        color2: m.color2,
                        x: m.x,
                        y: m.y,
                        fadein: m.fade_in,
                        fadeout: m.fade_out,
                        holdtime: m.hold,
                        fxtime,
                        name: name.into(),
                        message: m.text,
                    });
                    let (hud, mut eng) = self.hud_host();
                    hud.msg("HudText", name.as_bytes(), &mut eng);
                }
            }
        }
    }

    /// `Draw_DecalIndex`: a server decal index (`svc_decalname`) to the decal list.
    fn server_decal(&mut self, index: i32) -> Option<usize> {
        let name = usize::try_from(index).ok().and_then(|i| self.client.level().decals.get(i)).cloned().flatten();
        match name {
            Some(name) if !name.is_empty() => Some(self.renderer.decal_index(&name)),
            _ => {
                log::warn!("Used decal #{index} without a name");
                None
            }
        }
    }

    /// `R_DecalShoot`: on the brush model of `entity` (the world for 0), or of precache
    /// `model_index`.
    pub(super) fn shoot_decal(&mut self, texture: usize, entity: i32, model_index: i32, origin: [f32; 3], flags: u16) {
        let ent = usize::try_from(entity).ok().filter(|&e| e != 0).and_then(|e| self.client.entities().get(e));
        let (model, ent_origin, ent_angles) = match ent {
            None if entity == 0 => (Some(0), [0.0; 3], [0.0; 3]),
            None => (None, [0.0; 3], [0.0; 3]),
            Some(e) => {
                let index = if e.curstate.modelindex() != 0 { e.curstate.modelindex() } else { model_index };
                let model = match self.models.registry.precached(index).map(|m| &m.data) {
                    Some(effects::ModelData::Brush(sub)) => Some(*sub),
                    _ => None,
                };
                (model, e.origin, e.angles)
            }
        };
        let Some(model) = model else {
            log::debug!("Decals must hit mod_brush!");
            return;
        };
        let effects = &mut self.effects;
        self.renderer.decal_shoot(texture, model, entity, ent_origin, ent_angles, origin, flags, &mut |lo, hi| effects.random_float(lo, hi));
    }

    /// Glow sprite visibility (`R_DrawTEntitiesOnList`, render.md §C.3.3): occluded glows vanish,
    /// visible ones fade with distance and grow to `dist · 0.005` scale.
    fn glow(&self, p: PendingSprite, vieworg: [f32; 3]) -> SpriteDraw {
        let mut draw = p.draw;
        if draw.rendermode != RenderMode::Glow {
            return draw;
        }
        let d = [0, 1, 2].map(|i| draw.origin[i] - vieworg[i]);
        let dist = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        // The point hull; r_traceglow 0 ignores studio models and glass.
        let flags = if self.console.cvars.value("r_traceglow") == 0.0 { 5 } else { 0 };
        let fraction = self.client.trace(vieworg, draw.origin, 2, flags).map_or(1.0, |tr| tr.fraction);
        let g = if (1.0 - fraction) * dist > 8.0 {
            0.0
        } else if p.renderfx == RENDERFX_NO_DISSIPATION {
            p.renderamt as f32 / 255.0
        } else {
            draw.scale = dist * 0.005;
            (19000.0 / (dist * dist)).clamp(0.05, 1.0)
        };
        draw.blend *= g;
        draw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pass(vieworg: [f32; 3], only_client_draw: bool) -> RefDef {
        RefDef {
            vieworg,
            viewangles: [10.0, 20.0, 0.0],
            gun_origin: [0.0; 3],
            gun_angles: [0.0; 3],
            view_model: true,
            view_model_index: None,
            weapon_anim_reset: false,
            only_client_draw,
            next_view: false,
            v_angles: [0.0; 3],
        }
    }

    #[test]
    fn the_inset_looks_from_its_own_place_at_the_same_moment_as_the_main_view() {
        let fog = gs_render::Fog { user: Some(([0.5; 3], 0.1)), underwater: false };
        let shared = View { fov: 55.0, time: 12.5, light_styles: [100; 64], wave_height: 3.0, fog, ..View::new(Vec3::ZERO, Vec3::ZERO) };
        let main = pass_view(&pass([1.0, 2.0, 3.0], true), &shared, 4096.0);
        // The main view a map's (seen from far above), the inset in the level.
        let inset = pass_view(&pass([4.0, 5.0, 6.0], false), &main, 2048.0);
        assert_eq!((main.zfar, inset.zfar), (MAP_VIEW_FAR, 2048.0));
        assert_eq!(pass_view(&pass([0.0; 3], false), &main, 0.0).zfar, gs_render::camera::DEFAULT_ZMAX, "a level that sets none");
        assert_eq!((inset.origin, inset.angles), (Vec3::new(4.0, 5.0, 6.0), Vec3::new(10.0, 20.0, 0.0)));
        assert_eq!((inset.fov, inset.time, inset.light_styles, inset.wave_height, inset.fog), (55.0, 12.5, [100; 64], 3.0, fog));
    }

    #[test]
    fn the_sparks_go_to_the_plugins_and_the_other_events_stay_in_their_order() {
        let sound = |name: &str| StudioEvent::Sound { name: name.to_owned(), origin: [0.0; 3] };
        let sparks = |x: f32| StudioEvent::Sparks { origin: [x, 0.0, 0.0], count: 3 };
        let mut events = vec![sound("a"), sparks(1.0), sound("b"), sparks(2.0)];
        assert_eq!(take_sparks(&mut events), [[1.0, 0.0, 0.0], [2.0, 0.0, 0.0]]);
        let left: Vec<&str> = events.iter().map(|e| if let StudioEvent::Sound { name, .. } = e { name.as_str() } else { "?" }).collect();
        assert_eq!(left, ["a", "b"]);
    }
}
