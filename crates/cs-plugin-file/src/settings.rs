//! A plugin's settings as the player sees them: what it declared, which the game writes into the
//! plugin's folder (`settings.list`) beside the values it keeps there (`settings.cfg`), for the
//! launcher to show the one with the other.

use std::path::Path;

/// The values the player set.
pub const VALUES: &str = "settings.cfg";
/// What the settings are.
pub const LIST: &str = "settings.list";

/// A setting of a plugin's, a cvar.
#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    pub cvar: String,
    pub label: String,
    pub kind: Kind,
    /// Its value until the player sets another.
    pub default: String,
}

/// What a setting may be set to.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// `1` or `0`.
    Switch,
    Slider { from: f32, to: f32, step: f32 },
    /// One of these, by its place among them.
    Choice(Vec<String>),
    Text,
}

impl Setting {
    /// `value` as a slider takes it, within its ends and on its steps, as text.
    pub fn slid(&self, value: f32) -> String {
        let Kind::Slider { from, to, step } = self.kind else { return number(value) };
        number((from + ((value - from) / step).round() * step).clamp(from, to))
    }

    fn line(&self) -> String {
        let mut words = vec![self.cvar.clone(), self.default.clone(), self.label.clone()];
        match &self.kind {
            Kind::Switch => words.push("switch".into()),
            Kind::Slider { from, to, step } => words.extend(["slider".into(), number(*from), number(*to), number(*step)]),
            Kind::Choice(options) => words.extend(std::iter::once(&"choice".to_owned()).chain(options).cloned()),
            Kind::Text => words.push("text".into()),
        }
        words.iter().map(|w| w.replace(char::is_control, " ")).collect::<Vec<_>>().join("\t") + "\n"
    }

    fn parse(line: &str) -> Option<Setting> {
        let mut words = line.split('\t').map(str::to_owned);
        let (cvar, default, label) = (words.next().filter(|w| !w.is_empty())?, words.next()?, words.next()?);
        let kind = match words.next()?.as_str() {
            "switch" => Kind::Switch,
            "slider" => {
                let mut end = || words.next()?.parse::<f32>().ok().filter(|v| v.is_finite());
                let (from, to, step) = (end()?, end()?, end()?);
                if from >= to || step <= 0.0 {
                    return None;
                }
                Kind::Slider { from, to, step }
            }
            "choice" => Kind::Choice(words.collect()),
            "text" => Kind::Text,
            _ => return None,
        };
        Some(Setting { cvar, label, kind, default })
    }
}

/// A number as short as it goes: `20`, `0.25`.
pub fn number(value: f32) -> String {
    let text = format!("{value:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Keeps what a plugin declared in its `folder`.
pub fn declare(folder: &Path, settings: &[Setting]) -> std::io::Result<()> {
    let (path, text) = (folder.join(LIST), settings.iter().map(Setting::line).collect::<String>());
    if std::fs::read_to_string(&path).unwrap_or_default() == text {
        return Ok(());
    }
    std::fs::create_dir_all(folder)?;
    std::fs::write(path, text)
}

/// What the plugin of `folder` declared when it last ran.
pub fn declared(folder: &Path) -> Vec<Setting> {
    std::fs::read_to_string(folder.join(LIST)).unwrap_or_default().lines().filter_map(Setting::parse).collect()
}

/// The values the player set of the plugin of `folder`.
pub fn values(folder: &Path) -> Vec<(String, String)> {
    let text = std::fs::read(folder.join(VALUES)).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    text.lines().filter_map(|l| l.trim().split_once(' ')).map(|(name, v)| (name.to_owned(), v.trim().trim_matches('"').to_owned())).collect()
}

/// Sets `cvar` of the plugin of `folder` for the game's next start.
pub fn set(folder: &Path, cvar: &str, value: &str) -> std::io::Result<()> {
    let mut values = values(folder);
    let value = value.replace(|c: char| c.is_control() || c == '"', "");
    match values.iter_mut().find(|(name, _)| name.eq_ignore_ascii_case(cvar)) {
        Some((_, v)) => *v = value,
        None => values.push((cvar.to_owned(), value)),
    }
    std::fs::create_dir_all(folder)?;
    let part = folder.join(format!("{VALUES}.part"));
    let text: String = values.iter().map(|(name, v)| format!("{name} \"{v}\"\n")).collect();
    std::fs::write(&part, text).and_then(|()| std::fs::rename(&part, folder.join(VALUES)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_plugin_declared_and_what_was_set_is_read_back() {
        let folder = std::env::temp_dir().join(format!("cs-plugin-settings-{}", std::process::id()));
        let setting = |cvar: &str, kind, default: &str| Setting { cvar: cvar.into(), label: format!("The {cvar}"), kind, default: default.into() };
        let settings = [
            setting("show", Kind::Switch, "1"),
            setting("size", Kind::Slider { from: 0.5, to: 48.0, step: 0.5 }, "20"),
            setting("corner", Kind::Choice(vec!["Top left".into(), "Right".into()]), "0"),
            setting("label", Kind::Text, ""),
        ];
        declare(&folder, &settings).unwrap();
        assert_eq!(declared(&folder), settings);
        assert_eq!(values(&folder), []);
        set(&folder, "label", "My \"frags\"\n").unwrap();
        set(&folder, "SHOW", "0").unwrap();
        set(&folder, "show", "1").unwrap();
        assert_eq!(values(&folder), [("label".into(), "My frags".into()), ("SHOW".into(), "1".into())]);
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!((settings[1].slid(20.3), settings[1].slid(99.0)), ("20.5".into(), "48".into()));
        for wrong in ["", "x", "x\t1\tX", "x\t1\tX\tknob", "x\t1\tX\tslider\t5\t1\t1", "x\t1\tX\tslider\tNaN\t1\t1", "\t1\tX\ttext"] {
            assert_eq!(Setting::parse(wrong), None, "{wrong:?}");
        }
    }
}
