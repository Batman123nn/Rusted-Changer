//! The part that touches the game. It needs a capability that lets it read other programs'
//! memory, so it stays small: no network, no pictures, no window.
//!
//! Reads `Choices` as JSON lines from stdin and stops when stdin closes.
//! Prints `status <text>`, `held <item>` and `equipped <list>` lines.
#[path = "../choice.rs"]
mod choice;
mod game;
mod inventory;
mod loadout;
mod offsets;
mod process;
mod remote;
mod skin;

use std::{
    collections::{HashMap, HashSet},
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use choice::{Added, Choices, MUSIC_KIT, NEW, Skin};
use offsets::Offsets;
use process::{CLIENT, Process};

static CHOICES: Mutex<Option<Choices>> = Mutex::new(None);
static MENU_CLOSED: AtomicBool = AtomicBool::new(false);

fn stopping() -> bool {
    MENU_CLOSED.load(SeqCst) || remote::stop_requested()
}

/// Prints each kind of line only when it changes. A closed pipe is noticed through stdin.
#[derive(Default)]
struct Report(HashMap<&'static str, String>);

impl Report {
    fn send(&mut self, kind: &'static str, text: String) {
        if self.0.get(kind) != Some(&text) {
            let _ = writeln!(std::io::stdout(), "{kind} {}", text.replace('\n', " "));
            self.0.insert(kind, text);
        }
    }
}

/// Runs the cs2-dumper that sits beside the tool, refreshing the `offsets` folder.
fn dump_offsets(dir: &Path) -> Result<()> {
    let output = Command::new(dir.join("cs2-dumper"))
        .args([
            "--file-types",
            "json",
            "--output",
            "offsets",
            "--no-log-file",
        ])
        .current_dir(dir) // it reads config.json from the current folder
        .stdin(Stdio::null())
        .output()
        .context("cannot run cs2-dumper; build with the build script")?;
    ensure!(output.status.success(), "waiting for CS2 to finish loading");
    Ok(())
}

/// Uses equipped items of ours in the match too, before a skin chosen for the match itself.
fn use_equipped(choices: &mut Choices, equipped: &[(usize, u64)], team: usize) {
    for &(_, id) in equipped.iter().filter(|(side, _)| *side == team) {
        let same = |added: &&Added| inventory::fake_id(added) == Some(id);
        let Some(&added) = choices.inventory.iter().find(same) else {
            continue;
        };
        let skin = Skin {
            wear: added.wear,
            seed: added.seed,
            ..Skin::new(added.paint, added.old_model)
        };
        if let Some(model) = choices.agent_models.get(&added.item) {
            choices.agents[usize::from(team == 3)] = Some(model.clone());
        } else if skin::is_knife(added.item) {
            choices.knife = Some((added.item, skin));
        } else if skin::is_gloves(added.item) {
            choices.gloves = Some((added.item, skin));
        } else {
            choices.weapons.insert(added.item, skin);
        }
    }
}

/// The number of the music kit among the equipped items of ours.
fn equipped_kit(equipped: &[(usize, u64)]) -> Option<u16> {
    (equipped.iter())
        .find(|(_, id)| *id as u16 == MUSIC_KIT)
        .map(|(_, id)| (id >> 16) as u16)
}

/// Uses the saved offsets if they fit the running game; `fresh` reads them again anyway.
fn prepare(dir: &Path, report: &mut Report, fresh: bool) -> Result<(Process, Offsets)> {
    let game = Process::attach()?;
    game.require_insecure()?;
    game.module(CLIENT).context("CS2 is starting")?;
    let saved = || {
        let offsets = Offsets::load(&dir.join("offsets"))?;
        offsets.require_current(&game)?;
        anyhow::Ok(offsets)
    };
    if !fresh && let Ok(offsets) = saved() {
        return Ok((game, offsets));
    }
    report.send("status", "Reading fresh offsets".into());
    dump_offsets(dir)?;
    let offsets = saved()?;
    Ok((game, offsets))
}

/// Applies the choices until the game closes or we are told to stop.
fn run(game: &Process, offsets: &Offsets, report: &mut Report) -> Result<()> {
    let functions = skin::Functions::find(game)?;
    let writer = game.writer(offsets)?;
    let definition = game::item_definition(offsets)?;
    let worn = offsets.field("C_CSPlayerPawn", "m_EconGloves")?
        + offsets.field("C_EconItemView", "m_iItemDefinitionIndex")?;
    let loadout = loadout::Loadout::find(game)
        .inspect_err(|e| eprintln!("menu music and loadout screen stay yours: {e:#}"))
        .ok();
    let mut loadout_done = HashMap::new();
    let mut equipped = Vec::new();
    let mut kept: Option<loadout::Kept> = None;
    let mut items_since: Option<Instant> = None;
    let mut sent: Option<Instant> = None;
    let mut inventory = loadout.as_ref().and_then(|loadout| {
        inventory::Inventory::find(game, loadout)
            .inspect_err(|e| eprintln!("cannot add items to the inventory: {e:#}"))
            .ok()
    });
    let mut problem = if inventory.is_some() {
        ""
    } else {
        " (no inventory, see the terminal)"
    };
    let mut items = HashSet::new();
    let mut items_done: Option<(Vec<Added>, Instant)> = None;
    let mut weapons_done = HashMap::new();
    let mut knife_done = None;
    let mut gloves_done = None;
    let team = offsets.field("C_BaseEntity", "m_iTeamNum")?;
    // The agent we put on, the model that was there before, and when we last tried.
    let mut agent_done: Option<(String, String)> = None;
    let mut agent_tried: Option<Instant> = None;
    // Where the music kit was changed, and the player's own kit.
    let mut music_done: Option<(u64, u16)> = None;
    let mut gloves_tried: Option<Instant> = None;
    while !stopping() && game.is_running() {
        std::thread::sleep(Duration::from_millis(50));
        let Some(mut choices) = CHOICES.lock().unwrap().clone() else {
            continue;
        };
        let kept = kept.get_or_insert_with(|| {
            let saved = choices.equipped.iter();
            saved.map(|&(team, slot, id)| ((team, slot), id)).collect()
        });
        if !items.is_empty() {
            items_since.get_or_insert_with(Instant::now);
        }
        // Valve's answer to an equip change also puts the plain gun back in its slot.
        let settled = items_since.is_some_and(|t| t.elapsed() > Duration::from_secs(10))
            && [sent, inventory.as_ref().and_then(|found| found.replaced)]
                .into_iter()
                .flatten()
                .all(|t| t.elapsed() > Duration::from_secs(10));
        let has = |kit: u16| {
            let mut list = choices.inventory.iter();
            list.any(|added| (added.item, added.paint) == (MUSIC_KIT, kit.into()))
        };
        if let Some(kit) = choices.music.filter(|kit| !has(*kit)) {
            choices.inventory.push(Added {
                item: MUSIC_KIT,
                paint: kit.into(),
                rarity: 3,
                old_model: false,
                wear: NEW,
                seed: 0,
                loadout: [false; 2],
            });
        }
        if let Some(loadout) = &loadout
            && let Some(now) = loadout.apply(
                game,
                &writer,
                &choices,
                &items,
                &mut loadout_done,
                kept,
                settled,
            )?
        {
            equipped = now;
            let list: Vec<_> = kept.iter().map(|(at, id)| (at.0, at.1, *id)).collect();
            report.send("equipped", serde_json::to_string(&list)?);
        }
        // Looks again every second: Steam may load the inventory again, without our items.
        let same = |(done, at): &(Vec<Added>, Instant)| {
            *done == choices.inventory && at.elapsed() < Duration::from_secs(1)
        };
        if let Some(found) = &mut inventory
            && !items_done.as_ref().is_some_and(same)
        {
            let frame = functions.frame_stage_notify;
            let synced = found.sync(game, &writer, frame, &choices);
            match synced.and_then(|now| Ok((now, found.send_real(game, &writer, frame)?))) {
                Ok((present, now_sent)) => {
                    items = present;
                    if now_sent {
                        sent = Some(Instant::now());
                    }
                }
                // Still loading, which can take longer than we wait. Tried again in a second.
                Err(e) if e.is::<remote::Busy>() => {}
                Err(e) => {
                    // Do not keep calling into a game that fails; skins still work.
                    eprintln!("stopped changing the inventory: {e:#}");
                    items.clear();
                    inventory = None;
                    problem = " (inventory failed, see the terminal)";
                }
            }
            items_done = Some((choices.inventory.clone(), Instant::now()));
        }
        let Ok((list, pawn)) = game::player(game, offsets) else {
            report.send(
                "status",
                format!("Ready, waiting for you to spawn{problem}"),
            );
            continue;
        };
        report.send("status", format!("Ready{problem}"));
        if let Ok(item) = game::held(game, offsets) {
            report.send("held", item.to_string());
        }

        if let Ok(place) = game::music_kit(game, offsets)
            && let Ok(now) = game.u16(place)
        {
            let own = music_done.filter(|done| done.0 == place).map(|done| done.1);
            match (equipped_kit(&equipped).or(choices.music), own) {
                (Some(kit), _) if kit != now => {
                    writer.write(place, &kit.to_le_bytes())?;
                    music_done = Some((place, own.unwrap_or(now)));
                }
                (None, Some(own)) => {
                    writer.write(place, &own.to_le_bytes())?;
                    music_done = None;
                }
                _ => {}
            }
        }

        // Terrorists are team 2. At most one try per second, in case the game disagrees.
        let side = usize::from(game.u16(pawn + team).is_ok_and(|t| t & 0xff == 3));
        // The remembered ones count before the inventory has loaded, or a skin chosen for the match
        // would show up first. What the slots really hold comes last and wins.
        let remembered = kept.iter().map(|(&(team, _), &id)| (team, id));
        let worn_items: Vec<_> = remembered.chain(equipped.iter().copied()).collect();
        use_equipped(&mut choices, &worn_items, side + 2);
        let waited = agent_tried.is_none_or(|t| t.elapsed() > Duration::from_secs(1));
        if let Ok(now) = game::model(game, offsets, pawn)
            && waited
        {
            let ours = agent_done.as_ref().is_some_and(|(model, _)| *model == now);
            let wanted = match (&choices.agents[side], &agent_done) {
                (Some(model), _) => Some(model.clone()),
                (None, Some((_, before))) if ours => Some(before.clone()),
                _ => None,
            };
            if let Some(wanted) = wanted {
                let arms = game::arms(game, offsets, list, pawn).ok().filter(|&arms| {
                    game::model(game, offsets, arms).is_ok_and(|model| model != wanted)
                });
                let target = if now == wanted { arms } else { Some(pawn) };
                if let Some(target) = target {
                    let before = match agent_done.take() {
                        Some((_, before)) if ours => before,
                        _ => now,
                    };
                    skin::apply_agent(game, &writer, &functions, target, &wanted)?;
                    agent_tried = Some(Instant::now());
                    agent_done = Some((wanted, before));
                    gloves_done = None; // they are part of the model
                }
            }
        }

        // A respawn brings a new pawn or puts the player's own gloves back. The game may also
        // drop the glove model, for example while a new agent is loading.
        let waited = gloves_tried.is_none_or(|t| t.elapsed() > Duration::from_secs(1));
        if let Some((item, skin)) = choices.gloves
            && (gloves_done != Some((pawn, item, skin))
                || game.u16(pawn + worn).is_ok_and(|id| id != item)
                || (waited && !game::has_gloves(game, list, pawn)))
        {
            let arms = game::arms(game, offsets, list, pawn).ok();
            skin::apply_gloves(game, &writer, offsets, &functions, pawn, arms, item, &skin)?;
            gloves_tried = Some(Instant::now());
            gloves_done = Some((pawn, item, skin));
        }
        // The lists change while we read them; a failed read just means trying again.
        for (handle, weapon) in game::weapons(game, offsets).unwrap_or_default() {
            let Ok(id) = game.u16(weapon + definition) else {
                continue;
            };
            let hud = game::hud_weapon(game, offsets, handle).ok().flatten();
            let is_knife = skin::is_knife(id);
            let skin = if is_knife {
                let Some((item, skin)) = choices.knife else {
                    knife_done = None; // choosing it again paints it again
                    continue;
                };
                if id != item || knife_done != Some((handle, item, skin)) {
                    skin::apply_knife(
                        game,
                        &writer,
                        offsets,
                        &functions,
                        weapon,
                        hud,
                        (item, skin),
                    )?;
                    knife_done = Some((handle, item, skin));
                    // The first-person knife is replaced; the next pass finds the new one.
                    continue;
                }
                skin
            } else {
                let Some(skin) = choices.weapons.get(&id) else {
                    weapons_done.remove(&handle);
                    continue;
                };
                if weapons_done.get(&handle) != Some(skin) {
                    skin::apply(game, &writer, offsets, &functions, weapon, hud, skin)?;
                    weapons_done.insert(handle, *skin);
                }
                *skin
            };
            // The first-person model may be created later, with the default model choice.
            for model in [Some(weapon), hud].into_iter().flatten() {
                let mask = skin::mesh_mask(&skin, is_knife);
                let _ = skin::set_model(game, &writer, offsets, model, mask);
            }
        }
    }
    // Leave the player's real loadout behind.
    if let Some(loadout) = &loadout
        && game.is_running()
    {
        let nothing = Choices::default();
        loadout.apply(
            game,
            &writer,
            &nothing,
            &HashSet::new(),
            &mut loadout_done,
            &mut loadout::Kept::new(),
            true,
        )?;
        if let Some(inventory) = &mut inventory {
            inventory.sync(game, &writer, functions.frame_stage_notify, &nothing)?;
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("the tool has no folder")?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "peek") {
        let game = Process::attach()?;
        game.require_insecure()?;
        return game::peek(&game, &args[1..]);
    }
    // Before the thread below starts, so that it inherits the setting.
    remote::block_signals();
    std::thread::spawn(|| {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            match serde_json::from_str::<Choices>(&line) {
                Ok(choices) => {
                    skin::CLICKS.fetch_add(1, SeqCst);
                    *CHOICES.lock().unwrap() = Some(choices);
                }
                Err(e) => eprintln!("ignored a bad line: {e}"),
            }
        }
        MENU_CLOSED.store(true, SeqCst);
    });

    let mut report = Report::default();
    let mut failures = 0;
    while !stopping() {
        match prepare(dir, &mut report, failures > 0) {
            Err(e) => report.send("status", format!("{e:#}")),
            Ok((game, offsets)) => {
                let result = run(&game, &offsets, &mut report);
                if let Err(e) = result
                    && !e.is::<remote::Busy>()
                    && game.is_running()
                {
                    eprintln!("{e:#}");
                    report.send("status", format!("{e:#}"));
                    failures += 1;
                    // Do not keep calling into a game that keeps failing.
                    ensure!(failures < 3, "stopped after repeated errors: {e:#}");
                } else {
                    failures = 0;
                }
            }
        }
        for _ in 0..30 {
            if !stopping() {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equipped_items_are_used_on_their_side_only() {
        let skin = |paint| Skin::new(paint, true);
        let added = |item, paint| Added {
            item,
            paint,
            rarity: 6,
            old_model: true,
            wear: NEW,
            seed: 0,
            loadout: [false; 2],
        };
        let mut choices = Choices {
            inventory: vec![added(7, 142), added(507, 417), added(1, 5)],
            weapons: [(1, skin(37)), (9, skin(344))].into(),
            knife: Some((500, skin(38))),
            ..Default::default()
        };
        let id = |added: &Added| inventory::fake_id(added).unwrap();
        let equipped: Vec<_> = (choices.inventory.iter().zip([2, 3, 2]))
            .map(|(added, team)| (team, id(added)))
            .collect();
        use_equipped(&mut choices, &equipped, 2);
        let weapons = [(1, skin(5)), (7, skin(142)), (9, skin(344))];
        assert_eq!(choices.weapons, weapons.into());
        assert_eq!(choices.knife, Some((500, skin(38))));
        use_equipped(&mut choices, &equipped, 3);
        assert_eq!(choices.knife, Some((507, skin(417))));
        // The last one wins.
        choices.inventory.push(added(515, 421));
        let two = [(3, id(&added(507, 417))), (3, id(&added(515, 421)))];
        use_equipped(&mut choices, &two, 3);
        assert_eq!(choices.knife, Some((515, skin(421))));
        let agent = added(5601, 0);
        choices.inventory.push(agent);
        choices.agent_models.insert(5601, "model".into());
        use_equipped(&mut choices, &[(3, id(&agent))], 3);
        assert_eq!(choices.agents, [None, Some("model".into())]);
        assert!(!choices.weapons.contains_key(&5601));
        assert_eq!(equipped_kit(&equipped), None);
        let kit = id(&added(MUSIC_KIT, 39));
        assert_eq!(equipped_kit(&[(2, equipped[0].1), (0, kit)]), Some(39));
    }
}
