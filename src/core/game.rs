//! Finding the player and their weapons in the running game.
use anyhow::{Context, Result};

use crate::{
    offsets::Offsets,
    process::{CLIENT, Process},
};

/// Where the entity list keeps its table of chunks.
#[cfg(target_os = "linux")]
const CHUNKS: u64 = 0;
#[cfg(windows)]
const CHUNKS: u64 = 0x10;

/// Same lookup as the game's own code: chunks of 512 entries of 0x70 bytes, each entry
/// holding the entity pointer at +0 and its full handle at +0x10.
pub fn entity(game: &Process, list: u64, handle: u32) -> Result<u64> {
    let index = u64::from(handle & 0x7fff);
    let chunk = game.u64(list + CHUNKS + 8 * (index >> 9))?;
    let entry = chunk + 0x70 * (index & 0x1ff);
    let stored = game.u32(entry + 0x10)?;
    anyhow::ensure!(
        stored == handle,
        "handle {handle:#x} is stale, slot holds {stored:#x}"
    );
    game.u64(entry)
}

fn hex(text: &str) -> Result<u64> {
    u64::from_str_radix(text.trim_start_matches("0x"), 16)
        .with_context(|| format!("bad hex {text}"))
}

/// `peek <length> <module or hex address> <offset>...`: follows a pointer at every offset
/// but the last, then prints memory. Read-only.
pub fn peek(game: &Process, args: &[String]) -> Result<()> {
    let [length, base, path @ ..] = args else {
        anyhow::bail!("usage: skinchanger-core peek <length> <module or address> <offset>...");
    };
    let mut address = if base.ends_with(".so") || base.ends_with(".dll") {
        game.module(base)?.base
    } else {
        hex(base)?
    };
    for (i, offset) in path.iter().enumerate() {
        if i > 0 {
            address = game.u64(address)?;
        }
        address = address.wrapping_add(hex(offset)?);
    }
    for at in (0..hex(length)?).step_by(8) {
        println!(
            "{:#x} +{at:#05x}  {:#018x}",
            address + at,
            game.u64(address + at)?
        );
    }
    Ok(())
}

/// The local player's pawn while alive, and the entity list it lives in.
pub fn player(game: &Process, offsets: &Offsets) -> Result<(u64, u64)> {
    let client = game.module(CLIENT)?.base;
    let list = game.u64(client + offsets.global(CLIENT, "dwEntityList")?)?;
    let controller = game.u64(client + offsets.global(CLIENT, "dwLocalPlayerController")?)?;
    anyhow::ensure!(controller != 0, "not in a match");
    let alive = game.u16(controller + offsets.field("CCSPlayerController", "m_bPawnIsAlive")?)?;
    anyhow::ensure!(alive & 0xff == 1, "not alive");
    let handle = game.u32(controller + offsets.field("CCSPlayerController", "m_hPlayerPawn")?)?;
    Ok((list, entity(game, list, handle)?))
}

/// Handles and addresses of the player's weapons.
pub fn weapons(game: &Process, offsets: &Offsets) -> Result<Vec<(u32, u64)>> {
    let (list, pawn) = player(game, offsets)?;
    let services = game.u64(pawn + offsets.field("C_BasePlayerPawn", "m_pWeaponServices")?)?;
    let owned = services + offsets.field("CPlayer_WeaponServices", "m_hMyWeapons")?;
    let count = game.u32(owned)?;
    anyhow::ensure!(count < 64, "implausible weapon count {count}");
    let handles = game.u64(owned + 8)?;
    (0..u64::from(count))
        .map(|i| {
            let handle = game.u32(handles + 4 * i)?;
            Ok((handle, entity(game, list, handle)?))
        })
        .collect()
}

/// The first-person model of a weapon: a child of the arms that is owned by the weapon.
pub fn hud_weapon(game: &Process, offsets: &Offsets, weapon: u32) -> Result<Option<u64>> {
    let (list, pawn) = player(game, offsets)?;
    let arms = game.u32(pawn + offsets.field("C_CSPlayerPawn", "m_hHudModelArms")?)?;
    let node = offsets.field("C_BaseEntity", "m_pGameSceneNode")?;
    let arms = game.u64(entity(game, list, arms)? + node)?;
    let mut child = game.u64(arms + offsets.field("CGameSceneNode", "m_pChild")?)?;
    for _ in 0..64 {
        if child == 0 {
            break;
        }
        let model = game.u64(child + offsets.field("CGameSceneNode", "m_pOwner")?)?;
        if game.u32(model + offsets.field("C_BaseEntity", "m_hOwnerEntity")?)? == weapon {
            return Ok(Some(model));
        }
        child = game.u64(child + offsets.field("CGameSceneNode", "m_pNextSibling")?)?;
    }
    Ok(None)
}

/// Where an entity keeps the name of its model.
pub fn model(game: &Process, offsets: &Offsets, entity: u64) -> Result<String> {
    let node = game.u64(entity + offsets.field("C_BaseEntity", "m_pGameSceneNode")?)?;
    let name = game.u64(
        node + offsets.field("CSkeletonInstance", "m_modelState")?
            + offsets.field("CModelState", "m_ModelName")?,
    )?;
    let mut text = Vec::new();
    while text.len() < 256 {
        let part = game.u64(name + text.len() as u64)?.to_le_bytes();
        let end = part.iter().position(|b| *b == 0);
        text.extend(&part[..end.unwrap_or(8)]);
        if end.is_some() {
            break;
        }
    }
    Ok(String::from_utf8(text)?)
}

/// Where the player's music kit number is stored.
pub fn music_kit(game: &Process, offsets: &Offsets) -> Result<u64> {
    let client = game.module(CLIENT)?.base;
    let controller = game.u64(client + offsets.global(CLIENT, "dwLocalPlayerController")?)?;
    let services =
        game.u64(controller + offsets.field("CCSPlayerController", "m_pInventoryServices")?)?;
    anyhow::ensure!(services != 0, "no inventory yet");
    Ok(services + offsets.field("CCSPlayerController_InventoryServices", "m_unMusicID")?)
}

/// The first-person arms, which wear the player's model too.
pub fn arms(game: &Process, offsets: &Offsets, list: u64, pawn: u64) -> Result<u64> {
    let handle = game.u32(pawn + offsets.field("C_CSPlayerPawn", "m_hHudModelArms")?)?;
    entity(game, list, handle)
}

/// True while the game has a glove model for this player.
pub fn has_gloves(game: &Process, list: u64, pawn: u64) -> bool {
    // Not in the dump; a wrong value only means the gloves are put on again every second.
    #[cfg(target_os = "linux")]
    const GLOVE_MODEL: u64 = 0x1580;
    #[cfg(windows)]
    const GLOVE_MODEL: u64 = 0x15f8;
    game.u32(pawn + GLOVE_MODEL)
        .is_ok_and(|handle| entity(game, list, handle).is_ok_and(|gloves| gloves != 0))
}

/// The item number of the weapon in the player's hands.
pub fn held(game: &Process, offsets: &Offsets) -> Result<u16> {
    let (list, pawn) = player(game, offsets)?;
    let services = game.u64(pawn + offsets.field("C_BasePlayerPawn", "m_pWeaponServices")?)?;
    let active =
        game.u32(services + offsets.field("CPlayer_WeaponServices", "m_hActiveWeapon")?)?;
    game.u16(entity(game, list, active)? + item_definition(offsets)?)
}

pub fn item_definition(offsets: &Offsets) -> Result<u64> {
    Ok(offsets.field("C_EconEntity", "m_AttributeManager")?
        + offsets.field("C_AttributeContainer", "m_Item")?
        + offsets.field("C_EconItemView", "m_iItemDefinitionIndex")?)
}
