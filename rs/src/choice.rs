//! What the menu sends to the game part, one JSON line per change. Also what is saved.
use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Skin {
    pub paint: u32,
    /// Drawn for the weapon model from before CS2.
    pub old_model: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    pub weapons: BTreeMap<u16, Skin>,
    pub knife: Option<(u16, Skin)>,
    pub gloves: Option<(u16, Skin)>,
    /// Player models for the terrorist and the counter-terrorist side.
    pub agents: [Option<String>; 2],
    pub music: Option<u16>,
    /// Items shown in the game's own inventory.
    pub inventory: Vec<Added>,
    /// Which of those the player equipped in the game's own menu: team, slot and item ID.
    pub equipped: Vec<(usize, usize, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Added {
    pub item: u16,
    pub paint: u32,
    /// 1 (common) to 7 (contraband).
    pub rarity: u8,
    /// See `Skin`. The first saved lists did not have it.
    #[serde(default)]
    pub old_model: bool,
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
