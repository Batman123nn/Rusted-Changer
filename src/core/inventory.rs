//! Items that exist only in this computer's copy of the inventory.
//!
//! The game's own handlers for "Steam added an item" and "Steam removed an item" are called with
//! messages written here. Nothing is sent. The items are gone when the game closes.
//!
//! Equipping one in the game's own menu would send its made-up ID to Valve. So before the first
//! item is added, the function that sends equip changes is made to return at once. It stays that
//! way until the game closes, also if this tool is killed. `Inventory::send_real` sends the equip
//! changes instead, after taking our items out of the list.
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};

use crate::{
    choice::{Added, Choices, MUSIC_KIT},
    loadout::{DESCRIBED, INVENTORY, Loadout},
    process::{CLIENT, Process, Writer},
    remote::{MainThread, SCRATCH},
    skin::{STAGE, is_gloves, is_knife},
};

/// `Create(cache, notifier, type, data, size)`.
#[cfg(target_os = "linux")]
const CREATE: &str = "55 48 89 E5 41 56 45 89 C6 41 55 49 89 CD 41 54 49 89 F4 89 D6 53 48 89 FB 48 83 EC 20 E8 ? ? ? ? 48 8D 4D DF";
#[cfg(windows)]
const CREATE: &str = "48 89 5C 24 10 48 89 7C 24 18 4C 89 64 24 20 55 41 56 41 57 48 8B EC 48 81 EC 80 00 00 00 4C 8B FA 49 8B D9 41 8B D0 4C 8B F1";
/// `Destroy(items, owner, owner type, notifier, data, size)`; on Windows
/// `Destroy(cache, notifier, type, data, size)`.
#[cfg(target_os = "linux")]
const DESTROY: &str = "55 48 89 E5 41 57 49 89 F7 4C 89 C6 41 56 49 89 D6 44 89 CA 41 55 41 54 4C 8D 65 80 53 48 89 FB";
#[cfg(windows)]
const DESTROY: &str = "48 89 5C 24 08 48 89 6C 24 10 48 89 74 24 18 57 48 81 EC 90 00 00 00 48 8B EA 49 8B F9 41 8B D0 48 8B D9";
/// Calls the function that returns the connection to Steam's item server.
#[cfg(target_os = "linux")]
const GET_CLIENT: &str = "41 BC 01 00 00 00 E8 ? ? ? ? 48 8B B5 ? ? ? ? 48 89 C7 E8 ? ? ? ? E8";
#[cfg(windows)]
const GET_CLIENT: &str = "E8 ? ? ? ? 45 33 C0 48 8B CE 48 8B D8 48 8D 50 38";
/// `SendEquipChanges(manager, shuffle)`, message 2531 or 2532. The first 4 bytes are replaced.
#[cfg(target_os = "linux")]
const SENDER: &str = "? ? ? ? 48 89 E5 41 57 81 C6 E3 09 00 00";
#[cfg(windows)]
const SENDER: &str = "? ? ? ? 48 81 EC A0 00 00 00 48 89 68 08 48 89 78 18 4C 89 60 F0 4C 89 70 E8 4C 8B F1 41 0F B6 D0 48 8D 48 B8 81 C2 E3 09 00 00";
/// Where `GET_CLIENT` has the getter's address.
#[cfg(target_os = "linux")]
const GET_CLIENT_CALL: u64 = 7;
#[cfg(windows)]
const GET_CLIENT_CALL: u64 = 1;
/// `push rbp; movzx esi, dl`
#[cfg(target_os = "linux")]
const SENDS: [u8; 4] = [0x55, 0x0f, 0xb6, 0xf2];
/// `mov rax, rsp; push rbx`
#[cfg(windows)]
const SENDS: [u8; 4] = [0x48, 0x8b, 0xc4, 0x53];
/// `xor eax, eax; ret; nop`
const BLOCKED: [u8; 4] = [0x31, 0xc0, 0xc3, 0x90];
/// Where the sender's own code names the list of changes in the inventory manager.
#[cfg(target_os = "linux")]
const NAMES_COUNT: u64 = 0x9d;
#[cfg(target_os = "linux")]
const NAMES_LIST: u64 = 0xa8;
#[cfg(target_os = "linux")]
const COUNT: u64 = 0x130;
#[cfg(target_os = "linux")]
const LIST: u64 = 0x138;
#[cfg(windows)]
const NAMES_COUNT: u64 = 0xb7;
#[cfg(windows)]
const NAMES_LIST: u64 = 0xae;
#[cfg(windows)]
const COUNT: u64 = 0x120;
#[cfg(windows)]
const LIST: u64 = 0x128;
/// Side, slot, old ID, new ID, sequence number.
const CHANGE: usize = 32;
const NEW_ID: usize = 16;
const SEQUENCE: usize = 24;

// Not in the dump; `Cache::read` checks that they fit together.
#[cfg(target_os = "linux")]
const NOTIFIER: u64 = 0xa0;
#[cfg(target_os = "linux")]
const LISTENERS: u64 = 0x3e8;
// On Windows the item server client itself is the notifier.
#[cfg(windows)]
const NOTIFIER: u64 = 0;
#[cfg(windows)]
const LISTENERS: u64 = 0x378;
const OWNER: u64 = 0x10;
const CACHE: u64 = 0x68;
const CACHE_TYPES: u64 = 0x10;
const CACHE_OWNER: u64 = 0x28;
const TYPE_ITEMS: u64 = 0x8;
const TYPE_NUMBER: u64 = 0x78;
const ITEM_ID: u64 = 0x10;
const ITEM_TYPE: u32 = 1;

/// Marks our items. Real IDs are far smaller, and the game's special ones start with 0xf.
const FAKE: u64 = 0x01 << 56;

pub fn is_fake(id: u64) -> bool {
    id >> 56 == 0x01
}

pub fn fake_id(added: &Added) -> Option<u64> {
    let paint = u16::try_from(added.paint).ok()?;
    Some(FAKE | u64::from(paint) << 16 | u64::from(added.item))
}

fn number(message: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        message.push(value as u8 | 0x80);
        value >>= 7;
    }
    message.push(value as u8);
}

fn field(message: &mut Vec<u8>, field: u64, value: u64) {
    number(message, field << 3);
    number(message, value);
}

/// A `CSOEconItem` in the protobuf format.
fn message(added: &Added, id: u64, account: u32, position: u64) -> Vec<u8> {
    let quality = if is_knife(added.item) || is_gloves(added.item) {
        3 // the star
    } else {
        4
    };
    let mut item = Vec::new();
    for (name, value) in [
        (1, id),
        (2, account.into()),
        // A normal place. 0 would make the game announce a new item.
        (3, position),
        (4, added.item.into()),
        (5, 1), // quantity
        (6, 1), // level
        (7, quality),
        (9, 8), // origin: found in a crate
        (19, added.rarity.into()),
    ] {
        field(&mut item, name, value);
    }
    // Which music, or paint, seed and wear. A knife without a paint has none.
    let attributes = if added.item == MUSIC_KIT {
        vec![(166, added.paint.to_le_bytes())]
    } else if added.paint != 0 {
        [
            (6, added.paint as f32),
            (7, added.seed.into()),
            (8, added.wear),
        ]
        .map(|(attribute, value)| (attribute, value.to_le_bytes()))
        .into()
    } else {
        vec![]
    };
    for (attribute, value) in attributes {
        let mut inner = Vec::new();
        field(&mut inner, 1, attribute);
        number(&mut inner, 3 << 3 | 2);
        number(&mut inner, 4);
        inner.extend(value);
        number(&mut item, 12 << 3 | 2);
        number(&mut item, inner.len() as u64);
        item.extend(inner);
    }
    item
}

/// Whether the sender, which starts with `code`, is switched off. Refuses unknown code.
fn is_blocked(code: [u8; 4]) -> Result<bool> {
    ensure!(
        code == SENDS || code == BLOCKED,
        "the code that sends equip changes is different"
    );
    Ok(code == BLOCKED)
}

/// The changes that may be sent. A gun of ours becomes the plain gun, which every player has:
/// the match server only gives out the kind of gun that Valve has saved. Our other items go.
fn real_changes(changes: &[[u8; CHANGE]]) -> Vec<[u8; CHANGE]> {
    let id = |change: &[u8; CHANGE], at: usize| {
        u64::from_le_bytes(change[at..at + 8].try_into().unwrap())
    };
    (changes.iter().copied())
        .filter_map(|mut change| {
            let new = id(&change, NEW_ID);
            if is_fake(new) {
                let item = new as u16;
                let plain = DESCRIBED | u64::from(item);
                // Knives, gloves, agents and music kits have far higher numbers.
                let is_gun = item < 100 && !is_knife(item);
                if !is_gun || id(&change, 8) == plain {
                    return None;
                }
                change[NEW_ID..NEW_ID + 8].copy_from_slice(&plain.to_le_bytes());
            }
            Some(change)
        })
        .collect()
}

fn sequence(change: &[u8; CHANGE]) -> u32 {
    u32::from_le_bytes(change[SEQUENCE..SEQUENCE + 4].try_into().unwrap())
}

/// The game's list of the player's items.
struct Cache {
    address: u64,
    items: u64,
    owner: u64,
    #[cfg_attr(windows, allow(dead_code))]
    owner_type: u64,
    notifier: u64,
}

pub struct Inventory {
    create: u64,
    destroy: u64,
    client: u64,
    inventory: u64,
    sender: u64,
    manager: u64,
    /// The newest equip change, when it was first seen, and the newest one already handled.
    newest: (u32, Instant),
    handled: u32,
    /// IDs the game did not take; asking again would only pause it again.
    refused: HashSet<u64>,
    /// The wear and pattern each item was made with. They are not part of its ID.
    looks: HashMap<u64, (f32, u16)>,
    /// When an item was last replaced, which may take it out of its slot for a moment.
    pub replaced: Option<Instant>,
}

impl Inventory {
    pub fn find(game: &Process, loadout: &Loadout) -> Result<Self> {
        let relative = |at: u64| -> Result<u64> {
            Ok((at + 4).wrapping_add_signed((game.u32(at)? as i32).into()))
        };
        // `mov rax, [client]; ret`
        let getter = relative(game.find_code(CLIENT, GET_CLIENT)? + GET_CLIENT_CALL)?;
        ensure!(
            game.u64(getter)? & 0xff00_0000_00ff_ffff == 0xc300_0000_0005_8b48,
            "the item server code changed"
        );
        let sender = game.find_code(CLIENT, SENDER)?;
        ensure!(
            u64::from(game.u32(sender + NAMES_COUNT)?) == COUNT
                && u64::from(game.u32(sender + NAMES_LIST)?) == LIST,
            "the list of equip changes moved"
        );
        Ok(Self {
            create: game.find_code(CLIENT, CREATE)?,
            destroy: game.find_code(CLIENT, DESTROY)?,
            client: relative(getter + 3)?,
            inventory: loadout.manager + INVENTORY,
            sender,
            manager: loadout.manager,
            newest: (0, Instant::now()),
            handled: 0,
            refused: HashSet::new(),
            looks: HashMap::new(),
            replaced: None,
        })
    }

    /// Fails while the inventory has not loaded.
    fn cache(&self, game: &Process) -> Result<Cache> {
        let inventory = game.u64(self.inventory)?;
        ensure!(inventory != 0, "no inventory yet");
        let address = game.u64(inventory + CACHE)?;
        ensure!(address != 0, "no items yet");
        let owner = game.u64(inventory + OWNER)?;
        ensure!(
            game.u64(address + CACHE_OWNER)? == owner,
            "the items belong to someone else"
        );
        let notifier = game.u64(self.client)? + NOTIFIER;
        let count = game.u32(notifier + LISTENERS)?.min(64);
        let list = game.u64(notifier + LISTENERS + 8)?;
        ensure!(
            (0..count).any(|i| game
                .u64(list + u64::from(i) * 8)
                .is_ok_and(|l| l == inventory)),
            "the inventory does not listen for new items"
        );
        let types = game.u32(address + CACHE_TYPES)?.min(64);
        let list = game.u64(address + CACHE_TYPES + 8)?;
        let items = (0..types)
            .filter_map(|i| game.u64(list + u64::from(i) * 8).ok())
            .find(|items| game.u32(items + TYPE_NUMBER).is_ok_and(|n| n == ITEM_TYPE));
        let Some(items) = items else {
            anyhow::bail!("no items yet");
        };
        Ok(Cache {
            address,
            items,
            owner,
            owner_type: game.u64(address + CACHE_OWNER + 8)?,
            notifier,
        })
    }

    fn present(game: &Process, cache: &Cache) -> Result<HashSet<u64>> {
        let count = game.u32(cache.items + TYPE_ITEMS)?.min(10_000);
        let list = game.u64(cache.items + TYPE_ITEMS + 8)?;
        let mut present = HashSet::new();
        for i in 0..u64::from(count) {
            let id = game.u64(game.u64(list + i * 8)? + ITEM_ID)?;
            if is_fake(id) {
                present.insert(id);
            }
        }
        Ok(present)
    }

    fn changes(&self, game: &Process) -> Result<Vec<[u8; CHANGE]>> {
        let count = game.u32(self.manager + COUNT)?;
        ensure!(count <= 256, "implausible number of equip changes: {count}");
        let list = game.u64(self.manager + LIST)?;
        (0..u64::from(count))
            .map(|i| game.bytes(list + i * CHANGE as u64))
            .collect()
    }

    /// Sends the player's equip changes without our items, a few seconds after the last one.
    /// The game's own way of sending stays switched off throughout. True if something was sent.
    pub fn send_real(&mut self, game: &Process, writer: &Writer, frame: u64) -> Result<bool> {
        if !is_blocked(game.bytes(self.sender)?)? {
            return Ok(false);
        }
        // The game may change the list while we read it.
        let newest = (self.changes(game).ok())
            .and_then(|changes| changes.iter().map(sequence).max())
            .unwrap_or(0);
        if newest != self.newest.0 {
            self.newest = (newest, Instant::now());
        }
        if newest <= self.handled || self.newest.1.elapsed() < Duration::from_secs(5) {
            return Ok(false);
        }
        let mut thread = MainThread::stop_at(game.pid, frame, STAGE)?;
        let changes = self.changes(game)?;
        self.handled = changes.iter().map(sequence).max().unwrap_or(newest);
        let real = real_changes(&changes);
        let list = game.u64(self.manager + LIST)?;
        // Cannot be sent while it is being rewritten: the game is stopped.
        if real != changes {
            writer.write(list, real.as_flattened())?;
            writer.write(self.manager + COUNT, &(real.len() as u32).to_le_bytes())?;
        }
        ensure!(
            self.changes(game)? == real,
            "could not take our items out of the equip changes"
        );
        if real.is_empty() {
            return Ok(false);
        }
        // Behind the 4 replaced bytes: `push rbp; movzx esi, dl` on Linux, `mov rax, rsp;
        // push rbx` on Windows, where the shuffle flag is the third argument.
        #[cfg(target_os = "linux")]
        let arguments = [self.manager, 0];
        #[cfg(windows)]
        let arguments = [self.manager, 0, 0];
        thread.call_after_push(self.sender + 4, arguments, |at, bytes| {
            writer.write(at, bytes)
        })?;
        Ok(true)
    }

    /// Adds and removes items until the game has the chosen ones. Returns the ones it has.
    pub fn sync(
        &mut self,
        game: &Process,
        writer: &Writer,
        frame: u64,
        choices: &Choices,
    ) -> Result<HashSet<u64>> {
        let Ok(cache) = self.cache(game) else {
            return Ok(HashSet::new());
        };
        // The game may change the list while we read it.
        let Ok(present) = Self::present(game, &cache) else {
            return Ok(HashSet::new());
        };
        let wanted: Vec<(u64, &Added)> = (choices.inventory.iter())
            .filter_map(|added| Some((fake_id(added)?, added)))
            .collect();
        let look = |added: &Added| (added.wear, added.seed);
        let outdated = |id: &u64, added: &Added| {
            present.contains(id) && self.looks.get(id) != Some(&look(added))
        };
        let add: Vec<_> = (wanted.iter().enumerate())
            .filter(|(_, (id, added))| !present.contains(id) || outdated(id, added))
            .filter(|(_, (id, _))| !self.refused.contains(id))
            .collect();
        let extra: Vec<u64> = (present.iter().copied())
            .filter(|id| {
                !wanted
                    .iter()
                    .any(|(w, added)| w == id && !outdated(w, added))
            })
            .collect();
        let replaces = add.iter().any(|(_, (id, _))| present.contains(id));
        let must_block =
            (!wanted.is_empty() || !present.is_empty()) && !is_blocked(game.bytes(self.sender)?)?;
        if add.is_empty() && extra.is_empty() && !must_block {
            return Ok(present);
        }

        let write = |at: u64, bytes: &[u8]| writer.write(at, bytes);
        let mut thread = MainThread::stop_at(game.pid, frame, STAGE)?;
        if must_block {
            writer.write(self.sender, &BLOCKED)?;
            ensure!(
                is_blocked(game.bytes(self.sender)?)?,
                "could not stop the game from sending equip changes"
            );
        }
        // It may have been replaced before the game stopped.
        let cache = self.cache(game)?;
        let data = thread.scratch()?;
        // Old ones first, since a replacement has the same ID.
        for id in extra {
            let mut bytes = Vec::new();
            field(&mut bytes, 1, id);
            writer.write(data, &bytes)?;
            #[cfg(target_os = "linux")]
            let arguments = [
                cache.items,
                cache.owner,
                cache.owner_type,
                cache.notifier,
                data,
                bytes.len() as u64,
            ];
            // Windows destroys one level higher, with the same arguments as `create`.
            #[cfg(windows)]
            let arguments = [
                cache.address,
                cache.notifier,
                ITEM_TYPE.into(),
                data,
                bytes.len() as u64,
            ];
            thread.call(self.destroy, arguments, 0.0, write)?;
        }
        for &(place, &(id, added)) in &add {
            let bytes = message(added, id, cache.owner as u32, 2000 + place as u64);
            ensure!(bytes.len() as u64 <= SCRATCH, "the item is too big");
            writer.write(data, &bytes)?;
            let arguments = [
                cache.address,
                cache.notifier,
                ITEM_TYPE.into(),
                data,
                bytes.len() as u64,
            ];
            thread.call(self.create, arguments, 0.0, write)?;
        }
        let present = Self::present(game, &cache)?;
        drop(thread);
        if replaces {
            self.replaced = Some(Instant::now());
        }
        for (_, (id, added)) in add {
            if !present.contains(id) {
                eprintln!(
                    "the game refused item {} with paint {}",
                    added.item, added.paint
                );
                self.refused.insert(*id);
            } else {
                self.looks.insert(*id, look(added));
            }
        }
        Ok(present)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::choice::NEW;

    #[test]
    fn only_known_sender_code_is_accepted() {
        assert!(!is_blocked(SENDS).unwrap());
        assert!(is_blocked(BLOCKED).unwrap());
        assert!(is_blocked([0x31, 0xc0, 0xc3, 0xf2]).is_err());
    }

    #[test]
    fn our_items_are_never_sent() {
        let change = |old: u64, new: u64, sequence: u32| {
            let mut change = [0; CHANGE];
            change[0..4].copy_from_slice(&[3, 0, 2, 0]);
            change[8..16].copy_from_slice(&old.to_le_bytes());
            change[NEW_ID..24].copy_from_slice(&new.to_le_bytes());
            change[SEQUENCE..28].copy_from_slice(&sequence.to_le_bytes());
            change
        };
        let plain = |item: u64| DESCRIBED | item;
        let ours = |item: u64| FAKE | 1040 << 16 | item;
        let real = real_changes(&[
            change(plain(32), ours(61), 1), // a USP-S instead of a P2000
            change(plain(7), ours(7), 2),
            change(plain(42), ours(515), 3),
            change(plain(5028), ours(5030), 4),
            change(0, ours(1314), 5),
            change(0, FAKE | 5601, 5), // an agent
            change(ours(61), 0xc_a850_a177, 6),
        ]);
        let expected = [
            change(plain(32), plain(61), 1),
            change(ours(61), 0xc_a850_a177, 6),
        ];
        assert_eq!(real, expected);
        assert_eq!(sequence(&real[1]), 6);
    }

    #[test]
    fn an_item_becomes_the_right_message() {
        let mut added = Added {
            item: 7,
            paint: 44,
            rarity: 6,
            old_model: false,
            wear: NEW,
            seed: 0,
            loadout: [false; 2],
        };
        let id = fake_id(&added).unwrap();
        assert_eq!(id, 0x0100_0000_002c_0007);
        assert!(is_fake(id) && !is_fake(0xc_a850_a177) && !is_fake(0xf000_0000_0000_0007));
        let bytes = message(&added, id, 300, 2000);
        let start = [
            0x08, 0x87, 0x80, 0xb0, 0x81, 0x80, 0x80, 0x80, 0x80, 0x01, // ID
            0x10, 0xac, 0x02, 0x18, 0xd0, 0x0f, 0x20, 0x07, // account, position, kind
            0x28, 0x01, 0x30, 0x01, 0x38, 0x04, 0x48, 0x08, 0x98, 0x01, 0x06,
            // The paint, 44.0
            0x62, 0x08, 0x08, 0x06, 0x1a, 0x04, 0x00, 0x00, 0x30, 0x42,
        ];
        assert_eq!(bytes[..start.len()], start);
        assert_eq!(bytes.len(), start.len() + 20);
        (added.seed, added.wear) = (661, 0.5);
        let look = [
            0x62, 0x08, 0x08, 0x07, 0x1a, 0x04, 0x00, 0x40, 0x25, 0x44, // 661.0
            0x62, 0x08, 0x08, 0x08, 0x1a, 0x04, 0x00, 0x00, 0x00, 0x3f, // 0.5
        ];
        assert!(message(&added, id, 300, 2000).ends_with(&look));
        added.paint = 0;
        assert_eq!(message(&added, id, 300, 2000).len(), start.len() - 10);
        (added.item, added.paint) = (MUSIC_KIT, 108);
        let kit = [
            0x62, 0x09, 0x08, 0xa6, 0x01, 0x1a, 0x04, 0x6c, 0x00, 0x00, 0x00,
        ];
        assert!(message(&added, id, 300, 2000).ends_with(&kit));
    }
}
