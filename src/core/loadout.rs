//! The equipped items, which the main menu plays and the loadout screen shows.
//!
//! Only this computer's copy is changed. The game tells Valve about equipped items through a
//! separate list that its own menus fill, and this never touches that list. Equipping an
//! item in the game's own menu does fill it, so `inventory` stops the game from sending it.
use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Result, ensure};

use crate::{
    choice::{Added, Choices, MUSIC_KIT},
    inventory::{fake_id, is_fake},
    process::{CLIENT, Process, Writer},
    skin::{is_gloves, is_knife},
};

// The menu music asking the inventory manager for team 0, slot 54.
#[cfg(target_os = "linux")]
const ASK_FOR_KIT: &str =
    "E8 ? ? ? ? 48 8D 0D ? ? ? ? BA 36 00 00 00 31 F6 48 89 C7 E8 ? ? ? ? 4C 8B AB";
#[cfg(windows)]
const ASK_FOR_KIT: &str =
    "E8 ? ? ? ? 4C 8D 0D ? ? ? ? 33 D2 41 B8 36 00 00 00 48 8B C8 E8 ? ? ? ? 48 8B D8";
/// Not in the dump; `slots` checks what it finds there.
#[cfg(target_os = "linux")]
pub const INVENTORY: u64 = 0x12c818;
#[cfg(windows)]
pub const INVENTORY: u64 = 0x528d0;
const LOADOUT: u64 = 0x90;
const TEAMS: usize = 4;
const SLOTS: usize = 58;
const SLOT_SIZE: usize = 16;
const KNIFE_SLOT: usize = 0;
const GLOVES_SLOT: usize = 41;
const MUSIC_SLOT: usize = 54;
const NOTHING: u16 = 0xffff;
/// From here on, an item ID is not a real item but describes one.
pub const DESCRIBED: u64 = 0xf000_0000_0000_0000;

/// What a slot holds: an item ID and the kind of item.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    id: u64,
    item: u16,
}

impl Slot {
    fn described(item: u16, paint: u16) -> Self {
        let id = DESCRIBED | u64::from(paint) << 16 | u64::from(item);
        Self { id, item }
    }

    fn read(bytes: &[u8]) -> Self {
        Self {
            id: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            item: u16::from_le_bytes(bytes[8..10].try_into().unwrap()),
        }
    }

    fn bytes(self) -> [u8; 10] {
        let mut bytes = [0; 10];
        bytes[..8].copy_from_slice(&self.id.to_le_bytes());
        bytes[8..].copy_from_slice(&self.item.to_le_bytes());
        bytes
    }

    fn is_valid(self) -> bool {
        (self.id == 0) == (self.item == NOTHING)
    }
}

/// What the choices put in a slot that holds `own`, if anything. `present` are the IDs of our
/// items that the game's inventory has.
fn chosen(
    choices: &Choices,
    present: &HashSet<u64>,
    team: usize,
    slot: usize,
    own: Slot,
) -> Option<Slot> {
    if (team, slot) == (0, MUSIC_SLOT) {
        // The game only accepts a kit that is in the inventory.
        let kit = (choices.inventory.iter()).find(|added| {
            added.item == MUSIC_KIT && Some(added.paint) == choices.music.map(u32::from)
        })?;
        let id = fake_id(kit)?;
        return present.contains(&id).then_some(Slot {
            id,
            item: MUSIC_KIT,
        });
    }
    if !matches!(team, 2 | 3) {
        return None;
    }
    let fits = |added: &&Added| {
        added.loadout[team - 2]
            && match slot {
                KNIFE_SLOT => is_knife(added.item),
                GLOVES_SLOT => is_gloves(added.item),
                _ => added.item == own.item,
            }
    };
    let added = choices.inventory.iter().find(fits)?;
    let id = fake_id(added)?;
    present.contains(&id).then_some(Slot {
        id,
        item: added.item,
    })
}

/// The player's own item and what we left there, for each slot's address.
pub type Changed = HashMap<u64, (Slot, Slot)>;

/// The player's own item in a slot that holds `now`.
fn own(now: Slot, changed: Option<&(Slot, Slot)>) -> Slot {
    match changed {
        // One of our items that we did not put there was equipped in the game's own menu.
        Some((own, ours)) if *ours == now || is_fake(now.id) => *own,
        // Left by a tool that was killed; the real item is back after a restart of the game.
        _ if is_fake(now.id) || (now.id >= DESCRIBED && now.item == MUSIC_KIT) => {
            Slot::described(now.item, 0)
        }
        // Steam may load the inventory again and bring the real items back.
        _ => now,
    }
}

/// Our items that the player equipped in the game's own menu, by team and slot.
pub type Kept = BTreeMap<(usize, usize), u64>;

/// Notices what the player equipped or took off in a slot that holds `now` and where we left
/// `ours`. Returns the ID of our item that belongs there.
fn keep(
    kept: &mut Kept,
    place: (usize, usize),
    now: Slot,
    ours: Option<Slot>,
    present: &HashSet<u64>,
    settled: bool,
) -> Option<u64> {
    if ours != Some(now) {
        if is_fake(now.id) && present.contains(&now.id) {
            kept.insert(place, now.id);
        } else if settled && ours.is_some_and(|ours| kept.get(&place) == Some(&ours.id)) {
            // shortcut: Steam loading the inventory again looks the same, so the item must be
            // equipped again then; tell the two apart if that turns out to happen often.
            kept.remove(&place);
        }
    }
    kept.get(&place).copied().filter(|id| present.contains(id))
}

pub struct Loadout {
    pub manager: u64,
}

impl Loadout {
    pub fn find(game: &Process) -> Result<Self> {
        let call = game.find_code(CLIENT, ASK_FOR_KIT)?;
        let relative = |at: u64| -> Result<u64> {
            Ok((at + 4).wrapping_add_signed((game.u32(at)? as i32).into()))
        };
        // `lea rax, [manager]; ret`, possibly after `push rbp; mov rbp, rsp`.
        let getter = relative(call + 1)?;
        let load = if game.u32(getter)? & 0xff == 0x55 {
            getter + 4
        } else {
            getter
        };
        ensure!(
            game.u32(load)? & 0xff_ffff == 0x05_8d48,
            "the inventory code changed"
        );
        Ok(Self {
            manager: relative(load + 3)?,
        })
    }

    /// Until it has `settled`, the game may still be loading the player's own loadout.
    ///
    /// Puts the chosen items in their slots and the player's own back in the others. One of our
    /// items that the player equipped in the game's own menu stays. Returns the team and ID of
    /// each of our items that is equipped, or nothing while the slots cannot be read.
    #[allow(clippy::too_many_arguments)]
    pub fn apply(
        &self,
        game: &Process,
        writer: &Writer,
        choices: &Choices,
        present: &HashSet<u64>,
        changed: &mut Changed,
        kept: &mut Kept,
        settled: bool,
    ) -> Result<Option<Vec<(usize, u64)>>> {
        // No inventory yet: the game is still starting.
        let Some(table) = game
            .u64(self.manager + INVENTORY)
            .ok()
            .filter(|inventory| *inventory != 0)
            .map(|inventory| inventory + LOADOUT)
        else {
            return Ok(None);
        };
        let Ok(bytes) = game.bytes::<{ TEAMS * SLOTS * SLOT_SIZE }>(table) else {
            return Ok(None);
        };
        let slots: Vec<Slot> = bytes
            .as_chunks::<SLOT_SIZE>()
            .0
            .iter()
            .map(|slot| Slot::read(slot))
            .collect();
        if !slots.iter().all(|slot| slot.is_valid()) {
            return Ok(None);
        }
        kept.retain(|_, id| (choices.inventory.iter()).any(|added| fake_id(added) == Some(*id)));
        let mut equipped = Vec::new();
        for (i, &now) in slots.iter().enumerate() {
            let address = table + (i * SLOT_SIZE) as u64;
            let place = (i / SLOTS, i % SLOTS);
            let before = changed.get(&address);
            let own = own(now, before);
            let chosen = chosen(choices, present, place.0, place.1, own);
            // A kit chosen in our menu gives way to one equipped in the game's own menu.
            let kept = if chosen.is_none() || place == (0, MUSIC_SLOT) {
                keep(kept, place, now, before.map(|b| b.1), present, settled)
            } else {
                None
            };
            // The low half of our IDs is the kind of item.
            let kept = kept.map(|id| Slot {
                id,
                item: id as u16,
            });
            let wanted = kept.or(chosen).unwrap_or(own);
            if wanted != now {
                writer.write(address, &wanted.bytes())?;
            }
            if is_fake(wanted.id) {
                equipped.push((place.0, wanted.id));
            }
            changed.insert(address, (own, wanted));
        }
        Ok(Some(equipped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::choice::NEW;

    const REAL_AK: Slot = Slot {
        id: 0xc_a850_a177,
        item: 7,
    };

    #[test]
    fn choices_reach_the_right_slots() {
        let added = |item, paint, loadout| Added {
            item,
            paint,
            rarity: 6,
            old_model: false,
            wear: NEW,
            seed: 0,
            loadout,
        };
        let (ak, knife) = (added(7, 44, [true; 2]), added(522, 415, [false, true]));
        let choices = Choices {
            inventory: vec![
                added(7, 1, [false; 2]),
                ak,
                knife,
                added(MUSIC_KIT, 3, [false; 2]),
            ],
            music: Some(3),
            ..Default::default()
        };
        let all: HashSet<u64> = choices.inventory.iter().filter_map(fake_id).collect();
        let id = |slot: Option<Slot>| slot.map(|slot| slot.id);
        assert_eq!(id(chosen(&choices, &all, 2, 15, REAL_AK)), fake_id(&ak));
        assert_eq!(
            id(chosen(&choices, &all, 3, KNIFE_SLOT, REAL_AK)),
            fake_id(&knife)
        );
        assert_eq!(chosen(&choices, &all, 2, KNIFE_SLOT, REAL_AK), None);
        assert_eq!(chosen(&choices, &all, 2, GLOVES_SLOT, REAL_AK), None);
        // Never equip an item the inventory does not have.
        assert_eq!(chosen(&choices, &HashSet::new(), 2, 15, REAL_AK), None);
        let kit = chosen(&choices, &all, 0, MUSIC_SLOT, REAL_AK);
        assert_eq!(id(kit), Some(0x0100_0000_0003_0522));
    }

    #[test]
    fn items_equipped_in_the_game_are_kept() {
        let ours = Slot {
            id: 0x0100_0000_002c_0007,
            item: 7,
        };
        let (place, present) = ((2, 15), HashSet::from([ours.id]));
        let mut kept = Kept::new();
        let mut keep = |now, before, present: &HashSet<u64>, settled| {
            let id = keep(&mut kept, place, now, before, present, settled);
            (id, kept.len())
        };
        let on = Some(ours.id);
        assert_eq!(keep(REAL_AK, Some(REAL_AK), &present, true), (None, 0));
        assert_eq!(keep(ours, Some(REAL_AK), &present, true), (on, 1));
        assert_eq!(keep(ours, Some(ours), &present, true), (on, 1));
        // Not in the inventory yet, as after a restart.
        let none = HashSet::new();
        assert_eq!(keep(REAL_AK, None, &none, false), (None, 1));
        assert_eq!(keep(REAL_AK, Some(REAL_AK), &present, false), (on, 1));
        // The game loaded the real loadout late; later the player took the item off.
        assert_eq!(keep(REAL_AK, Some(ours), &present, false), (on, 1));
        assert_eq!(keep(REAL_AK, Some(ours), &present, true), (None, 0));
    }

    #[test]
    fn the_players_own_item_is_remembered() {
        let ours = Slot {
            id: 0x0100_0000_002c_0007,
            item: 7,
        };
        assert_eq!(own(ours, Some(&(REAL_AK, ours))), REAL_AK);
        assert_eq!(own(REAL_AK, Some(&(ours, ours))), REAL_AK);
        assert_eq!(own(ours, None), Slot::described(7, 0));
        assert_eq!(own(ours, Some(&(REAL_AK, REAL_AK))), REAL_AK);
        // A rented skin of the player's own is described too.
        let rented = Slot::described(36, 125);
        assert_eq!(own(rented, None), rented);
        assert_eq!(Slot::read(&REAL_AK.bytes()), REAL_AK);
    }
}
