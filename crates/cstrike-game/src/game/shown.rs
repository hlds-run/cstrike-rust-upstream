//! A frame shown to the plugins ([`cs_plugin::Plugin::render`]): the engine's models, the view
//! model's motion, the gun's aim and scope, and what the engine leaves to them.

use super::*;
use cs_client::weapons::{Footing, id};
use cs_plugin::{Aim, Claims, OverheadIcon, Scope, Smoke, ViewModel, ViewMotion, WorldFlash};
use gs_render::studio::PointLight;

use super::models::FrameModels;
use super::moment::Moment;

/// The bits of `weapon_data_t`'s `m_iWeaponState` (`WPNSTATE_*`) that tell a gun's mode.
mod wpnstate {
    pub const USP_SILENCED: i32 = 1;
    pub const GLOCK18_BURST_MODE: i32 = 2;
    pub const M4A1_SILENCED: i32 = 4;
    pub const FAMAS_BURST_MODE: i32 = 0x10;
}

/// What of a frame's effects the engine leaves to the plugins that show them, gathered while the
/// frame is made.
#[derive(Default)]
pub(super) struct Left {
    /// The attachments the view model's muzzle flashes are at, and the shells it ejects.
    pub gun_flashes: Vec<usize>,
    pub shells: u32,
    /// The muzzle flashes of the players' guns, and the icons over the players.
    pub flashes: Vec<WorldFlash>,
    pub icons: Vec<OverheadIcon>,
    /// The smoke grenades' smokes.
    pub smokes: Vec<Smoke>,
}

/// Whether the burst mode of `weapon` is on by its weapon `state`; `None` for one without.
fn burst_mode(weapon: i32, state: i32) -> Option<bool> {
    match weapon {
        id::GLOCK18 => Some(state & wpnstate::GLOCK18_BURST_MODE != 0),
        id::FAMAS => Some(state & wpnstate::FAMAS_BURST_MODE != 0),
        _ => None,
    }
}

/// `weapon` is in the second of its modes by its weapon `state` and the HUD's `fov`: the silencer
/// off, zoomed in, the burst on.
fn second_mode(weapon: i32, state: i32, fov: i32) -> bool {
    match weapon {
        id::USP => state & wpnstate::USP_SILENCED == 0,
        id::M4A1 => state & wpnstate::M4A1_SILENCED == 0,
        id::AUG | id::SG552 => fov != 90,
        _ => burst_mode(weapon, state).unwrap_or(false),
    }
}

/// How an entity on an HLTV connection moves, by its last two updates (each its place and time):
/// its velocity, and whether it is on the ground, which it is while it neither rises nor falls.
fn moved((now, at): ([f32; 3], f32), (before, then): ([f32; 3], f32)) -> ([f32; 3], bool) {
    let dt = at - then;
    let velocity = if dt > 0.0 { [0, 1, 2].map(|k| (now[k] - before[k]) / dt) } else { [0.0; 3] };
    (velocity, velocity[2].abs() < 1.0)
}

impl Running {
    /// The frame shown to the plugins, seen from `view`: they draw what they take of its
    /// `models`, `brushes` and what is `left` to them their own way (the engine leaves it out),
    /// and add draws at the stages of its pass; the view model goes to the plugin that named a
    /// stand-in for it.
    pub(super) fn show_plugins(&mut self, m: &Moment, view: &View, models: &FrameModels, brushes: &[BrushInstance], left: &Left) -> Claims {
        let (time, cd) = (m.now.time, &m.now.cd);
        let team = |player: usize| self.hud.players.get(player).map_or(0, |p| p.teamnumber);
        let (players, props) = (models.players(team), models.props());
        let motion = self.view_motion(m);
        // The pass that draws the gun.
        let gun = m.world_pass().unwrap_or(m.refdef);
        let own = m.held.is_some();
        let view_model = models.stand_in.as_ref().map(|s| {
            let view_model = ViewModel {
                model: s.model.as_str(),
                origin: gun.gun_origin,
                angles: gun.gun_angles,
                motion,
                light: s.light,
                action: s.action.map(|(action, _)| action),
                action_age: s.action.map_or(0.0, |(_, age)| age),
                silenced: s.silenced,
                mirrored: s.mirrored,
                own,
                team: team(if own { m.now.local } else { m.now.watch.target().unwrap_or(0) }),
                ammo: self.hud.current_ammo(),
                busy_for: own.then(|| self.client.sim().busy_for),
                flashes: &left.gun_flashes,
                shells: left.shells,
            };
            (s.plugin, view_model)
        });
        let footing = Footing { on_ground: motion.onground, moving: motion.velocity[0].hypot(motion.velocity[1]), ducking: cd.flags() & cs_client::weapons::FL_DUCKING != 0 };
        let happened = std::mem::take(&mut self.happened);
        let dlights = effects::world_dlights(&self.effects, time);
        let (renderer, movevars, model_dlights) = (&self.renderer, &m.now.movevars, effects::studio_dlights(&self.effects, time));
        let light = |origin: [f32; 3], dlights: &[PointLight]| {
            let target = LightTarget { origin, effects: 0, model_flags: 0, renderfx: 0, iuser4: 0 };
            renderer.studio_light(&target, &view.light_styles, movevars.skycolor, movevars.skyvec, dlights).unwrap_or(StudioLight::FULLBRIGHT)
        };
        let light_at = |origin: [f32; 3]| light(origin, &model_dlights);
        let still_light_at = |origin: [f32; 3]| light(origin, &[]);
        let mut frame = cs_plugin::RenderFrame::new(view, self.output.vid, time, view_model, &players, brushes);
        frame.physents = self.client.physents();
        frame.dlights = &dlights;
        frame.light_at = &light_at;
        frame.still_light_at = &still_light_at;
        frame.night_vision = self.hud.night_vision();
        frame.realtime = self.clock.realtime;
        frame.local_player = m.now.local;
        frame.set_props(&props);
        frame.weather = self.client_events.environment.weather_type;
        frame.flashes = &left.flashes;
        frame.happened = &happened;
        frame.set_smokes(&left.smokes);
        frame.icons = &left.icons;
        // A flashbang's blinding, for the plugin that draws it in the fade's place.
        frame.flash = self.client.screen_flash().filter(|_| self.plugins.takes(cs_plugin::Takeover::ScreenFlash)).map(|f| cs_plugin::Flash {
            age: (time - f64::from(f.start)) as f32,
            length: f.length,
            max_alpha: f.max_alpha as f32 / 255.0,
            alpha: f.alpha as f32 / 255.0,
        });
        frame.scope = self.scope(motion.weapon, footing, time);
        frame.aim = own.then(|| self.aim(m, footing));
        let host = self.output.plugin_host(&self.fs, &self.console, &self.screen.localize, &self.plugin_commands);
        self.plugins.render(&host, &mut frame);
        frame.finish()
    }

    /// The weapon state (`m_iWeaponState`) the server's data tell of `weapon`.
    fn weapon_state(&self, weapon: i32) -> i32 {
        self.client.protocol().current_frame().weapondata.iter().find(|w| w.id() == weapon).map_or(0, |w| w.weapon_state())
    }

    /// What a plugin's own view model moves by: the view it hangs from (the pass that draws the
    /// gun), and the player's movement.
    fn view_motion(&self, m: &Moment) -> ViewMotion {
        let (cd, eye) = (&m.now.cd, m.world_pass().unwrap_or(m.refdef));
        let weapon = cd.m_id();
        // Watching through a player's eyes, how they move: the server's client data is theirs
        // then (`UpdateClientData` fills it from the observer's target; the prediction of a
        // spectator stands still); on an HLTV connection, as their entity does.
        let own = m.held.is_some();
        let (origin, velocity, onground) = if own {
            (m.now.own.origin, m.now.own.velocity, m.now.own.onground)
        } else if !m.now.watch.hltv {
            (cd.origin(), cd.velocity(), cd.flags() & FL_ONGROUND != 0)
        } else {
            m.now.watch.target().and_then(|i| self.client.entities().get(i)).map_or(([0.0; 3], [0.0; 3], true), |e| {
                let (velocity, onground) = moved((e.curstate.origin(), e.curstate.msg_time()), (e.prevstate.origin(), e.prevstate.msg_time()));
                (e.origin, velocity, onground)
            })
        };
        let sim = self.client.sim();
        ViewMotion {
            eye: eye.vieworg,
            eye_angles: eye.viewangles,
            // The angles aimed: one's own (the mouse's); watching someone, theirs (the view
            // without its punch), not the spectator's own mouse.
            aim: if own { m.cl_viewangles } else { [0, 1, 2].map(|k| eye.viewangles[k] - m.view_punch[k]) },
            punch: m.view_punch,
            origin,
            velocity,
            onground,
            ladder: own && sim.valid && sim.movetype == gs_pmove::movetype::FLY,
            maxspeed: cd.maxspeed(),
            zoomed: (1.0..90.0).contains(&cd.fov()),
            weapon,
            burst: burst_mode(weapon, self.weapon_state(weapon)),
            frametime: self.clock.frametime as f32,
        }
    }

    /// The scope of the rifle held (the watched player's, through their eyes): its spread on the
    /// footing the weapon code fires from.
    fn scope(&self, weapon: i32, footing: Footing, time: f64) -> Option<Scope> {
        if !self.hud.scoped() {
            return None;
        }
        let (spread, steady) = self.weapons.scoped_spread(weapon, footing, time as f32)?;
        Some(Scope { fov: self.hud.fov as f32, spread, steady, hurt_for: self.hud.hurt_for() })
    }

    /// The gun held, when the view looks out of the local player (the weapon code predicts no
    /// other's): its next shot's spread on the footing it fires from, and where its shots go.
    fn aim(&self, m: &Moment, footing: Footing) -> Aim {
        let weapon = m.now.cd.m_id();
        let (spread, penalty) = self.weapons.spread(weapon, footing).unwrap_or((0.0, 0.0));
        Aim {
            weapon,
            second: second_mode(weapon, self.weapon_state(weapon), self.hud.fov),
            spread,
            penalty,
            shots: self.weapons.shots_fired(weapon),
            drawing: self.weapons.drawing(weapon),
            angles: [0, 1, 2].map(|k| m.cl_viewangles[k] + m.now.own.punch[k]),
            on_ground: footing.on_ground,
            ducking: footing.ducking,
            speed: footing.moving,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guns_mode_is_its_own_bit_of_the_weapon_state() {
        // Another gun's bits set tell nothing of this one.
        let others = |bit: i32| 0x1F & !bit;
        assert_eq!([2, others(2)].map(|s| burst_mode(id::GLOCK18, s)), [Some(true), Some(false)]);
        assert_eq!([16, others(16)].map(|s| burst_mode(id::FAMAS, s)), [Some(true), Some(false)]);
        assert_eq!(burst_mode(id::AK47, 0x1F), None);
        // The second mode of the silenced ones is without the silencer.
        assert_eq!([1, others(1)].map(|s| second_mode(id::USP, s, 90)), [false, true]);
        assert_eq!([4, others(4)].map(|s| second_mode(id::M4A1, s, 90)), [false, true]);
        assert_eq!([90, 55].map(|fov| second_mode(id::AUG, 0, fov)), [false, true]);
        assert_eq!([2, 0].map(|s| second_mode(id::GLOCK18, s, 90)), [true, false]);
        assert!(!second_mode(id::AK47, 0x1F, 90));
    }

    #[test]
    fn a_player_on_hltv_moves_as_their_entity_did_between_its_updates() {
        assert_eq!(moved(([10.0, 20.0, 5.0], 1.5), ([5.0, 20.0, 5.0], 1.0)), ([10.0, 0.0, 0.0], true));
        let (velocity, on_ground) = moved(([0.0, 0.0, 30.0], 1.25), ([0.0, 0.0, 5.0], 1.0));
        assert_eq!((velocity, on_ground), ([0.0, 0.0, 100.0], false), "jumping");
        // Two updates of one time, or a clock that went back: standing.
        assert_eq!(moved(([9.0; 3], 1.0), ([0.0; 3], 1.0)), ([0.0; 3], true));
        assert_eq!(moved(([9.0; 3], 1.0), ([0.0; 3], 2.0)), ([0.0; 3], true));
    }
}
