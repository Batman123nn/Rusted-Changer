use std::{
    ffi::CStr,
    sync::atomic::{AtomicU32, Ordering::SeqCst},
};

use anyhow::{Context, Result, ensure};

use crate::{
    choice::{LAST_SEED, Skin},
    offsets::Offsets,
    process::{CLIENT, Process, Writer},
    remote::MainThread,
};

#[cfg(target_os = "linux")]
const FRAME_STAGE_NOTIFY: &str =
    "55 48 89 E5 41 56 41 55 41 54 49 89 FC 53 89 F3 48 83 EC 10 48 8B BF ? ? ? ?";
#[cfg(windows)]
const FRAME_STAGE_NOTIFY: &str =
    "48 89 5C 24 18 48 89 6C 24 20 57 48 83 EC 40 48 8B F9 33 ED 48 8B 89 ? ? ? ? 8B DA";
// Inside the game's own refresh loop: `clear(weapon + parts, 1); build(weapon, force);`
#[cfg(target_os = "linux")]
const REFRESH_ONE: &str = "48 8D BB ? ? ? ? BE 01 00 00 00 E8 ? ? ? ? 44 89 EE 48 89 DF E8 ? ? ? ?";
#[cfg(windows)]
const REFRESH_ONE: &str = "48 8D 8B ? ? ? ? B2 01 E8 ? ? ? ? 33 D2 48 8B CB E8";
// `CAttributeList::SetOrAddAttributeValueByName(list, name, value)`.
#[cfg(target_os = "linux")]
const SET_ATTRIBUTE: &str = "55 48 89 E5 41 57 41 56 41 55 41 54 49 89 F4 53 48 89 FB 48 83 EC 48 F3 0F 11 45 BC E8 ? ? ? ? 4C 89 E6 48 8B 78 08 E8";
#[cfg(windows)]
const SET_ATTRIBUTE: &str = "48 89 5C 24 08 48 89 74 24 10 55 57 41 55 41 56 41 57 48 8B EC 48 81 EC 80 00 00 00 48 8B 1D ? ? ? ? 4C 8D 35 ? ? ? ? 45 33 FF 0F 29 74 24 70 48 8D 35 ? ? ? ? 0F 28 F2";

// `ChangeSubclass(entity, name)`: new data and model. Works on client-only entities.
#[cfg(target_os = "linux")]
const CHANGE_SUBCLASS: &str = "55 48 89 E5 41 57 49 89 F7 41 56 41 55 41 54 53 48 89 FB 48 81 EC A8 00 00 00 E8 ? ? ? ? 84 C0 0F 84 ? ? ? ? 48 8D 05 ? ? ? ? 48 89 DF 4C 8B 20 48 8B 03 FF 90";
#[cfg(windows)]
const CHANGE_SUBCLASS: &str = "48 89 5C 24 18 57 48 83 EC 20 48 8B DA 48 8B F9 E8 ? ? ? ? 84 C0 0F 84 ? ? ? ? 48 8B 07 48 8B CF";
// `SetModel(entity, name)`, which finds the model itself.
#[cfg(target_os = "linux")]
const SET_MODEL: &str = "55 48 89 E5 53 48 89 FB 48 83 EC 08 48 8D 05 ? ? ? ? 48 8B 38 48 8B 07 FF 50 68 48 89 DF 48 8B 5D F8 C9 48 89 C6 E9";
#[cfg(windows)]
const SET_MODEL: &str = "40 53 48 83 EC 20 48 8B D9 4C 8B C2 48 8B 0D ? ? ? ? 48 8D 54 24 40 48 8B 01 FF 50 ? 48 8B 54 24 40 48 8B CB E8";
// `ShowDefaultGloves(entity, show)`: the bare or standard hands that are part of the model.
#[cfg(target_os = "linux")]
const DEFAULT_GLOVES: &str = "48 85 FF 0F 84 ? ? ? ? 55 48 89 E5 41 55 41 54 41 89 F4 53 48 89 FB 48 83 EC 18 8B 35 ? ? ? ? E8 ? ? ? ? 83 F8 FF 74 ? 45 84 E4 0F 85";
#[cfg(windows)]
const DEFAULT_GLOVES: &str = "48 85 C9 0F 84 ? ? ? ? 48 89 5C 24 08 48 89 7C 24 10 55 48 8B EC 48 83 EC 30 0F B6 DA 48 8B F9 8B 15 ? ? ? ? E8 ? ? ? ? 83 F8 FF";
// `ForgetDescription(item)`: frees the item's stored name; the game makes a new one when needed.
#[cfg(target_os = "linux")]
const FORGET_NAME: &str = "55 48 89 E5 41 56 41 55 41 54 53 4C 8B A7 ? ? ? ? 4D 85 E4 0F 84 ? ? ? ? 48 8D 05 ? ? ? ? 49 89 FD 41 C7 44 24 40 00 00 00 00";
/// Windows has no `ForgetDescription`: where the item keeps its description, which the game
/// makes again while there is none. Not in the dump.
#[cfg(windows)]
const DESCRIPTION: u64 = 0x200;
// In the weapon list's update: `if (!rebuild) ...`, a flag for building the whole list again.
#[cfg(target_os = "linux")]
const REBUILD_HUD: &str =
    "0F 82 ? ? ? ? 80 3D ? ? ? ? 00 49 89 FF F3 0F 58 05 ? ? ? ? F3 0F 11 87 ? ? ? ? 0F 85";
#[cfg(windows)]
const REBUILD_HUD: &str = "0F 82 ? ? ? ? 80 3D ? ? ? ? 00 F3 0F 58 05 ? ? ? ? F3 0F 11 41 ? 74";
/// Where `REFRESH_ONE` has its call to `clear` and its call to `build`.
#[cfg(target_os = "linux")]
const REFRESH_CALLS: (u64, u64) = (12, 23);
#[cfg(windows)]
const REFRESH_CALLS: (u64, u64) = (9, 19);
/// Where `CHANGE_SUBCLASS` holds the vtable offset of the "subclass changed" handler.
const HANDLER_OFFSET: u64 = 0xb0;
/// The `FrameStageNotify` stage at which the game is stopped.
pub const STAGE: u32 = 6;

pub struct Functions {
    pub frame_stage_notify: u64,
    clear: u64,
    build: u64,
    set_attribute: u64,
    change_subclass: u64,
    set_model: u64,
    default_gloves: u64,
    parts: u64,
    /// Skins work without it, so a game update that moves it only costs the names.
    names: Option<Names>,
}

/// The names and icons in the weapon list on the screen.
struct Names {
    #[cfg(target_os = "linux")]
    forget: u64,
    rebuild: u64,
}

impl Names {
    fn find(game: &Process) -> Result<Self> {
        // `cmp byte [rip + distance], 0` is 7 bytes long.
        let compare = game.find_code(CLIENT, REBUILD_HUD)? + 6;
        let distance = game.u32(compare + 2)? as i32;
        Ok(Self {
            #[cfg(target_os = "linux")]
            forget: game.find_code(CLIENT, FORGET_NAME)?,
            rebuild: (compare + 7).wrapping_add_signed(distance.into()),
        })
    }
}

/// The game names a weapon when the player gets it, before we paint it. Makes it look again.
fn refresh_name(
    game: &Process,
    thread: &mut MainThread,
    writer: &Writer,
    functions: &Functions,
    item: u64,
) -> Result<()> {
    let Some(names) = &functions.names else {
        return Ok(());
    };
    #[cfg(target_os = "linux")]
    {
        let _ = game;
        thread.call(names.forget, [item], 0.0, |a, b| writer.write(a, b))?;
    }
    #[cfg(windows)]
    {
        let description = game.u64(item + DESCRIPTION)?;
        if description != 0 {
            // Its own destructor, `(this, 1)` also frees it. It begins by emptying +0x40.
            let destroy = game.u64(game.u64(description)?)?;
            let code: [u8; 32] = game.bytes(destroy)?;
            anyhow::ensure!(
                code.windows(3).any(|at| at == [0x89, 0x71, 0x40]),
                "the item description is not where it was"
            );
            writer.write(item + DESCRIPTION, &0u64.to_le_bytes())?;
            thread.call(destroy, [description, 1], 0.0, |a, b| writer.write(a, b))?;
        }
    }
    writer.write(names.rebuild, &[1])
}

impl Functions {
    pub fn find(game: &Process) -> Result<Self> {
        let refresh = game.find_code(CLIENT, REFRESH_ONE)?;
        // A call's target is relative to the end of its 5 bytes.
        let target = |call: u64| -> Result<u64> {
            Ok((call + 5).wrapping_add_signed((game.u32(call + 1)? as i32).into()))
        };
        Ok(Self {
            frame_stage_notify: game.find_code(CLIENT, FRAME_STAGE_NOTIFY)?,
            parts: game.u32(refresh + 3)?.into(),
            clear: target(refresh + REFRESH_CALLS.0)?,
            build: target(refresh + REFRESH_CALLS.1)?,
            set_attribute: game.find_code(CLIENT, SET_ATTRIBUTE)?,
            change_subclass: game.find_code(CLIENT, CHANGE_SUBCLASS)?,
            set_model: game.find_code(CLIENT, SET_MODEL)?,
            default_gloves: game.find_code(CLIENT, DEFAULT_GLOVES)?,
            names: Names::find(game)
                .inspect_err(|e| eprintln!("weapon names on the screen stay: {e:#}"))
                .ok(),
        })
    }
}

/// Which half of a weapon's meshes is drawn. Knives normally have every bit set.
pub fn mesh_mask(skin: &Skin, knife: bool) -> u64 {
    match (skin.old_model, knife) {
        (true, _) => 2,
        (false, true) => u64::MAX,
        (false, false) => 1,
    }
}

/// Picks the old or new weapon model.
pub fn set_model(
    game: &Process,
    writer: &Writer,
    offsets: &Offsets,
    entity: u64,
    new: u64,
) -> Result<()> {
    // Not in the dump; checked against live weapons.
    const DIRTY_MODEL: u64 = 0xd8;
    const DIRTY_MASK: u64 = 0x10;
    let state = game.u64(entity + offsets.field("C_BaseEntity", "m_pGameSceneNode")?)?
        + offsets.field("CSkeletonInstance", "m_modelState")?;
    let mask = state + offsets.field("CModelState", "m_MeshGroupMask")?;
    let old = game.u64(mask)?;
    if old == new {
        return Ok(());
    }
    let bytes = new.to_le_bytes();
    let dirty = game.u64(state + DIRTY_MODEL)?;
    // Only touch it if it holds what we expect, since the offset is not from the dump.
    if dirty != 0 && game.u64(dirty + DIRTY_MASK)? == old {
        writer.write(dirty + DIRTY_MASK, &bytes)?;
    }
    writer.write(mask, &bytes)
}

/// How often the player changed a choice.
pub static CLICKS: AtomicU32 = AtomicU32::new(0);

/// The game seems to reuse a finished paint with the same values, even one that came out
/// unpainted. A slightly different wear after every click, too little to see, makes it paint again.
fn wear(wanted: f32, clicks: u32) -> f32 {
    let step = (clicks % 40) as f32 * 0.0001;
    let wanted = wanted.clamp(0.0, 1.0);
    if wanted > 0.5 {
        wanted - step
    } else {
        wanted + step
    }
}

/// Adds the paint to an item's attribute list through the game's own function.
fn set_paint(
    thread: &mut MainThread,
    writer: &Writer,
    functions: &Functions,
    list: u64,
    skin: &Skin,
) -> Result<()> {
    let name = thread.scratch()?;
    let wear = wear(skin.wear, CLICKS.load(SeqCst));
    for (attribute, value) in [
        (c"set item texture prefab", skin.paint as f32),
        (c"set item texture seed", skin.seed.min(LAST_SEED).into()),
        (c"set item texture wear", wear),
    ] {
        writer.write(name, attribute.to_bytes_with_nul())?;
        thread.call(functions.set_attribute, [list, name], value, |a, b| {
            writer.write(a, b)
        })?;
    }
    Ok(())
}

/// True for a player model from the game's own files. The name comes from a downloaded list.
pub fn is_agent(model: &str) -> bool {
    model.len() < 200
        && model.starts_with("agents/models/")
        && model.ends_with(".vmdl")
        && !model.contains("..")
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
}

/// Gives a player, or their first-person arms, another model.
pub fn apply_agent(
    game: &Process,
    writer: &Writer,
    functions: &Functions,
    entity: u64,
    model: &str,
) -> Result<()> {
    ensure!(is_agent(model), "refused the model {model}");
    let mut name = model.as_bytes().to_vec();
    name.push(0);
    let mut thread = MainThread::stop_at(game.pid, functions.frame_stage_notify, STAGE)?;
    let scratch = thread.scratch()?;
    writer.write(scratch, &name)?;
    thread.call(functions.set_model, [entity, scratch], 0.0, |a, b| {
        writer.write(a, b)
    })
}

/// The class name of a knife, whose hash is its subclass.
pub fn knife_name(item: u16) -> Option<&'static CStr> {
    Some(match item {
        500 => c"weapon_bayonet",
        503 => c"weapon_knife_css",
        505 => c"weapon_knife_flip",
        506 => c"weapon_knife_gut",
        507 => c"weapon_knife_karambit",
        508 => c"weapon_knife_m9_bayonet",
        509 => c"weapon_knife_tactical",
        512 => c"weapon_knife_falchion",
        514 => c"weapon_knife_survival_bowie",
        515 => c"weapon_knife_butterfly",
        516 => c"weapon_knife_push",
        517 => c"weapon_knife_cord",
        518 => c"weapon_knife_canis",
        519 => c"weapon_knife_ursus",
        520 => c"weapon_knife_gypsy_jackknife",
        521 => c"weapon_knife_outdoor",
        522 => c"weapon_knife_stiletto",
        523 => c"weapon_knife_widowmaker",
        525 => c"weapon_knife_skeleton",
        526 => c"weapon_knife_kukri",
        _ => return None,
    })
}

/// True for the default knives (42 CT, 59 T) and every special one.
pub fn is_knife(item: u16) -> bool {
    matches!(item, 42 | 59) || knife_name(item).is_some()
}

pub fn is_gloves(item: u16) -> bool {
    matches!(item, 4725 | 5027..=5035)
}

/// The game copies paint to the first-person model only if the weapon has newer paint, so going
/// back to an earlier or no paint would keep the wrong one. An empty model is always filled again.
fn clear_first_person(
    thread: &mut MainThread,
    writer: &Writer,
    functions: &Functions,
    model: Option<u64>,
) -> Result<()> {
    let Some(model) = model else { return Ok(()) };
    thread.call(
        functions.clear,
        [model + functions.parts, 1],
        0.0,
        |a, b| writer.write(a, b),
    )
}

/// Turns the player's knife into another one with a paint.
pub fn apply_knife(
    game: &Process,
    writer: &Writer,
    offsets: &Offsets,
    functions: &Functions,
    knife: u64,
    first_person: Option<u64>,
    (item, skin): (u16, Skin),
) -> Result<()> {
    // How the game marks an entity that the server does not control.
    const CLIENT_ONLY: u32 = 0x800;
    const NOT_CLIENT_ONLY: u32 = 0x40;
    const UNUSUAL: u32 = 3;
    let name = knife_name(item).context("not a knife")?;
    let view = knife
        + offsets.field("C_EconEntity", "m_AttributeManager")?
        + offsets.field("C_AttributeContainer", "m_Item")?;
    let definition = view + offsets.field("C_EconItemView", "m_iItemDefinitionIndex")?;
    let quality = view + offsets.field("C_EconItemView", "m_iEntityQuality")?;
    let list = view + offsets.field("C_EconItemView", "m_AttributeList")?;
    let subclass = knife + offsets.field("C_BaseEntity", "m_nSubclassID")?;
    let identity = game.u64(knife + offsets.field("CEntityInstance", "m_pEntity")?)?;
    let flags = identity + offsets.field("CEntityIdentity", "m_flags")?;
    let handler = u64::from(game.u32(functions.change_subclass + HANDLER_OFFSET)?);
    let handler = game.u64(game.u64(knife)? + handler)?;

    let mut thread = MainThread::stop_at(game.pid, functions.frame_stage_notify, STAGE)?;
    let write = |at: u64, bytes: &[u8]| writer.write(at, bytes);
    let scratch = thread.scratch()?;
    let old_flags = game.u32(flags)?;
    let old_subclass = game.u32(subclass)?;
    let old_item = game.u16(definition)?;
    clear_first_person(&mut thread, writer, functions, first_person)?;
    writer.write(scratch, name.to_bytes_with_nul())?;
    let client_only = (old_flags | CLIENT_ONLY) & !NOT_CLIENT_ONLY;
    writer.write(flags, &client_only.to_le_bytes())?;
    // The handler sets the new model on its first run. On the second it sees that the
    // first-person knife still has the old model and removes it, so the game makes a new one.
    let changed = thread
        .call(functions.change_subclass, [knife, scratch], 0.0, write)
        .and_then(|()| thread.call(handler, [knife, 1], 0.0, write));
    // Restore even after a failure, or the game would keep treating the knife as its own.
    writer.write(flags, &old_flags.to_le_bytes())?;
    changed?;
    ensure!(
        old_item == item || game.u32(subclass)? != old_subclass,
        "the game refused the knife"
    );

    writer.write(definition, &item.to_le_bytes())?;
    set_model(game, writer, offsets, knife, mesh_mask(&skin, true))?;
    writer.write(quality, &UNUSUAL.to_le_bytes())?;
    set_paint(&mut thread, writer, functions, list, &skin)?;
    thread.call(functions.clear, [knife + functions.parts, 1], 0.0, write)?;
    thread.call(functions.build, [knife, 0], 0.0, write)?;
    refresh_name(game, &mut thread, writer, functions, view)
}

/// The game skips setting a body group to the choice it already holds, even after a new model
/// (a team switch) shows its default hands again; forgetting the choice makes hiding them work.
#[cfg(windows)]
fn forget_hands_choice(
    game: &Process,
    writer: &Writer,
    offsets: &Offsets,
    entity: u64,
) -> Result<()> {
    let choices = entity + offsets.field("C_BaseModelEntity", "m_bodyGroupChoices")?;
    let count = game.u32(choices + 0xc)? & 0x7fff_ffff;
    let list = game.u64(choices + 0x10)?;
    // Entries of 32 bytes: the group's name at +0x10, its choice at +0x18.
    for entry in (0..u64::from(count.min(64))).map(|i| list + 32 * i) {
        if game.bytes::<22>(game.u64(entry + 0x10)?)? == *b"first_or_third_person\0" {
            writer.write(entry + 0x18, &(-1i32).to_le_bytes())?;
        }
    }
    Ok(())
}

/// Swaps the player's gloves. The game replaces the model itself once the flag is set, but
/// removes it again while a model shows its default gloves, as for a player who owns none.
#[allow(clippy::too_many_arguments)]
pub fn apply_gloves(
    game: &Process,
    writer: &Writer,
    offsets: &Offsets,
    functions: &Functions,
    pawn: u64,
    arms: Option<u64>,
    item: u16,
    skin: &Skin,
) -> Result<()> {
    let gloves = pawn + offsets.field("C_CSPlayerPawn", "m_EconGloves")?;
    let view = |field| Ok::<_, anyhow::Error>(gloves + offsets.field("C_EconItemView", field)?);
    let definition = view("m_iItemDefinitionIndex")?;
    let initialized = view("m_bInitialized")?;
    let list = view("m_AttributeList")?;
    let refresh = pawn + offsets.field("C_CSPlayerPawn", "m_bNeedToReApplyGloves")?;

    let mut thread = MainThread::stop_at(game.pid, functions.frame_stage_notify, STAGE)?;
    set_paint(&mut thread, writer, functions, list, skin)?;
    writer.write(definition, &item.to_le_bytes())?;
    writer.write(initialized, &[1])?;
    #[cfg(windows)]
    for entity in [Some(pawn), arms].into_iter().flatten() {
        forget_hands_choice(game, writer, offsets, entity)?;
    }
    for entity in [Some(pawn), arms].into_iter().flatten() {
        thread.call(functions.default_gloves, [entity, 0], 0.0, |a, b| {
            writer.write(a, b)
        })?;
    }
    writer.write(refresh, &[1])
}

/// Gives one weapon a paint and rebuilds its look. The game adds the attributes itself and keeps
/// them: it reads them every frame to choose between the old and new model.
pub fn apply(
    game: &Process,
    writer: &Writer,
    offsets: &Offsets,
    functions: &Functions,
    weapon: u64,
    first_person: Option<u64>,
    skin: &Skin,
) -> Result<()> {
    let view = weapon
        + offsets.field("C_EconEntity", "m_AttributeManager")?
        + offsets.field("C_AttributeContainer", "m_Item")?;
    let list = view + offsets.field("C_EconItemView", "m_AttributeList")?;
    let mut thread = MainThread::stop_at(game.pid, functions.frame_stage_notify, STAGE)?;
    let write = |at: u64, bytes: &[u8]| writer.write(at, bytes);
    set_paint(&mut thread, writer, functions, list, skin)?;
    for model in [Some(weapon), first_person].into_iter().flatten() {
        set_model(game, writer, offsets, model, mesh_mask(skin, false))?;
    }
    clear_first_person(&mut thread, writer, functions, first_person)?;
    thread.call(functions.clear, [weapon + functions.parts, 1], 0.0, write)?;
    thread.call(functions.build, [weapon, 0], 0.0, write)?;
    refresh_name(game, &mut thread, writer, functions, view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_skins_use_the_old_model() {
        let skin = |old_model| Skin::new(44, old_model);
        assert_eq!(mesh_mask(&skin(true), true), 2);
        assert_eq!(mesh_mask(&skin(true), false), 2);
        assert_eq!(mesh_mask(&skin(false), true), u64::MAX);
        assert_eq!(mesh_mask(&skin(false), false), 1);
    }

    #[test]
    fn every_click_changes_the_wear_a_little() {
        for wanted in [0.0, 0.01, 0.5, 1.0] {
            assert_ne!(wear(wanted, 1), wear(wanted, 2));
            for clicks in 0..100 {
                let wear = wear(wanted, clicks);
                assert!((wear - wanted).abs() < 0.0041 && (0.0..=1.0).contains(&wear));
            }
        }
    }

    #[test]
    fn only_agent_models_are_accepted() {
        assert!(is_agent("agents/models/ctm_st6/ctm_st6_variantj.vmdl"));
        assert!(!is_agent("agents/models/../x.vmdl"));
        assert!(!is_agent("models/props/x.vmdl"));
        assert!(!is_agent("agents/models/x\0.vmdl"));
    }

    #[test]
    fn knives_are_told_from_weapons() {
        assert_eq!(knife_name(522), Some(c"weapon_knife_stiletto"));
        assert!(is_knife(42) && is_knife(59) && knife_name(42).is_none());
        assert!(!is_knife(7));
    }
}
