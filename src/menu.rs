use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Write},
    path::PathBuf,
    process::ChildStdin,
    sync::mpsc::Sender,
};

use anyhow::{Context as _, Result};
use futures::channel::mpsc::UnboundedSender;
use gpui::{
    App, Context, Div, Entity, FocusHandle, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, ObjectFit, Pixels, Point, ScrollHandle, ScrollStrategy, Size, Stateful, Task,
    UniformListScrollHandle, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, div, img, linear_color_stop, linear_gradient, point, prelude::*, px,
    retain_all, rgb, uniform_list,
};
#[cfg(target_os = "linux")]
use gpui::{Bounds, layer_shell::*};
use serde::{Deserialize, Serialize};

use crate::{
    Event,
    catalog::{self, Entry, Kind, Picture, Tab},
    choice::{Added, Choices, LAST_SEED, MUSIC_KIT, NEW, Skin},
};

const COLUMNS: usize = 4;
const PANEL: Size<Pixels> = Size {
    width: px(1100.),
    height: px(720.),
};
/// The window for the float and pattern, and its sliders.
const EDITOR: Size<Pixels> = Size {
    width: px(380.),
    height: px(460.),
};
const TRACK: Pixels = px(340.);

#[derive(Clone, Copy, PartialEq)]
enum Slider {
    Wear,
    Seed,
}

/// The skin whose float and pattern are being chosen.
struct Editor {
    kind: usize,
    entry: usize,
    /// For the game's inventory, not only for the match.
    inventory: bool,
    wear: f32,
    seed: u16,
    /// The slider the mouse holds.
    held: Option<Slider>,
}

impl Editor {
    fn set(&mut self, slider: Slider, part: f32, (low, high): (f32, f32)) {
        let part = part.clamp(0., 1.);
        match slider {
            Slider::Wear => self.wear = low + (high - low) * part,
            Slider::Seed => self.seed = (part * f32::from(LAST_SEED)).round() as u16,
        }
    }

    /// One small step up or down.
    fn step(&mut self, slider: Slider, up: bool, (low, high): (f32, f32)) {
        match slider {
            Slider::Wear => {
                let step = if up { 0.001 } else { -0.001 };
                self.wear = (self.wear + step).clamp(low, high);
            }
            Slider::Seed if up => self.seed = (self.seed + 1).min(LAST_SEED),
            Slider::Seed => self.seed = self.seed.saturating_sub(1),
        }
    }
}

/// Where each condition starts, its names, and its colour there, from green to red.
const CONDITIONS: [(f32, &str, &str, u32); 5] = [
    (0., "FN", "Factory New", 0x2ecc40),
    (0.07, "MW", "Minimal Wear", 0x8bd32b),
    (0.15, "FT", "Field-Tested", 0xd4d32b),
    (0.38, "WW", "Well-Worn", 0xf0a029),
    (0.45, "BS", "Battle-Scarred", 0xf07029),
];
const MOST_WORN: u32 = 0xe03131;
const GREEN: u32 = CONDITIONS[0].3;

/// The game's name for a float.
fn condition(wear: f32) -> &'static str {
    let mut found = CONDITIONS.iter().rev();
    found.find(|c| wear >= c.0).unwrap_or(&CONDITIONS[0]).2
}

/// The conditions a skin exists in: short name, share of its range, colours at both ends.
fn conditions((low, high): (f32, f32)) -> Vec<(&'static str, f32, u32, u32)> {
    (0..CONDITIONS.len())
        .filter_map(|i| {
            let (start, name, _, color) = CONDITIONS[i];
            let (end, next) = CONDITIONS
                .get(i + 1)
                .map_or((1., MOST_WORN), |c| (c.0, c.3));
            let share = (end.min(high) - start.max(low)) / (high - low);
            (share > 0.).then_some((name, share, color, next))
        })
        .collect()
}

const TABS: [(Tab, &str); 5] = [
    (Tab::Weapons, "Weapons"),
    (Tab::Knives, "Knives"),
    (Tab::Gloves, "Gloves"),
    (Tab::Agents, "Agents"),
    (Tab::Music, "Music Kits"),
];

struct Theme {
    name: &'static str,
    main: u32,
    side: u32,
    card: u32,
    hover: u32,
    border: u32,
    accent: u32,
    text: u32,
    dim: u32,
}

/// The two themes of the C++ version.
const THEMES: [Theme; 2] = [
    Theme {
        name: "Dark",
        main: 0x0c0c0c,
        side: 0x141414,
        card: 0x1e1e1e,
        hover: 0x3c3c3c,
        border: 0x2d2d2d,
        accent: 0x6464ff,
        text: 0xffffff,
        dim: 0x969696,
    },
    Theme {
        name: "Midnight Blue",
        main: 0x0f141e,
        side: 0x141928,
        card: 0x283246,
        hover: 0x3a4660,
        border: 0x1e283c,
        accent: 0x0078d7,
        text: 0xffffff,
        dim: 0xaab4c8,
    },
];

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    theme: usize,
    /// Top left corner of the panel; centred until it is moved.
    position: Option<(f32, f32)>,
    choices: Choices,
}

impl Settings {
    fn path() -> Result<PathBuf> {
        #[cfg(target_os = "linux")]
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))
            .context("HOME is not set")?;
        #[cfg(windows)]
        let base = PathBuf::from(std::env::var_os("APPDATA").context("APPDATA is not set")?);
        Ok(base.join("SkinChanger").join("settings.json"))
    }

    /// A damaged file is an error: starting empty would overwrite it at the next click.
    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is damaged; fix or move it", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    fn save(&self) -> Result<()> {
        catalog::write_file(&Self::path()?, &serde_json::to_vec_pretty(self)?)
    }
}

pub struct Menu {
    focus: FocusHandle,
    settings: Settings,
    core: ChildStdin,
    want_picture: Sender<Picture>,
    events: UnboundedSender<Event>,
    kinds: Vec<Kind>,
    tab: Tab,
    /// The open weapon, knife, glove model, side and (always 0) music kits, in the order of `TABS`.
    open_items: [u16; 5],
    /// Where on the panel the mouse holds it while moving it.
    grabbed: Option<Point<Pixels>>,
    /// The right-clicked skin (its kind and entry) and where it was clicked.
    clicked: Option<(usize, usize, Point<Pixels>)>,
    editor: Option<Editor>,
    search: String,
    status: String,
    error: Option<String>,
    held: u16,
    pictures: HashSet<String>,
    requested: HashSet<String>,
    scroll: UniformListScrollHandle,
    model_scroll: ScrollHandle,
}

pub fn open(menu: Entity<Menu>, cx: &mut App) -> Task<Result<WindowHandle<Menu>>> {
    menu.update(cx, |menu, _| {
        menu.clicked = None;
        menu.show_held_weapon();
    });
    cx.open_window(
        WindowOptions {
            titlebar: None,
            #[cfg(target_os = "linux")]
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                // Filled in by the desktop, since the surface is tied to every edge.
                size: Size::default(),
            })),
            // The whole main screen, like the Linux surface tied to every edge.
            #[cfg(windows)]
            window_bounds: cx
                .primary_display()
                .map(|display| WindowBounds::Windowed(display.bounds())),
            app_id: Some("skinchanger".into()),
            window_background: WindowBackgroundAppearance::Transparent,
            #[cfg(windows)]
            kind: WindowKind::PopUp,
            #[cfg(target_os = "linux")]
            kind: WindowKind::LayerShell(LayerShellOptions {
                namespace: "skinchanger".into(),
                layer: Layer::Overlay,
                anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                exclusive_zone: Some(px(-1.)),
                keyboard_interactivity: KeyboardInteractivity::Exclusive,
                ..Default::default()
            }),
            ..Default::default()
        },
        move |window, cx| {
            let focus = menu.read(cx).focus.clone();
            window.focus(&focus, cx);
            menu
        },
    )
}

impl Menu {
    pub fn new(
        settings: Settings,
        core: ChildStdin,
        want_picture: Sender<Picture>,
        events: UnboundedSender<Event>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut menu = Self {
            focus: cx.focus_handle(),
            settings,
            core,
            want_picture,
            events,
            kinds: Vec::new(),
            tab: Tab::Weapons,
            open_items: [7, 0, 0, 2, 0],
            grabbed: None,
            clicked: None,
            editor: None,
            search: String::new(),
            status: "Starting".into(),
            error: None,
            held: 0,
            pictures: HashSet::new(),
            requested: HashSet::new(),
            scroll: UniformListScrollHandle::new(),
            model_scroll: ScrollHandle::new(),
        };
        menu.send();
        menu
    }

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Core(line) => match line.split_once(' ') {
                Some(("status", text)) => self.status = text.into(),
                Some(("held", item)) => self.held = item.parse().unwrap_or(0),
                Some(("equipped", list)) => match serde_json::from_str(list) {
                    Ok(list) if list != self.settings.choices.equipped => {
                        self.settings.choices.equipped = list;
                        self.send();
                        self.save();
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("bad list of equipped items: {e}"),
                },
                _ => eprintln!("unknown line from the game part: {line}"),
            },
            Event::Skins(Ok(kinds)) => {
                self.kinds = kinds;
                // Older saved lists do not say which model a skin is for.
                for added in &mut self.settings.choices.inventory {
                    let entries = (self.kinds.iter())
                        .filter(|kind| kind.item == added.item)
                        .flat_map(|kind| &kind.entries);
                    if let Some(entry) = entries
                        .into_iter()
                        .find(|entry| entry.skin.paint == added.paint)
                    {
                        added.old_model = entry.skin.old_model;
                    }
                }
                self.send();
                self.clicked = None;
                self.editor = None;
                let choices = &self.settings.choices;
                for (slot, chosen) in [(1, choices.knife), (2, choices.gloves)] {
                    let first = || self.kinds.iter().find(|k| k.tab == TABS[slot].0);
                    self.open_items[slot] = chosen
                        .map(|(item, _)| item)
                        .or_else(|| first().map(|k| k.item))
                        .unwrap_or(0);
                }
                self.show_held_weapon();
            }
            Event::Skins(Err(e)) => self.error = Some(format!("{e:#}")),
            Event::Picture(id) => drop(self.pictures.insert(id)),
            Event::Toggle | Event::Quit => {}
        }
    }

    /// Like the C++ version: the Weapons tab follows the weapon in the player's hands.
    fn show_held_weapon(&mut self) {
        let weapon = |k: &Kind| k.tab == Tab::Weapons && k.item == self.held;
        if self.open_items[0] != self.held && self.kinds.iter().any(weapon) {
            self.open_items[0] = self.held;
            self.search.clear();
        }
        self.scroll_to_choice();
    }

    /// Brings the open model and its chosen skin into view.
    fn scroll_to_choice(&self) {
        let Some((at, matching)) = self.visible() else {
            return;
        };
        let kind = &self.kinds[at];
        let place = matching
            .iter()
            .position(|&i| self.is_chosen(kind, &kind.entries[i]))
            .unwrap_or(0);
        self.scroll
            .scroll_to_item(place / COLUMNS, ScrollStrategy::Center);
        // Category headings are rows of the model list too.
        let mut row = 0;
        let mut category = "";
        for other in self.kinds.iter().filter(|k| k.tab == kind.tab) {
            if kind.tab == Tab::Weapons && other.category != category {
                category = &other.category;
                row += 1;
            }
            if other.item == kind.item {
                break;
            }
            row += 1;
        }
        self.model_scroll.scroll_to_item(row);
    }

    fn scroll_to_top(&self) {
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn slot(&self) -> usize {
        TABS.iter()
            .position(|(tab, _)| *tab == self.tab)
            .unwrap_or(0)
    }

    fn is_chosen(&self, kind: &Kind, entry: &Entry) -> bool {
        let choices = &self.settings.choices;
        match kind.tab {
            Tab::Weapons | Tab::Knives | Tab::Gloves => self.chosen_skin(kind, entry).is_some(),
            Tab::Agents => choices.agents[side(kind.item)] == entry.model,
            Tab::Music => choices.music.map(u32::from) == Some(entry.skin.paint),
        }
    }

    /// The choice for the match if it is this skin, with its float and pattern.
    fn chosen_skin(&self, kind: &Kind, entry: &Entry) -> Option<Skin> {
        let choices = &self.settings.choices;
        let chosen = match kind.tab {
            Tab::Weapons => choices.weapons.get(&kind.item).copied(),
            Tab::Knives => choices.knife.filter(|c| c.0 == kind.item).map(|c| c.1),
            Tab::Gloves => choices.gloves.filter(|c| c.0 == kind.item).map(|c| c.1),
            Tab::Agents | Tab::Music => None,
        };
        chosen.filter(|skin| skin.paint == entry.skin.paint)
    }

    /// Opens the window for the float and pattern. False if the entry has neither.
    fn edit(&mut self, at: usize, i: usize, inventory: bool) -> bool {
        let (kind, entry) = (&self.kinds[at], &self.kinds[at].entries[i]);
        if matches!(kind.tab, Tab::Agents | Tab::Music) || entry.skin.paint == 0 {
            return false;
        }
        let now = if inventory {
            self.added(kind, entry)
                .map(|added| (added.wear, added.seed))
        } else {
            (self.chosen_skin(kind, entry)).map(|skin| (skin.wear, skin.seed))
        };
        let (wear, seed) = now.unwrap_or((NEW, 0));
        self.editor = Some(Editor {
            kind: at,
            entry: i,
            inventory,
            wear: wear.clamp(entry.wear.0, entry.wear.1),
            seed,
            held: None,
        });
        true
    }

    fn apply_editor(&mut self) {
        let Some(editor) = self.editor.take() else {
            return;
        };
        let (kind, entry) = (
            &self.kinds[editor.kind],
            &self.kinds[editor.kind].entries[editor.entry],
        );
        let skin = Skin {
            wear: editor.wear,
            seed: editor.seed,
            ..entry.skin
        };
        if editor.inventory {
            let id = item_and_paint(kind, entry);
            if self.added(kind, entry).is_none() {
                self.change_inventory(editor.kind, editor.entry, [false; 2]);
            }
            let mut list = self.settings.choices.inventory.iter_mut();
            if let Some(added) = list.find(|added| (added.item, added.paint) == id) {
                (added.wear, added.seed) = (skin.wear, skin.seed);
            }
        } else {
            let choices = &mut self.settings.choices;
            match kind.tab {
                Tab::Knives => choices.knife = Some((kind.item, skin)),
                Tab::Gloves => choices.gloves = Some((kind.item, skin)),
                _ => drop(choices.weapons.insert(kind.item, skin)),
            }
        }
        self.send();
        self.save();
    }

    fn chosen<'a>(&self, kind: &'a Kind) -> Option<&'a Entry> {
        kind.entries.iter().find(|e| self.is_chosen(kind, e))
    }

    /// Choosing the chosen skin again removes it.
    fn choose(&mut self, kind: usize, entry: usize) {
        let kind = &self.kinds[kind];
        let entry = &kind.entries[entry];
        let remove = self.is_chosen(kind, entry);
        let choice = (!remove).then_some((kind.item, entry.skin));
        let choices = &mut self.settings.choices;
        match kind.tab {
            Tab::Knives => choices.knife = choice,
            Tab::Gloves => choices.gloves = choice,
            Tab::Agents => {
                choices.agents[side(kind.item)] = entry.model.clone().filter(|_| !remove);
            }
            Tab::Music => choices.music = choice.and_then(|(_, kit)| kit.paint.try_into().ok()),
            Tab::Weapons if remove => drop(choices.weapons.remove(&kind.item)),
            Tab::Weapons => drop(choices.weapons.insert(kind.item, entry.skin)),
        }
        self.send();
        self.save();
    }

    fn added(&self, kind: &Kind, entry: &Entry) -> Option<&Added> {
        (self.settings.choices.inventory.iter())
            .find(|added| (added.item, added.paint) == item_and_paint(kind, entry))
    }

    /// Equips the skin on these sides, or takes it off if it already is. Without a side, adds it to
    /// the game's inventory or removes it.
    fn change_inventory(&mut self, kind: usize, entry: usize, sides: [bool; 2]) {
        let kind = &self.kinds[kind];
        let entry = &kind.entries[entry];
        let (item, paint) = item_and_paint(kind, entry);
        if kind.tab == Tab::Agents
            && let Some(model) = &entry.model
        {
            let models = &mut self.settings.choices.agent_models;
            models.insert(item, model.clone());
        }
        let added = Added {
            item,
            paint,
            rarity: catalog::rank(entry.color) as u8 + 1,
            old_model: entry.skin.old_model,
            wear: NEW.clamp(entry.wear.0, entry.wear.1),
            seed: 0,
            loadout: [false; 2],
        };
        // One knife, one pair of gloves and one skin of each gun can be equipped on a side.
        let same_slot: Vec<u16> = match kind.tab {
            Tab::Weapons => vec![kind.item],
            tab => (self.kinds.iter().filter(|k| k.tab == tab))
                .map(|k| k.item)
                .collect(),
        };
        toggle(
            &mut self.settings.choices.inventory,
            added,
            sides,
            &same_slot,
        );
        self.send();
        self.save();
    }

    /// The panel's corner, kept on the screen even if the screen got smaller.
    fn corner(&self, screen: Size<Pixels>) -> Point<Pixels> {
        let room = point(screen.width - PANEL.width, screen.height - PANEL.height);
        let at = self
            .settings
            .position
            .map_or(point(room.x / 2., room.y / 2.), |(x, y)| {
                point(px(x), px(y))
            });
        point(at.x.min(room.x).max(px(0.)), at.y.min(room.y).max(px(0.)))
    }

    fn drag(&mut self, event: &MouseMoveEvent) -> bool {
        let Some(grabbed) = self.grabbed else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.drop_panel();
            return false;
        }
        let at = event.position - grabbed;
        self.settings.position = Some((at.x.into(), at.y.into()));
        true
    }

    fn drop_panel(&mut self) {
        if self.grabbed.take().is_some() {
            self.save();
        }
    }

    /// The empty strips that move the panel.
    fn handle_bar(&self, cx: &mut Context<Self>) -> Div {
        div().cursor_move().on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, _| {
                this.grabbed = Some(event.position - this.corner(window.viewport_size()));
            }),
        )
    }

    fn send(&mut self) {
        let sent = serde_json::to_string(&self.settings.choices)
            .map_err(anyhow::Error::from)
            .and_then(|line| Ok(writeln!(self.core, "{line}")?));
        if let Err(e) = sent {
            self.error = Some(format!("The game part is not running: {e:#}"));
        }
    }

    fn save(&mut self) {
        if let Err(e) = self.settings.save() {
            self.error = Some(format!("Could not save: {e:#}"));
        }
    }

    fn key(&mut self, event: &KeyDownEvent) {
        let key = &event.keystroke;
        if self.editor.is_some() {
            match key.key.as_str() {
                "escape" => self.editor = None,
                "enter" => self.apply_editor(),
                _ => {}
            }
            return;
        }
        match key.key.as_str() {
            "escape" if self.clicked.is_some() => self.clicked = None,
            "escape" => drop(self.events.unbounded_send(Event::Toggle)),
            "backspace" => drop(self.search.pop()),
            _ if key.modifiers.control || key.modifiers.alt || key.modifiers.platform => return,
            _ => match &key.key_char {
                Some(text) if !text.chars().any(char::is_control) => self.search.push_str(text),
                _ => return,
            },
        }
        self.scroll_to_top();
    }

    fn theme(&self) -> &'static Theme {
        THEMES.get(self.settings.theme).unwrap_or(&THEMES[0])
    }

    /// A row in the sidebar or the model list.
    fn row(&self, id: impl Into<gpui::ElementId>, label: &str, active: bool) -> Stateful<Div> {
        let theme = self.theme();
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .py_1p5()
            .rounded_md()
            .cursor_pointer()
            .text_color(rgb(if active { theme.text } else { theme.dim }))
            .when(active, |row| row.bg(rgb(theme.accent)))
            .when(!active, |row| row.hover(|row| row.bg(rgb(theme.card))))
            .child(label.to_owned())
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme();
        let ready = self.status.starts_with("Ready");
        div()
            .w(px(190.))
            .h_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .bg(rgb(theme.side))
            .border_r_1()
            .border_color(rgb(theme.border))
            .child(
                self.handle_bar(cx)
                    .px_3()
                    .pt_3()
                    .pb_6()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .child("Skin Changer"),
            )
            .children(TABS.map(|(tab, name)| {
                self.row(name, name, self.tab == tab).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.tab = tab;
                        this.search.clear();
                        this.scroll_to_choice();
                        cx.notify();
                    },
                ))
            }))
            .child(div().flex_1())
            .children(THEMES.iter().enumerate().map(|(i, option)| {
                self.row(option.name, option.name, self.theme().name == option.name)
                    .text_sm()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings.theme = i;
                        this.save();
                        cx.notify();
                    }))
            }))
            .child(
                self.row("quit", "Quit", false)
                    .text_sm()
                    .on_click(cx.listener(|this, _, _, _| {
                        drop(this.events.unbounded_send(Event::Quit));
                    })),
            )
            .child(
                div()
                    .pt_3()
                    .px_3()
                    .flex()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(theme.dim))
                    .child(
                        div()
                            .mt_1()
                            .size_2()
                            .flex_none()
                            .rounded_full()
                            .bg(rgb(if ready { 0x4caf50 } else { 0xe0a030 })),
                    )
                    .child(div().min_w_0().child(self.status.clone())),
            )
    }

    fn models(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme();
        let slot = self.slot();
        let mut category = "";
        let mut rows = Vec::new();
        for kind in self.kinds.iter().filter(|k| k.tab == self.tab) {
            if self.tab == Tab::Weapons && kind.category != category {
                category = &kind.category;
                rows.push(
                    div()
                        .px_3()
                        .pt_3()
                        .pb_1()
                        .text_xs()
                        .text_color(rgb(theme.dim))
                        .child(category.to_uppercase())
                        .into_any_element(),
                );
            }
            let item = kind.item;
            let active = self.open_items[slot] == item;
            rows.push(
                self.row(("model", usize::from(item)), &kind.name, active)
                    .text_sm()
                    .when(self.chosen(kind).is_some(), |row| {
                        let color = if active { theme.text } else { theme.accent };
                        row.child(div().size_2().rounded_full().bg(rgb(color)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_items[slot] = item;
                        this.search.clear();
                        this.scroll_to_choice();
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        div()
            .id(("models", slot))
            .w(px(180.))
            .h_full()
            .flex_none()
            .p_2()
            .overflow_y_scroll()
            .track_scroll(&self.model_scroll)
            .border_r_1()
            .border_color(rgb(theme.border))
            .children(rows)
    }

    /// The open model and the positions of its skins that match the search.
    fn visible(&self) -> Option<(usize, Vec<usize>)> {
        let item = self.open_items[self.slot()];
        let at = self
            .kinds
            .iter()
            .position(|k| k.tab == self.tab && k.item == item)?;
        let search = self.search.trim().to_lowercase();
        let matching = (self.kinds[at].entries.iter().enumerate())
            .filter(|(_, e)| e.name.to_lowercase().contains(&search))
            .map(|(i, _)| i)
            .collect();
        Some((at, matching))
    }

    fn card(&self, at: usize, i: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme();
        let (kind, entry) = (&self.kinds[at], &self.kinds[at].entries[i]);
        let chosen = self.is_chosen(kind, entry);
        // Like the game: blue for the counter-terrorists, yellow for the terrorists.
        let marks = match self.added(kind, entry).map(|added| added.loadout) {
            None => vec![],
            Some([false, false]) => vec![("In inventory", theme.accent, theme.text)],
            Some([true, true]) if kind.tab == Tab::Weapons => {
                vec![("In loadout", theme.accent, theme.text)]
            }
            Some([t, ct]) => [("CT", 0x5b9bff, 0x000000, ct), ("T", 0xeac54f, 0x000000, t)]
                .into_iter()
                .filter(|mark| mark.3)
                .map(|(label, back, front, _)| (label, back, front))
                .collect(),
        };
        let picture = self
            .pictures
            .contains(&entry.picture.id)
            .then(|| catalog::picture_path(&entry.picture.id).ok())
            .flatten();
        div()
            .id(gpui::SharedString::from(entry.picture.id.clone()))
            .relative()
            .w(px(158.))
            .h(px(150.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded_md()
            .cursor_pointer()
            .border_2()
            .border_color(rgb(if chosen { theme.accent } else { theme.card }))
            .bg(rgb(theme.card))
            .hover(|card| card.bg(rgb(theme.hover)))
            .child(
                div()
                    .h(px(104.))
                    .p_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .children(picture.map(|p| img(p).size_full().object_fit(ObjectFit::Contain))),
            )
            .child(div().h(px(3.)).bg(rgb(entry.color)))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .truncate()
                    .child(entry.name.clone()),
            )
            .child(div().absolute().top_1().left_1().flex().gap_1().children(
                marks.into_iter().map(|(label, back, front)| {
                    div()
                        .px_1()
                        .rounded_sm()
                        .bg(rgb(back))
                        .text_color(rgb(front))
                        .text_xs()
                        .child(label)
                }),
            ))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.edit(at, i, false) {
                    this.choose(at, i);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.clicked = Some((at, i, event.position));
                    cx.notify();
                }),
            )
    }

    /// The menu of a right-clicked skin, above a layer that closes it.
    fn skin_menu(&self, screen: Size<Pixels>, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        const SIZE: Size<Pixels> = Size {
            width: px(210.),
            height: px(222.),
        };
        let (at, i, place) = self.clicked?;
        let theme = self.theme();
        let (kind, entry) = (&self.kinds[at], &self.kinds[at].entries[i]);
        let added = self.added(kind, entry);
        let row = |sides: [bool; 2], label: &str| {
            self.row(gpui::SharedString::from(label.to_owned()), label, false)
                .text_sm()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change_inventory(at, i, sides);
                    this.clicked = None;
                    cx.notify();
                }))
        };
        let [t, ct] = added.map_or([false; 2], |added| added.loadout);
        let edit = |label: &'static str| {
            self.row(label, label, false)
                .text_sm()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.edit(at, i, true) {
                        this.change_inventory(at, i, [false; 2]);
                    }
                    this.clicked = None;
                    cx.notify();
                }))
        };
        let has_paint = !matches!(kind.tab, Tab::Agents | Tab::Music) && entry.skin.paint != 0;
        let mut rows = Vec::new();
        if added.is_none() {
            rows.push(edit("Add to inventory"));
        } else {
            rows.push(row([false; 2], "Remove from inventory"));
            if has_paint {
                rows.push(edit("Change float and pattern"));
            }
        }
        if kind.tab == Tab::Weapons {
            let label = if t && ct {
                "Remove from loadout"
            } else {
                "Add to loadout"
            };
            rows.push(row([true; 2], label));
        } else if matches!(kind.tab, Tab::Knives | Tab::Gloves) {
            // Agents belong to one side and music kits to none; the game's own menu equips them.
            let label = if t && ct {
                "Remove on both sides"
            } else {
                "Replace on both sides"
            };
            rows.push(row([true; 2], label));
            let label = if ct { "Remove on CT" } else { "Replace on CT" };
            rows.push(row([false, true], label));
            let label = if t { "Remove on T" } else { "Replace on T" };
            rows.push(row([true, false], label));
        }
        let menu = div()
            .occlude()
            .absolute()
            .left(place.x.min(screen.width - SIZE.width))
            .top(place.y.min(screen.height - SIZE.height))
            .w(SIZE.width)
            .p_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(theme.border))
            .bg(rgb(theme.side))
            .text_color(rgb(theme.text))
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(rgb(theme.dim))
                    .truncate()
                    .child(entry.name.clone()),
            )
            .children(rows);
        Some(
            div()
                .absolute()
                .size_full()
                .child(
                    div()
                        .id("close skin menu")
                        .occlude()
                        .absolute()
                        .size_full()
                        .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                            this.clicked = None;
                            cx.notify();
                        })),
                )
                .child(menu),
        )
    }

    fn slider(
        &self,
        slider: Slider,
        label: String,
        part: f32,
        range: (f32, f32),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = self.theme();
        let name = if slider == Slider::Wear {
            "wear"
        } else {
            "seed"
        };
        let button = |up: bool, cx: &mut Context<Self>| {
            div()
                .id((name, usize::from(up)))
                .px_3()
                .rounded_md()
                .cursor_pointer()
                .bg(rgb(theme.card))
                .hover(|button| button.bg(rgb(theme.hover)))
                .child(if up { "+" } else { "-" })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(editor) = &mut this.editor {
                        editor.step(slider, up, range);
                        cx.notify();
                    }
                }))
        };
        let (down, up) = (button(false, cx), button(true, cx));
        let parts = match slider {
            Slider::Wear => conditions(range),
            Slider::Seed => vec![("", 1., GREEN, GREEN)],
        };
        let names = (slider == Slider::Wear).then(|| {
            div()
                .flex()
                .text_xs()
                .text_color(rgb(theme.dim))
                .children(parts.iter().map(|&(name, share, ..)| {
                    let width = TRACK * share;
                    div()
                        .w(width)
                        .flex()
                        .justify_center()
                        // No room for the name of a very short part.
                        .when(width >= px(18.), |part| part.child(name))
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(div().flex_1().child(label))
                    .child(down)
                    .child(up),
            )
            .children(names)
            .child(
                // Higher than the bar it shows, so it is easy to hit.
                div()
                    .relative()
                    .w(TRACK)
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            if let Some(editor) = &mut this.editor {
                                editor.held = Some(slider);
                            }
                            this.slide(event.position, window.viewport_size());
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(8.))
                            .flex()
                            .rounded_sm()
                            .overflow_hidden()
                            .children(parts.into_iter().map(|(_, share, from, to)| {
                                div().h_full().w(TRACK * share).bg(linear_gradient(
                                    90.,
                                    linear_color_stop(rgb(from), 0.),
                                    linear_color_stop(rgb(to), 1.),
                                ))
                            })),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(TRACK * part.clamp(0., 1.) - px(3.))
                            .top(px(2.))
                            .w(px(6.))
                            .h(px(18.))
                            .rounded_sm()
                            .bg(rgb(0xffffff)),
                    ),
            )
    }

    /// The top left corner of the editor: the middle of the panel.
    fn editor_corner(&self, screen: Size<Pixels>) -> Point<Pixels> {
        let corner = self.corner(screen);
        point(
            corner.x + (PANEL.width - EDITOR.width) / 2.,
            corner.y + (PANEL.height - EDITOR.height) / 2.,
        )
    }

    /// Moves the held slider to the mouse. False if none is held.
    fn slide(&mut self, mouse: Point<Pixels>, screen: Size<Pixels>) -> bool {
        let start = self.editor_corner(screen).x + (EDITOR.width - TRACK) / 2.;
        let Some(editor) = &mut self.editor else {
            return false;
        };
        let Some(held) = editor.held else {
            return false;
        };
        let range = self.kinds[editor.kind].entries[editor.entry].wear;
        editor.set(held, (mouse.x - start) / TRACK, range);
        true
    }

    /// The window for the float and pattern, above a layer that closes it.
    fn editor(&self, screen: Size<Pixels>, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let editor = self.editor.as_ref()?;
        let theme = self.theme();
        let kind = &self.kinds[editor.kind];
        let entry = &kind.entries[editor.entry];
        let (low, high) = entry.wear;
        let corner = self.editor_corner(screen);
        let picture = (self.pictures.contains(&entry.picture.id))
            .then(|| catalog::picture_path(&entry.picture.id).ok())
            .flatten();
        let button = |label: &'static str, color: u32| {
            div()
                .id(label)
                .flex_1()
                .py_2()
                .flex()
                .justify_center()
                .rounded_md()
                .cursor_pointer()
                .bg(rgb(color))
                .child(label)
        };
        let apply = match (editor.inventory, self.added(kind, entry).is_some()) {
            (true, false) => "Add to inventory",
            _ => "Apply",
        };
        let chosen = !editor.inventory && self.is_chosen(kind, entry);
        let wear = self.slider(
            Slider::Wear,
            format!("Float {:.4}  {}", editor.wear, condition(editor.wear)),
            (editor.wear - low) / (high - low),
            entry.wear,
            cx,
        );
        let seed = self.slider(
            Slider::Seed,
            format!("Pattern {}", editor.seed),
            f32::from(editor.seed) / f32::from(LAST_SEED),
            entry.wear,
            cx,
        );
        let window = div()
            .absolute()
            .left(corner.x)
            .top(corner.y)
            .w(EDITOR.width)
            .h(EDITOR.height)
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .py_4()
            .rounded_lg()
            .border_1()
            .border_color(rgb(theme.border))
            .bg(rgb(theme.side))
            .text_color(rgb(theme.text))
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(TRACK)
                    .truncate()
                    .font_weight(FontWeight::BOLD)
                    .child(format!("{} | {}", kind.name, entry.name)),
            )
            .child(
                div()
                    .w(TRACK)
                    .h(px(190.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .children(picture.map(|p| img(p).size_full().object_fit(ObjectFit::Contain))),
            )
            .child(wear)
            .child(seed)
            .child(
                div()
                    .w(TRACK)
                    .flex()
                    .gap_2()
                    .when(chosen, |row| {
                        row.child(button("Remove", theme.card).on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(editor) = this.editor.take() {
                                    this.choose(editor.kind, editor.entry);
                                }
                                cx.notify();
                            },
                        )))
                    })
                    .child(
                        button(apply, theme.accent).on_click(cx.listener(|this, _, _, cx| {
                            this.apply_editor();
                            cx.notify();
                        })),
                    ),
            );
        Some(
            div()
                .id("close editor")
                .occlude()
                .absolute()
                .size_full()
                .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                    this.editor = None;
                    cx.notify();
                }))
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                    if event.pressed_button != Some(MouseButton::Left) {
                        if let Some(editor) = &mut this.editor {
                            editor.held = None;
                        }
                    } else if this.slide(event.position, window.viewport_size()) {
                        cx.notify();
                    }
                }))
                .child(window),
        )
    }

    fn request_picture(&mut self, picture: &Picture) {
        if self.requested.insert(picture.id.clone()) {
            let _ = self.want_picture.send(picture.clone());
        }
    }

    fn grid(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let note = |text: String| div().p_4().child(text).into_any_element();
        let Some((at, matching)) = self.visible() else {
            return note("Loading skins...".into());
        };
        if matching.is_empty() {
            return note(format!("No skin matches \"{}\"", self.search));
        }
        let rows = matching.len().div_ceil(COLUMNS);
        let list = uniform_list(
            "skins",
            rows,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let mut rows = Vec::new();
                for row in range {
                    let from = row * COLUMNS;
                    let shown = &matching[from..matching.len().min(from + COLUMNS)];
                    for &i in shown {
                        let picture = this.kinds[at].entries[i].picture.clone();
                        this.request_picture(&picture);
                    }
                    let cards: Vec<_> = shown
                        .iter()
                        .map(|&i| this.card(at, i, cx).into_any_element())
                        .collect();
                    rows.push(div().flex().gap_3().pb_3().children(cards));
                }
                rows
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        // Pictures of a model leave memory when another model is opened.
        div()
            .size_full()
            .image_cache(retain_all(("pictures", at)))
            .child(list)
            .into_any_element()
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme();
        let empty = self.search.is_empty();
        let kind = self.visible().map(|(at, _)| &self.kinds[at]);
        let chosen = kind
            .and_then(|kind| self.chosen(kind))
            .map_or("Nothing chosen", |entry| &entry.name);
        self.handle_bar(cx)
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .min_w_0()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .child(kind.map_or(String::new(), |k| k.name.clone())),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(theme.dim))
                            .truncate()
                            .child(chosen.to_owned()),
                    ),
            )
            .child(
                div()
                    .w(px(280.))
                    .flex_none()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(theme.card))
                    .border_1()
                    .border_color(rgb(if empty { theme.border } else { theme.accent }))
                    .text_color(rgb(if empty { theme.dim } else { theme.text }))
                    .truncate()
                    .child(if empty {
                        "Type to search...".to_owned()
                    } else {
                        format!("{}|", self.search)
                    }),
            )
    }
}

impl Render for Menu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme();
        let corner = self.corner(window.viewport_size());
        let panel = div()
            .absolute()
            .left(corner.x)
            .top(corner.y)
            .w(PANEL.width)
            .h(PANEL.height)
            .flex()
            .overflow_hidden()
            .rounded_lg()
            .border_1()
            .border_color(rgb(theme.border))
            .bg(rgb(theme.main))
            .text_color(rgb(theme.text))
            .child(self.sidebar(cx))
            .when(self.tab != Tab::Music, |panel| panel.child(self.models(cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_4()
                    .child(self.header(cx))
                    .children(
                        self.error
                            .clone()
                            .map(|error| div().text_sm().text_color(rgb(0xff6b6b)).child(error)),
                    )
                    .child(div().flex_1().min_h_0().child(self.grid(cx))),
            );
        // Covers the screen but stays invisible, so the panel can move anywhere.
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, _, cx| {
                this.key(event);
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|this, event, _, cx| {
                if this.drag(event) {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drop_panel()),
            )
            .size_full()
            .child(panel)
            .children(self.skin_menu(window.viewport_size(), cx))
            .children(self.editor(window.viewport_size(), cx))
    }
}

/// The place of a team number in `Choices::agents`.
fn side(team: u16) -> usize {
    usize::from(team == 3)
}

/// What an entry is in the game's inventory.
fn item_and_paint(kind: &Kind, entry: &Entry) -> (u16, u32) {
    match kind.tab {
        Tab::Agents => (entry.skin.paint as u16, 0),
        Tab::Music => (MUSIC_KIT, entry.skin.paint),
        _ => (kind.item, entry.skin.paint),
    }
}

/// See `Menu::change_inventory`. `same_slot` are the items that cannot be equipped together.
fn toggle(inventory: &mut Vec<Added>, mut added: Added, sides: [bool; 2], same_slot: &[u16]) {
    let same = |other: &Added| (other.item, other.paint) == (added.item, added.paint);
    let place = inventory.iter().position(same);
    if sides == [false; 2] {
        match place {
            Some(place) => drop(inventory.remove(place)),
            None => inventory.push(added),
        }
        return;
    }
    let was = place.map_or([false; 2], |place| inventory[place].loadout);
    let on = (0..2).any(|side| sides[side] && !was[side]);
    added.loadout = [0, 1].map(|side| if sides[side] { on } else { was[side] });
    if on {
        for other in inventory.iter_mut().filter(|o| same_slot.contains(&o.item)) {
            other.loadout = [0, 1].map(|side| other.loadout[side] && !sides[side]);
        }
    }
    match place {
        Some(place) => inventory[place] = added,
        None => inventory.push(added),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_side_has_one_knife() {
        const T: [bool; 2] = [true, false];
        const CT: [bool; 2] = [false, true];
        let knife = |item| Added {
            item,
            paint: 417,
            rarity: 6,
            old_model: false,
            wear: NEW,
            seed: 0,
            loadout: [false; 2],
        };
        let mut list = Vec::new();
        let mut click = |item, sides| {
            toggle(&mut list, knife(item), sides, &[507, 522]);
            list.iter().map(|a| (a.item, a.loadout)).collect::<Vec<_>>()
        };
        assert_eq!(click(507, CT), [(507, CT)]);
        assert_eq!(click(507, T), [(507, [true; 2])]);
        // Another knife takes only the side it is put on.
        assert_eq!(click(522, T), [(507, CT), (522, T)]);
        assert_eq!(click(522, T), [(507, CT), (522, [false; 2])]);
        assert_eq!(click(507, [false; 2]), [(522, [false; 2])]);
        assert_eq!(click(522, [true; 2]), [(522, [true; 2])]);
        assert_eq!(click(522, [true; 2]), [(522, [false; 2])]);
    }

    #[test]
    fn sliders_stay_in_the_range_of_the_skin() {
        let range = (0.06, 0.8);
        let mut editor = Editor {
            kind: 0,
            entry: 0,
            inventory: false,
            wear: NEW,
            seed: 0,
            held: None,
        };
        editor.set(Slider::Wear, -1., range);
        editor.step(Slider::Wear, false, range);
        assert_eq!(editor.wear, 0.06);
        editor.set(Slider::Wear, 2., range);
        assert!((editor.wear - 0.8).abs() < 1e-6);
        editor.step(Slider::Seed, false, range);
        assert_eq!(editor.seed, 0);
        editor.set(Slider::Seed, 0.661, range);
        assert_eq!(editor.seed, 661);
        editor.set(Slider::Seed, 9., range);
        editor.step(Slider::Seed, true, range);
        assert_eq!(editor.seed, LAST_SEED);
        assert_eq!(
            (condition(0.0699), condition(0.45)),
            ("Factory New", "Battle-Scarred")
        );
    }

    #[test]
    fn the_scale_shows_only_the_conditions_a_skin_has() {
        let names = |range| conditions(range).iter().map(|c| c.0).collect::<Vec<_>>();
        assert_eq!(names((0., 1.)), ["FN", "MW", "FT", "WW", "BS"]);
        assert_eq!(names((0., 0.08)), ["FN", "MW"]);
        assert_eq!(names((0.4, 1.)), ["WW", "BS"]);
        let whole: f32 = conditions((0.06, 0.8)).iter().map(|c| c.1).sum();
        assert!((whole - 1.).abs() < 1e-5);
        assert_eq!(
            (condition(0.07), condition(0.4)),
            ("Minimal Wear", "Well-Worn")
        );
    }

    #[test]
    fn the_first_saved_lists_still_load() {
        let load = |loadout| {
            let saved = format!(r#"{{"item":7,"paint":44,"rarity":6,"loadout":{loadout}}}"#);
            let added = serde_json::from_str::<Added>(&saved).unwrap();
            assert_eq!((added.wear, added.seed), (NEW, 0));
            added.loadout
        };
        assert_eq!(load("true"), [true; 2]);
        assert_eq!(load("false"), [false; 2]);
        assert_eq!(load("[true,false]"), [true, false]);
    }
}
