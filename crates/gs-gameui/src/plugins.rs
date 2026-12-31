//! The plugins' window (not in the original; docs/deviations.md "Plugins"): the plugins' files
//! as the game has them ([`PluginRow`]) in a list, all about the one picked under it, and what
//! the player can do with it ([`Order`]): switch it on or off, load it anew, open their folder.

use std::any::Any;

use gs_vgui::controls::button::{Button, with_button};
use gs_vgui::controls::frame::{FrameMsg, FrameState};
use gs_vgui::controls::label::{Label, with_label};
use gs_vgui::controls::list_panel::{ListPanel, with_list};
use gs_vgui::scheme::Scheme;
use gs_vgui::{Control, Msg, PanelId, Surface, Ui, Value};

use crate::{HostRequest, Shared};

/// A plugin's file as the window shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginRow {
    pub file: String,
    pub name: String,
    pub version: String,
    pub about: String,
    /// How it is with it, in a word or two, and what there is to say of that.
    pub state: &'static str,
    pub note: String,
    /// It runs; it is a plugin that could.
    pub runs: bool,
    pub can_run: bool,
    /// When its file was last written, and the rest of what is known of it.
    pub changed: String,
    pub details: String,
    /// The milliseconds of a frame it takes, while it runs.
    pub cost: Option<f64>,
}

/// What the player asks for in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    On,
    Off,
    Reload,
    /// The plugins' folder, in the system's file manager.
    Folder,
}

/// The list's columns: the key, the header, the width.
const COLUMNS: [(&str, &str, i32); 5] = [("name", "Name", 156), ("version", "Version", 60), ("state", "State", 104), ("changed", "Changed", 126), ("cost", "Per frame", 76)];
/// The window's size, the edge round what is in it, the title bar's height, a line's, a button's
/// width and height (HD-proportional units, as the options').
const SIZE: (i32, i32) = (564, 372);
const EDGE: i32 = 10;
const TITLE: i32 = 32;
const LINE: i32 = 17;
const BUTTON: (i32, i32) = (98, 23);

pub struct PluginsDialog {
    fs: FrameState,
    host: Shared,
    rows: Vec<PluginRow>,
    /// The file of the one picked.
    picked: Option<String>,
    parts: Option<Parts>,
}

#[derive(Clone, Copy)]
struct Parts {
    list: PanelId,
    /// The picked one's name, what it does, its file, what is wrong with it.
    lines: [PanelId; 4],
    switch: PanelId,
    reload: PanelId,
    folder: PanelId,
    close: PanelId,
}

impl PluginsDialog {
    pub fn create(ui: &mut Ui, parent: PanelId, host: &Shared) -> PanelId {
        let me = ui.create(Some(parent), "PluginsDialog", Box::new(PluginsDialog { fs: FrameState::default(), host: host.clone(), rows: Vec::new(), picked: None, parts: None }));
        FrameState::init(ui, me, false);
        ui.set_hd_proportional(me, true);
        let (w, h) = (ui.psv(me, SIZE.0), ui.psv(me, SIZE.1));
        ui.set_min_size(me, w, h);
        ui.set_size(me, w, h);
        let list = ListPanel::create(ui, Some(me), "PluginList");
        let widths = COLUMNS.map(|(_, _, width)| ui.psv(me, width));
        with_list(ui, list, |l, ui| {
            for (i, ((key, header, _), width)) in COLUMNS.into_iter().zip(widths).enumerate() {
                l.add_column_header(ui, list, i as i32, key, header, width, 0);
            }
            l.set_empty_list_text(ui, "No plugins in the plugins folder.");
        });
        let lines = ["PluginName", "PluginAbout", "PluginFile", "PluginNote"].map(|name| Label::create(ui, Some(me), name, ""));
        with_label(ui, lines[3], |l, _| {
            l.wrap = true;
            l.text.set_wrap(true);
        });
        let button = |ui: &mut Ui, name: &str, text: &str| Button::create(ui, Some(me), name, text, Some(name));
        let parts = Parts { list, lines, switch: button(ui, "Switch", "Turn on"), reload: button(ui, "Reload", "Reload"), folder: button(ui, "Folder", "Open folder"), close: button(ui, "Close", "Close") };
        if let Some(d) = ui.ctrl::<PluginsDialog>(me) {
            d.fs.title.set_text_raw("Plugins");
            d.parts = Some(parts);
        }
        me
    }

    /// The plugins as they are now; `dev`: every build is taken in by itself.
    pub fn show(&mut self, ui: &mut Ui, me: PanelId, rows: Vec<PluginRow>, dev: bool) {
        self.fs.title.set_text_raw(if dev { "Plugins (dev mode: a new build is loaded by itself)" } else { "Plugins" });
        let Some(parts) = self.parts else { return };
        if rows == self.rows {
            return;
        }
        let same = rows.iter().map(|r| &r.file).eq(self.rows.iter().map(|r| &r.file));
        self.rows = rows;
        let list = parts.list;
        with_list(ui, list, |l, ui| {
            if !same {
                l.delete_all_items(ui, list);
            }
            for (i, row) in self.rows.iter().enumerate() {
                let cells = cells(row);
                if same {
                    let id = l.item_id_from_user_data(i as u32);
                    if let Some(item) = l.item_mut(id) {
                        for (key, text) in cells {
                            item.set(key, Value::Str(text));
                        }
                    }
                } else {
                    let item = cells.into_iter().fold(Msg::new(&row.file), |item, (key, text)| item.str(key, &text));
                    l.add_item(ui, list, &item, i as u32, false, false);
                }
            }
            if !same {
                let at = self.rows.iter().position(|r| Some(&r.file) == self.picked.as_ref()).unwrap_or(0);
                let id = l.item_id_from_user_data(at as u32);
                l.set_single_selected_item(ui, list, id);
            }
            ui.invalidate_layout(list);
        });
        self.pick(ui, me);
    }

    /// What is picked in the list, told of under it.
    fn pick(&mut self, ui: &mut Ui, me: PanelId) {
        let Some(parts) = self.parts else { return };
        let picked = with_list(ui, parts.list, |l, _| (l.selected_items_count() > 0).then(|| l.item_user_data(l.selected_item(0)) as usize)).flatten();
        let row = picked.and_then(|i| self.rows.get(i)).cloned().unwrap_or_default();
        self.picked = Some(row.file.clone()).filter(|f| !f.is_empty());
        let texts = [format!("{} {}", row.name, row.version).trim().to_owned(), row.about, row.details, row.note];
        for (line, text) in parts.lines.into_iter().zip(texts) {
            with_label(ui, line, |l, _| l.text.set_text_raw(&text));
            ui.invalidate_layout(line);
        }
        with_button(ui, parts.switch, |b, ui| b.label.set_text(ui, if row.runs { "Turn off" } else { "Turn on" }));
        ui.invalidate_layout(parts.switch);
        ui.set_enabled(parts.switch, row.runs || row.can_run);
        ui.set_enabled(parts.reload, row.runs || row.can_run);
        ui.invalidate_layout(me);
    }

    fn order(&self, order: Order) {
        let file = match order {
            Order::Folder => Some(String::new()),
            _ => self.picked.clone(),
        };
        if let Some(file) = file {
            self.host.borrow_mut().requests.push(HostRequest::Plugin { file, order });
        }
    }

    /// The list over the lines on the one picked, the buttons along the bottom.
    fn place(&self, ui: &mut Ui, me: PanelId) {
        let Some(parts) = self.parts else { return };
        let (w, h) = ui.size(me);
        let [edge, title, line, bw, bh] = [EDGE, TITLE, LINE, BUTTON.0, BUTTON.1].map(|v| ui.psv(me, v));
        let buttons = h - edge - bh;
        // (The note has two lines.)
        let lines = buttons - edge / 2 - 5 * line;
        ui.set_bounds(parts.list, edge, title, w - 2 * edge, lines - edge / 2 - title);
        for (i, id) in parts.lines.into_iter().enumerate() {
            let tall = if i == 3 { 2 * line } else { line };
            ui.set_bounds(id, edge, lines + i as i32 * line, w - 2 * edge, tall);
        }
        for (i, id) in [parts.switch, parts.reload, parts.folder].into_iter().enumerate() {
            ui.set_bounds(id, edge + i as i32 * (bw + edge / 2), buttons, bw, bh);
        }
        ui.set_bounds(parts.close, w - edge - bw, buttons, bw, bh);
    }
}

fn cells(row: &PluginRow) -> [(&'static str, String); 5] {
    let cost = row.cost.map(|ms| format!("{ms:.2} ms")).unwrap_or_default();
    [("name", row.name.clone()), ("version", row.version.clone()), ("state", row.state.to_owned()), ("changed", row.changed.clone()), ("cost", cost)]
}

impl Control for PluginsDialog {
    fn class(&self) -> &'static str {
        "CPluginsDialog"
    }
    fn on_message(&mut self, ui: &mut Ui, me: PanelId, msg: &Msg, _from: Option<PanelId>, s: &mut dyn Surface) -> bool {
        if msg.is("Activate") {
            FrameState::activate(ui, me);
            return true;
        }
        if msg.is("ItemSelected") {
            self.pick(ui, me);
            return true;
        }
        match self.fs.on_message(ui, me, msg, s) {
            FrameMsg::Handled => true,
            FrameMsg::Unhandled => false,
            FrameMsg::Command(c) => {
                let runs = self.rows.iter().any(|r| Some(&r.file) == self.picked.as_ref() && r.runs);
                match c.to_ascii_lowercase().as_str() {
                    "switch" => self.order(if runs { Order::Off } else { Order::On }),
                    "reload" => self.order(Order::Reload),
                    "folder" => self.order(Order::Folder),
                    _ => {
                        self.fs.on_command(ui, me, &c);
                    }
                }
                true
            }
        }
    }
    fn apply_scheme(&mut self, ui: &mut Ui, me: PanelId, scheme: &Scheme, s: &mut dyn Surface) {
        self.fs.apply_scheme(ui, me, scheme, s);
    }
    fn perform_layout(&mut self, ui: &mut Ui, me: PanelId, _s: &mut dyn Surface) {
        self.fs.perform_layout(ui, me);
        self.place(ui, me);
    }
    fn paint_background(&mut self, ui: &mut Ui, me: PanelId, s: &mut dyn Surface) {
        self.fs.paint_background(ui, me, s);
    }
    fn frame(&mut self) -> Option<&mut FrameState> {
        Some(&mut self.fs)
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
