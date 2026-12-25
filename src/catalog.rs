//! Every skin there is, from the same public list the C++ version used, and its pictures.
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::choice::Skin;

const LISTS: &str = "https://raw.githubusercontent.com/ByMykel/CSGO-API/main/public/api/en";
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Weapons,
    Knives,
    Gloves,
    Agents,
    Music,
}

#[derive(Debug)]
pub struct Entry {
    /// For a music kit, the paint is the number of the kit; for an agent, the number of the item.
    pub skin: Skin,
    /// The lowest and highest wear this skin exists in.
    pub wear: (f32, f32),
    /// Only for agents.
    pub model: Option<String>,
    pub name: String,
    pub color: u32,
    pub picture: Picture,
}

#[derive(Clone, Debug)]
pub struct Picture {
    pub id: String,
    pub url: String,
}

/// One weapon, knife or glove model with all its skins, or one side with its agents,
/// rarest first. The item of a side is its team number.
#[derive(Debug)]
pub struct Kind {
    pub item: u16,
    pub name: String,
    pub category: String,
    pub tab: Tab,
    pub entries: Vec<Entry>,
}

pub fn cache_dir() -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache")))
        .context("HOME is not set")?;
    #[cfg(windows)]
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?);
    Ok(base.join("SkinChanger"))
}

/// Replaces the file in one step, so a crash cannot leave half of it.
pub fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::create_dir_all(path.parent().context("no folder")?)?;
    let temporary = path.with_extension("tmp");
    fs::File::create(&temporary)?.write_all(bytes)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

fn download(url: &str, limit: u64) -> Result<Vec<u8>> {
    ensure!(url.starts_with("https://"), "refused address {url}");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    Ok(agent
        .get(url)
        .call()?
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()?)
}

pub fn load() -> Result<Vec<Kind>> {
    let mut kinds = load_list("skins.json", parse)?;
    kinds.extend(load_list("agents.json", parse_agents)?);
    kinds.extend(load_list("music_kits.json", parse_music)?);
    Ok(kinds)
}

fn load_list(file: &str, parse: fn(&[u8]) -> Result<Vec<Kind>>) -> Result<Vec<Kind>> {
    let path = cache_dir()?.join(file);
    let fresh = fs::metadata(&path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age < MAX_AGE));
    if !fresh {
        // Parse before saving, so a broken download never replaces a good list.
        match download(&format!("{LISTS}/{file}"), 64 << 20)
            .and_then(|bytes| Ok((parse(&bytes)?, bytes)))
        {
            Ok((kinds, bytes)) => {
                write_file(&path, &bytes)?;
                return Ok(kinds);
            }
            Err(e) if path.exists() => eprintln!("using the saved {file}: {e:#}"),
            Err(e) => return Err(e.context(format!("cannot download {file}"))),
        }
    }
    parse(&fs::read(&path)?)
}

pub fn picture_path(id: &str) -> Result<PathBuf> {
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "refused picture name {id}"
    );
    Ok(cache_dir()?.join("images").join(format!("{id}.png")))
}

/// Downloads a picture unless it is already there.
pub fn fetch_picture(picture: &Picture) -> Result<()> {
    let path = picture_path(&picture.id)?;
    if !path.exists() {
        write_file(&path, &download(&picture.url, 8 << 20)?)?;
    }
    Ok(())
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn color(value: &Value) -> u32 {
    let color = value["rarity"]["color"].as_str().unwrap_or_default();
    u32::from_str_radix(color.trim_start_matches('#'), 16).unwrap_or(0x969696)
}

fn wear(value: &Value) -> (f32, f32) {
    let read = |name: &str| value[name].as_f64().map(|wear| wear.clamp(0., 1.) as f32);
    match (read("min_float"), read("max_float")) {
        (Some(low), Some(high)) if low < high => (low, high),
        _ => (0., 1.),
    }
}

fn picture(value: &Value) -> Picture {
    Picture {
        id: text(&value["id"]),
        url: text(&value["image"]),
    }
}

fn parse_music(bytes: &[u8]) -> Result<Vec<Kind>> {
    let list: Vec<Value> = serde_json::from_slice(bytes)?;
    // Most kits are listed twice, the second time with StatTrak. They sound the same.
    let mut kits: BTreeMap<u16, Entry> = BTreeMap::new();
    for value in &list {
        let Some(kit) = value["def_index"].as_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let name = text(&value["name"]);
        let name = name.rsplit(" | ").next().unwrap_or_default().to_owned();
        kits.entry(kit).or_insert_with(|| Entry {
            skin: Skin::new(kit.into(), false),
            wear: wear(value),
            model: None,
            name,
            color: color(value),
            picture: picture(value),
        });
    }
    ensure!(!kits.is_empty(), "the music kit list is empty");
    let mut entries: Vec<Entry> = kits.into_values().collect();
    entries.sort_by_cached_key(|e| e.name.to_lowercase());
    Ok(vec![Kind {
        item: 0,
        name: "Music Kits".into(),
        category: "Music Kits".into(),
        tab: Tab::Music,
        entries,
    }])
}

fn parse_agents(bytes: &[u8]) -> Result<Vec<Kind>> {
    let list: Vec<Value> = serde_json::from_slice(bytes)?;
    let mut kinds = Vec::new();
    for (item, team, name) in [
        (2, "terrorists", "Terrorists"),
        (3, "counter-terrorists", "Counter-Terrorists"),
    ] {
        let mut entries: Vec<Entry> = list
            .iter()
            .filter(|value| value["team"]["id"] == team)
            .filter_map(|value| {
                Some(Entry {
                    skin: Skin::new(
                        value["def_index"].as_str()?.parse::<u16>().ok()?.into(),
                        false,
                    ),
                    wear: (0., 1.),
                    model: Some(value["model_player"].as_str()?.to_owned()),
                    name: text(&value["name"]),
                    color: color(value),
                    picture: picture(value),
                })
            })
            .collect();
        ensure!(!entries.is_empty(), "the agent list is empty");
        entries.sort_by_cached_key(|e| (std::cmp::Reverse(rank(e.color)), e.name.to_lowercase()));
        kinds.push(Kind {
            item,
            name: name.into(),
            category: "Agents".into(),
            tab: Tab::Agents,
            entries,
        });
    }
    Ok(kinds)
}

fn parse(bytes: &[u8]) -> Result<Vec<Kind>> {
    let list: Vec<Value> = serde_json::from_slice(bytes)?;
    let mut kinds: BTreeMap<u16, Kind> = BTreeMap::new();
    for value in &list {
        let Some(item) = value["weapon"]["weapon_id"]
            .as_u64()
            .and_then(|id| u16::try_from(id).ok())
        else {
            continue;
        };
        let category = text(&value["category"]["name"]);
        let (tab, order) = match category.as_str() {
            "Knives" => (Tab::Knives, 0),
            "Gloves" => (Tab::Gloves, 0),
            _ => (Tab::Weapons, 1),
        };
        // A knife without a paint is the plain one. Anything else without one is unusable.
        let paint = match value["paint_index"].as_str().map(str::parse) {
            Some(Ok(paint)) => paint,
            None if order == 0 => 0,
            _ => continue,
        };
        let full = text(&value["name"]);
        let mut name = full
            .split_once(" | ")
            .map_or("Vanilla", |(_, name)| name)
            .to_owned();
        if let Some(phase) = value["phase"].as_str()
            && !name.ends_with(phase)
        {
            name = format!("{name} {phase}");
        }
        kinds
            .entry(item)
            .or_insert_with(|| Kind {
                item,
                name: text(&value["weapon"]["name"]),
                category,
                tab,
                entries: Vec::new(),
            })
            .entries
            .push(Entry {
                skin: Skin::new(paint, value["legacy_model"].as_bool().unwrap_or(false)),
                wear: wear(value),
                model: None,
                name,
                color: color(value),
                picture: picture(value),
            });
    }
    ensure!(!kinds.is_empty(), "the skin list is empty");
    let mut kinds: Vec<Kind> = kinds.into_values().collect();
    for kind in &mut kinds {
        // Some finishes exist twice: remade for CS2, and the original.
        let remade: HashSet<String> = (kind.entries.iter())
            .filter(|e| !e.skin.old_model)
            .map(|e| e.name.clone())
            .collect();
        for entry in &mut kind.entries {
            if entry.skin.old_model && remade.contains(&entry.name) {
                entry.name.push_str(" (old)");
            }
        }
        kind.entries
            .sort_by_cached_key(|e| (std::cmp::Reverse(rank(e.color)), e.name.to_lowercase()));
    }
    let place = |kind: &Kind| {
        ["Pistols", "SMGs", "Rifles", "Heavy"]
            .iter()
            .position(|c| *c == kind.category)
            .unwrap_or(9)
    };
    kinds.sort_by(|a, b| (place(a), &a.name).cmp(&(place(b), &b.name)));
    Ok(kinds)
}

/// 0 for the most common skins to 6 for contraband.
pub fn rank(color: u32) -> usize {
    [
        0xb0c3d9, 0x5e98d9, 0x4b69ff, 0x8847ff, 0xd32ce6, 0xeb4b4b, 0xe4ae39,
    ]
    .iter()
    .position(|c| *c == color)
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_is_grouped_named_and_sorted() {
        let list = br##"[
            {"id":"a","name":"AK-47 | Blue","weapon":{"weapon_id":7,"name":"AK-47"},
             "category":{"name":"Rifles"},"paint_index":"14","rarity":{"color":"#4b69ff"},
             "min_float":0.06,"max_float":0.8,"legacy_model":true,"image":"https://x/a"},
            {"id":"b","name":"AK-47 | Red","weapon":{"weapon_id":7,"name":"AK-47"},
             "category":{"name":"Rifles"},"paint_index":"15","rarity":{"color":"#eb4b4b"}},
            {"id":"c","name":"X Stiletto Knife | Doppler","phase":"Ruby",
             "weapon":{"weapon_id":522,"name":"Stiletto Knife"},"category":{"name":"Knives"},
             "paint_index":"415","rarity":{"color":"#eb4b4b"}},
            {"id":"e","name":"X Stiletto Knife | Doppler Ruby","legacy_model":true,
             "weapon":{"weapon_id":522,"name":"Stiletto Knife"},"category":{"name":"Knives"},
             "paint_index":"9","rarity":{"color":"#eb4b4b"}},
            {"id":"d","name":"X Stiletto Knife","weapon":{"weapon_id":522,"name":"Stiletto Knife"},
             "category":{"name":"Knives"},"paint_index":null,"rarity":{"color":"#eb4b4b"}}
        ]"##;
        let kinds = parse(list).unwrap();
        assert_eq!(kinds.len(), 2);
        let ak = &kinds[0];
        assert_eq!((ak.item, ak.tab), (7, Tab::Weapons));
        assert_eq!(ak.entries[0].name, "Red");
        assert!(ak.entries[1].skin.old_model);
        assert_eq!(ak.entries[1].wear, (0.06, 0.8));
        assert_eq!(ak.entries[0].wear, (0., 1.));
        let names: Vec<_> = kinds[1].entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Doppler Ruby", "Doppler Ruby (old)", "Vanilla"]);
        assert_eq!(kinds[1].entries[2].skin.paint, 0);
        assert!(parse(b"[]").is_err());
    }

    #[test]
    fn agents_are_split_by_side() {
        let list = br##"[
            {"id":"agent-1","name":"A | X","team":{"id":"terrorists"},"rarity":{"color":"#d32ce6"},
             "def_index":"4613",
             "model_player":"agents/models/a.vmdl"},
            {"id":"agent-2","name":"B | Y","team":{"id":"counter-terrorists"},"def_index":"5601",
             "rarity":{"color":"#eb4b4b"},"model_player":"agents/models/b.vmdl"}
        ]"##;
        let kinds = parse_agents(list).unwrap();
        assert_eq!((kinds[0].item, kinds[1].item), (2, 3));
        assert_eq!(
            kinds[1].entries[0].model.as_deref(),
            Some("agents/models/b.vmdl")
        );
        assert_eq!(kinds[1].entries[0].skin.paint, 5601);
        assert!(parse_agents(b"[]").is_err());
    }

    #[test]
    fn music_kits_are_listed_once() {
        let list = br##"[
            {"id":"music_kit-3","def_index":"3","name":"Music Kit | Someone, Song"},
            {"id":"music_kit-3_st","def_index":"3","name":"StatTrak Music Kit | Someone, Song"},
            {"id":"music_kit-1","def_index":"1","name":"Valve, Counter-Strike 2"}
        ]"##;
        let kits = &parse_music(list).unwrap()[0].entries;
        let found: Vec<_> = kits
            .iter()
            .map(|k| (k.skin.paint, k.name.as_str()))
            .collect();
        assert_eq!(
            found,
            [(3, "Someone, Song"), (1, "Valve, Counter-Strike 2")]
        );
        assert!(parse_music(b"[]").is_err());
    }

    #[test]
    fn picture_names_cannot_leave_the_folder() {
        assert!(picture_path("skin-e757_a").is_ok());
        assert!(picture_path("../../x").is_err());
        assert!(picture_path("").is_err());
    }
}
