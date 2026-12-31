//! A frame's studio models: lit and uploaded for the renderer, and shown to the plugins, which
//! may draw some of them their own way in the engine's place.

use super::*;
use cs_client::models::ModelDraw;
use cs_client::weapons::WeaponAction;
use cs_plugin::{Claims, PlayerModel, PlayerTint, StudioProp, TintMaterial};
use gs_render::studio::Tint;

use super::moment::Moment;

/// `renderamt` of the glow shell a plugin has a player drawn in (a server's usual thickness).
const TINT_SHELL: i32 = 20;

/// The view model animations as a plugin's own view model hears of them.
#[derive(Debug, Default)]
pub(super) struct WeaponAnim {
    /// The animations seen started ([`gs_client::level::Level::weapon_anim_serial`]).
    seen: u32,
    /// The animation started last that no plugin's view model was told of yet (the view model is
    /// not drawn while zoomed in): what the weapon code named it, its sequence, and when it
    /// started.
    last: Option<(Option<WeaponAction>, i32, f64)>,
}

impl WeaponAnim {
    /// The view model plays `sequence` at `time`, `serial` animations having been started, and
    /// `named` are those the weapon code started since. One started since is kept until a view
    /// model is drawn to be told of it: one started while it is not (a shot zoomed in, before the
    /// zoom is off) plays on as the engine's sequence does.
    pub(super) fn follow(&mut self, serial: u32, sequence: i32, named: &[(i32, WeaponAction)], time: f64) {
        if std::mem::replace(&mut self.seen, serial) != serial {
            let ours = named.iter().rev().find(|(s, _)| *s == sequence).map(|(_, action)| *action);
            self.last = Some((ours, sequence, time));
        }
    }

    /// The animation started since the view model was last drawn, as our weapon code named it,
    /// else by what its sequence shows (`shown`), and how long before `time` it started.
    fn tell(&mut self, time: f64, shown: impl FnOnce(i32) -> WeaponAction) -> Option<(WeaponAction, f32)> {
        let (ours, sequence, at) = self.last.take()?;
        Some((ours.unwrap_or_else(|| shown(sequence)), (time - at).max(0.0) as f32))
    }
}

/// What the frame's glow shells are drawn with (`kRenderFxGlowShell`).
#[derive(Debug, Clone, Copy)]
pub(super) struct Shells {
    /// The engine's chrome sprite.
    pub sprite: Option<SpriteHandle>,
    pub time: f64,
    /// `r_glowshellfreq`.
    pub freq: f64,
}

impl Shells {
    fn of(&self, color: [u8; 3], renderamt: i32) -> Option<GlowShell> {
        self.sprite.map(|sprite| GlowShell { sprite, color, renderamt, time: self.time, freq: self.freq })
    }
}

/// The engine's view model a plugin may draw in place of.
pub(super) struct StandIn {
    /// Its place among the frame's models.
    index: usize,
    /// The plugin, and the model it named.
    pub plugin: usize,
    pub model: String,
    pub light: StudioLight,
    /// The animation started since it was last drawn, and the seconds since then.
    pub action: Option<(WeaponAction, f32)>,
    pub silenced: bool,
    pub mirrored: bool,
}

/// A player's model with no glow shell, drawn whole or faded by a render mode (a server's
/// semiclip fading those near the view), by its place among the frame's models.
struct PlayerDraw {
    index: usize,
    model: Arc<StudioModel>,
    player: usize,
    unseen: bool,
    opacity: f32,
}

/// Another studio model a plugin may draw in place of: a player's gun (faded with them), an
/// entity's drawn whole (a hostage's faded too).
struct PropDraw {
    index: usize,
    model: Arc<StudioModel>,
    held_by: Option<usize>,
    unseen: bool,
    opacity: f32,
    hostage: Option<usize>,
}

/// The studio models of a frame, and which of them the plugins may draw their own way.
#[derive(Default)]
pub(super) struct FrameModels {
    studios: Vec<StudioDraw>,
    pub stand_in: Option<StandIn>,
    players: Vec<PlayerDraw>,
    props: Vec<PropDraw>,
    /// Those posed for the plugins alone: never the engine's to draw.
    unseen: Vec<usize>,
}

impl FrameModels {
    /// `d` for the renderer as `draw`, and for the plugins when they may draw it.
    fn push(&mut self, d: &ModelDraw, draw: StudioDraw) {
        let index = self.studios.len();
        self.studios.push(draw);
        if d.unseen {
            self.unseen.push(index);
        }
        let shell = d.renderfx == RENDERFX_GLOW_SHELL;
        let whole = d.rendermode == 0 && !shell && d.blend >= 1.0;
        let faded = !shell && (d.player.is_some() || d.held_by.is_some() || d.hostage.is_some());
        if !whole && !faded {
            return;
        }
        let (model, unseen, opacity) = (Arc::clone(&d.model), d.unseen, d.blend);
        if let Some(player) = d.player {
            self.players.push(PlayerDraw { index, model, player, unseen, opacity });
        } else if !d.view_model {
            self.props.push(PropDraw { index, model, held_by: d.held_by, unseen, opacity, hostage: d.hostage });
        }
    }

    /// The players' models for the plugins, each player's team by `team`.
    pub(super) fn players(&self, team: impl Fn(usize) -> i32) -> Vec<PlayerModel<'_>> {
        self.players
            .iter()
            .map(|p| {
                let draw = &self.studios[p.index];
                PlayerModel { player: p.player, team: team(p.player), model: &p.model, bones: &draw.bones, light: draw.light, unseen: p.unseen, opacity: p.opacity }
            })
            .collect()
    }

    /// The other models for the plugins.
    pub(super) fn props(&self) -> Vec<StudioProp<'_>> {
        self.props
            .iter()
            .map(|p| {
                let draw = &self.studios[p.index];
                StudioProp { model: &p.model, bones: &draw.bones, light: draw.light, held_by: p.held_by, unseen: p.unseen, opacity: p.opacity, hostage: p.hostage }
            })
            .collect()
    }

    /// The players a plugin had drawn in one colour (`tints`, one per player model): white
    /// textures shaded or flat, a glow shell of the colour (kRenderFxGlowShell's, at a server's
    /// usual thickness) or both.
    pub(super) fn tint(&mut self, tints: &[Option<PlayerTint>], shells: Shells) {
        for (player, tint) in self.players.iter().zip(tints) {
            let (Some(tint), Some(draw)) = (tint, self.studios.get_mut(player.index)) else { continue };
            draw.tint = match tint.material {
                TintMaterial::Lit | TintMaterial::Glow => Some(Tint { color: tint.color, lit: true }),
                TintMaterial::Flat => Some(Tint { color: tint.color, lit: false }),
                TintMaterial::Shell => None,
            };
            if matches!(tint.material, TintMaterial::Glow | TintMaterial::Shell) {
                draw.shell = shells.of(tint.color.map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8), TINT_SHELL);
            }
        }
    }

    /// The models of an inset view showing the world, which no plugin draws: the engine's of what
    /// they took too, but not the view model when the main view shows a plugin's (`gun_taken`).
    pub(super) fn for_inset(&self, gun_taken: bool) -> Vec<StudioDraw> {
        let gun = self.stand_in.as_ref().filter(|_| gun_taken).map(|s| s.index);
        self.studios.iter().enumerate().filter(|(i, _)| !self.unseen.contains(i) && gun != Some(*i)).map(|(_, d)| d.clone()).collect()
    }

    /// The engine's own draws: without what the plugins took (`claims`) and what was posed for
    /// them alone.
    pub(super) fn left_by(mut self, claims: &Claims) -> Vec<StudioDraw> {
        let mut gone = vec![false; self.studios.len()];
        let players = self.players.iter().zip(&claims.players).filter(|(_, taken)| **taken).map(|(p, _)| p.index);
        let props = self.props.iter().zip(&claims.props).filter(|(_, taken)| **taken).map(|(p, _)| p.index);
        let gun = self.stand_in.iter().filter(|_| claims.view_model).map(|s| s.index);
        for index in players.chain(props).chain(gun).chain(self.unseen.iter().copied()) {
            gone[index] = true;
        }
        let mut gone = gone.into_iter();
        self.studios.retain(|_| gone.next() != Some(true));
        self.studios
    }
}

impl Running {
    /// The frame's studio models `draws`, seen from `view`: each lit (`StudioDynamicLight`,
    /// `StudioEntityLight`) and uploaded, with a plugin's stand-in for the view model, which is
    /// precached as `vm_path`.
    pub(super) fn frame_models(&mut self, m: &Moment, view: &View, draws: impl Iterator<Item = ModelDraw>, vm_path: Option<&str>, shells: Shells) -> FrameModels {
        let (time, movevars) = (m.now.time, &m.now.movevars);
        let dlights = effects::studio_dlights(&self.effects, time);
        let elights = effects::studio_elights(&self.effects, time);
        let mut models = FrameModels::default();
        let mut light = StudioLight::FULLBRIGHT;
        let mut local_lights = Vec::new();
        for mut d in draws {
            if let LightSource::Entity(o) = d.light {
                let target = LightTarget { origin: o.origin, effects: o.effects, model_flags: o.model_flags, renderfx: o.renderfx, iuser4: o.iuser4 };
                light = self
                    .renderer
                    .studio_light(&target, &view.light_styles, movevars.skycolor, movevars.skyvec, &dlights)
                    .unwrap_or(StudioLight::FULLBRIGHT);
                local_lights = select_local_lights(&elights, o.origin, self.renderer.gamma());
                log::trace!(
                    "light {} at {:?}: ambient {} shade {} color {:?} dir {:?} (sky {:?} {:?})",
                    d.model.name,
                    o.origin,
                    light.ambient,
                    light.shade,
                    light.color,
                    light.dir,
                    movevars.skycolor,
                    movevars.skyvec
                );
            }
            if d.view_model
                && let Some(stand_in) = self.stand_in(&d, vm_path, m.held, light, models.studios.len(), time)
            {
                models.stand_in = Some(stand_in);
            }
            let draw = StudioDraw {
                model: self.models.studio(&mut self.renderer, &d.model),
                bones: std::mem::take(&mut d.bones),
                light,
                local_lights: local_lights.clone(),
                origin: d.origin,
                body: d.body,
                skin: d.skin,
                rendermode: RenderMode::from_i32(d.rendermode),
                blend: d.blend,
                view_model: d.view_model,
                mirrored: d.mirrored,
                shell: if d.renderfx == RENDERFX_GLOW_SHELL { shells.of(d.rendercolor, d.renderamt) } else { None },
                tint: None,
            };
            models.push(&d, draw);
        }
        models
    }

    /// What a plugin draws in place of the view model `d` (the frame's model `index`, in
    /// `light`), when one does. A plugin draws in place of a view model as that model itself, or
    /// as another (a server's own model for the weapon `held` — `m_iId`: ours, so not while
    /// watching someone — as its stock one), whose sequences name the engine model's by index.
    /// The view model goes by its precache path: a server's own model carries in its header
    /// whatever name its compiler gave it.
    fn stand_in(&mut self, d: &ModelDraw, vm_path: Option<&str>, held: Option<i32>, light: StudioLight, index: usize, time: f64) -> Option<StandIn> {
        let path = vm_path.unwrap_or(&d.model.name);
        let (plugin, model) = self.plugins.view_model_stand_in(path, held)?;
        let level = self.client.level();
        let stock = if model.eq_ignore_ascii_case(path) {
            &d.model
        } else {
            let index = level.models.iter().position(|m| m.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&model)));
            index.and_then(|i| level.studio_model(i as i32)).unwrap_or(&d.model)
        };
        let label = |sequence: i32| stock.sequences.get(sequence as usize).map_or("", |s| s.label.as_str());
        let silenced = cs_client::weapons::silenced_after(label(level.weapon_sequence));
        let action = self.weapon_anim.tell(time, |sequence| WeaponAction::of_sequence(label(sequence)));
        Some(StandIn { index, plugin, model, light, action, silenced, mirrored: d.mirrored })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_client::models::LightOrigin;
    use gs_render::studio::StudioHandle;

    /// A studio model of no parts.
    fn model(name: &str) -> Arc<StudioModel> {
        Arc::new(StudioModel {
            name: name.to_owned(),
            eyeposition: [0.0; 3],
            min: [0.0; 3],
            max: [0.0; 3],
            bbmin: [0.0; 3],
            bbmax: [0.0; 3],
            flags: 0,
            bones: Vec::new(),
            skeleton: 0,
            controllers: Vec::new(),
            hitboxes: Vec::new(),
            sequences: Vec::new(),
            seqgroups: Vec::new(),
            bodyparts: Vec::new(),
            attachments: Vec::new(),
            textures: Vec::new(),
            skins: Vec::new(),
            data: Arc::new([]),
            group_data: Vec::new(),
        })
    }

    /// An entity's model drawn whole.
    fn entity(name: &str) -> ModelDraw {
        let light = LightSource::Entity(LightOrigin { origin: [0.0; 3], effects: 0, model_flags: 0, renderfx: 0, iuser4: 0 });
        ModelDraw {
            model: model(name),
            bones: Vec::new(),
            light,
            origin: [0.0; 3],
            body: 0,
            skin: 0,
            rendermode: 0,
            blend: 1.0,
            renderfx: 0,
            renderamt: 0,
            rendercolor: [0; 3],
            view_model: false,
            mirrored: false,
            player: None,
            held_by: None,
            unseen: false,
            hostage: None,
        }
    }

    /// The frame's models of `draws`, each told by its place in `StudioDraw::body`.
    fn models(draws: &[ModelDraw]) -> FrameModels {
        let mut models = FrameModels::default();
        for (body, d) in (0..).zip(draws) {
            if d.view_model {
                models.stand_in = Some(StandIn { index: models.studios.len(), plugin: 0, model: d.model.name.clone(), light: StudioLight::FULLBRIGHT, action: None, silenced: true, mirrored: false });
            }
            let draw = StudioDraw {
                model: StudioHandle(0),
                bones: Vec::new(),
                light: StudioLight::FULLBRIGHT,
                local_lights: Vec::new(),
                origin: d.origin,
                body,
                skin: 0,
                rendermode: RenderMode::from_i32(d.rendermode),
                blend: d.blend,
                view_model: d.view_model,
                mirrored: d.mirrored,
                shell: None,
                tint: None,
            };
            models.push(d, draw);
        }
        models
    }

    /// A body posed unseen with its gun, two players with a gun, a barrel, a hostage fading out,
    /// the view model.
    fn scene() -> FrameModels {
        models(&[
            ModelDraw { player: Some(1), unseen: true, ..entity("own body") },
            ModelDraw { held_by: Some(1), unseen: true, ..entity("own gun") },
            ModelDraw { player: Some(2), ..entity("terror") },
            ModelDraw { held_by: Some(2), ..entity("p_ak47") },
            ModelDraw { player: Some(3), rendermode: 2, blend: 0.4, ..entity("gign, faded") },
            entity("barrel"),
            ModelDraw { hostage: Some(70), rendermode: 2, blend: 0.5, ..entity("hostage") },
            ModelDraw { view_model: true, ..entity("v_ak47") },
        ])
    }

    fn bodies(draws: &[StudioDraw]) -> Vec<i32> {
        draws.iter().map(|d| d.body).collect()
    }

    #[test]
    fn the_plugins_are_shown_every_model_they_may_draw_by_whose_it_is() {
        let scene = scene();
        let players = scene.players(|p| p as i32 * 10);
        assert_eq!(players.iter().map(|p| (p.player, p.team, p.unseen, p.opacity)).collect::<Vec<_>>(), [(1, 10, true, 1.0), (2, 20, false, 1.0), (3, 30, false, 0.4)]);
        let props = scene.props();
        assert_eq!(props.iter().map(|p| (p.model.name.as_str(), p.held_by, p.unseen, p.hostage)).collect::<Vec<_>>(), [
            ("own gun", Some(1), true, None),
            ("p_ak47", Some(2), false, None),
            ("barrel", None, false, None),
            ("hostage", None, false, Some(70)),
        ]);
    }

    #[test]
    fn a_model_in_a_glow_shell_or_an_entitys_faded_one_is_the_engines_alone() {
        let models = models(&[
            ModelDraw { player: Some(2), renderfx: RENDERFX_GLOW_SHELL, ..entity("shielded") },
            ModelDraw { rendermode: 5, blend: 0.9, ..entity("hologram") },
            ModelDraw { blend: 0.9, ..entity("fading") },
        ]);
        assert!(models.players(|_| 0).is_empty() && models.props().is_empty());
        assert_eq!(bodies(&models.left_by(&Claims::default())), [0, 1, 2]);
    }

    #[test]
    fn the_engine_draws_what_the_plugins_left_and_never_what_was_posed_for_them() {
        assert_eq!(bodies(&scene().left_by(&Claims::default())), [2, 3, 4, 5, 6, 7], "with no plugin drawing");
        // The second player, the guns in hands and the view model.
        let claims = Claims { players: vec![false, true, false], props: vec![true, true, false, false], view_model: true, ..Claims::default() };
        assert_eq!(bodies(&scene().left_by(&claims)), [4, 5, 6]);
    }

    #[test]
    fn an_inset_view_shows_the_engines_models_of_what_the_plugins_took_but_not_their_gun() {
        assert_eq!(bodies(&scene().for_inset(true)), [2, 3, 4, 5, 6]);
        assert_eq!(bodies(&scene().for_inset(false)), [2, 3, 4, 5, 6, 7], "the view model the main view does not show");
    }

    #[test]
    fn a_player_drawn_in_one_colour_is_shaded_flat_or_in_a_shell_of_it() {
        let shells = Shells { sprite: Some(SpriteHandle(7)), time: 1.0, freq: 2.0 };
        let color = [1.0, 0.5, 2.0];
        let looks = [TintMaterial::Lit, TintMaterial::Flat, TintMaterial::Glow, TintMaterial::Shell].map(|material| {
            let mut scene = scene();
            // The second of the players.
            scene.tint(&[None, Some(PlayerTint { color, material }), None], shells);
            assert!(scene.studios.iter().filter(|d| d.body != 2).all(|d| d.tint.is_none() && d.shell.is_none()), "no one else");
            let draw = &scene.studios[2];
            (draw.tint.map(|t| t.lit), draw.shell.map(|s| (s.color, s.renderamt)))
        });
        let shell = Some(([255, 127, 255], TINT_SHELL));
        assert_eq!(looks, [(Some(true), None), (Some(false), None), (Some(true), shell), (None, shell)]);
    }

    #[test]
    fn a_shot_the_view_model_was_not_drawn_for_is_told_with_its_age_and_once() {
        let mut anim = WeaponAnim::default();
        let shown = |_: i32| WeaponAction::Other;
        assert_eq!(anim.tell(5.0, shown), None);
        // Fired zoomed in: no view model is drawn until half a second on.
        anim.follow(1, 3, &[(1, WeaponAction::Reload), (3, WeaponAction::Fire)], 10.0);
        anim.follow(1, 3, &[], 10.25);
        assert_eq!(anim.tell(10.5, shown), Some((WeaponAction::Fire, 0.5)));
        assert_eq!(anim.tell(10.5, shown), None);
        // Another's, or one the server started: by what its sequence shows.
        anim.follow(2, 4, &[(3, WeaponAction::Fire)], 11.0);
        assert_eq!(anim.tell(11.0, |sequence| if sequence == 4 { WeaponAction::Deploy } else { WeaponAction::Other }), Some((WeaponAction::Deploy, 0.0)));
        // The server's clock pulled back since.
        anim.follow(3, 4, &[], 12.0);
        assert_eq!(anim.tell(11.9, shown), Some((WeaponAction::Other, 0.0)));
    }
}
