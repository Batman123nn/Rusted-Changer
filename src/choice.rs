//! What the menu sends to the game part, one JSON line per change. Also what is saved.
use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

/// Almost new, for skins saved before the wear could be chosen.
pub const NEW: f32 = 0.01;
/// The highest pattern number the game uses.
pub const LAST_SEED: u16 = 1000;

fn new() -> f32 {
    NEW
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Skin {
    pub paint: u32,
    /// Drawn for the weapon model from before CS2.
    pub old_model: bool,
    /// The float: 0 is new, 1 is the most worn.
    #[serde(default = "new")]
    pub wear: f32,
    /// The pattern.
    #[serde(default)]
    pub seed: u16,
}

impl Skin {
    pub fn new(paint: u32, old_model: bool) -> Self {
        Self {
            paint,
            old_model,
            wear: NEW,
            seed: 0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    pub weapons: BTreeMap<u16, Skin>,
    pub knife: Option<(u16, Skin)>,
    pub gloves: Option<(u16, Skin)>,
    /// Player models for the terrorist and the counter-terrorist side.
    pub agents: [Option<String>; 2],
    /// The player models of agents in `inventory`, by item.
    pub agent_models: BTreeMap<u16, String>,
    pub music: Option<u16>,
    /// Items shown in the game's own inventory.
    pub inventory: Vec<Added>,
    /// Which of those the player equipped in the game's own menu: team, slot and item ID.
    pub equipped: Vec<(usize, usize, u64)>,
}

/// The item every music kit is; the paint says which one.
pub const MUSIC_KIT: u16 = 1314;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Added {
    pub item: u16,
    pub paint: u32,
    /// 1 (common) to 7 (contraband).
    pub rarity: u8,
    /// See `Skin`. The first saved lists did not have it.
    #[serde(default)]
    pub old_model: bool,
    /// See `Skin`.
    #[serde(default = "new")]
    pub wear: f32,
    #[serde(default)]
    pub seed: u16,
    /// Also equipped in the loadout screen, for the terrorists and the counter-terrorists.
    #[serde(deserialize_with = "sides")]
    pub loadout: [bool; 2],
}

/// The first saved lists had one answer for both sides.
fn sides<'de, D: Deserializer<'de>>(from: D) -> Result<[bool; 2], D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Both(bool),
        Each([bool; 2]),
    }
    Ok(match Saved::deserialize(from)? {
        Saved::Both(on) => [on; 2],
        Saved::Each(sides) => sides,
    })
}
