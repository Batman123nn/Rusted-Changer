use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::process::{CLIENT, ENGINE, Process};

pub struct Offsets {
    info: Value,
    globals: Value,
    classes: Value,
}

fn check(dumped: u64, running: u64, dump: DateTime<Utc>, game: DateTime<Utc>) -> Result<()> {
    ensure!(
        dumped == running,
        "dump is for build {dumped}, the game reports {running}; run cs2-dumper again"
    );
    ensure!(
        dump > game,
        "dump ({dump}) is older than the installed game ({game}); run cs2-dumper again"
    );
    Ok(())
}

impl Offsets {
    pub fn load(dir: &Path) -> Result<Self> {
        let read = |name: &str| -> Result<Value> {
            let path = dir.join(name);
            let text =
                fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
            Ok(serde_json::from_slice(&text)?)
        };
        Ok(Self {
            info: read("info.json")?,
            globals: read("offsets.json")?,
            classes: read(&format!("{}.json", CLIENT.replace(".", "_")))?,
        })
    }

    pub fn global(&self, module: &str, name: &str) -> Result<u64> {
        self.globals[module][name]
            .as_u64()
            .with_context(|| format!("offset {module}/{name} is missing from the dump"))
    }

    pub fn field(&self, class: &str, field: &str) -> Result<u64> {
        self.classes[CLIENT]["classes"][class]["fields"][field]
            .as_u64()
            .with_context(|| format!("offset {class}::{field} is missing from the dump"))
    }

    /// Every write path must call this first.
    pub fn require_current(&self, game: &Process) -> Result<()> {
        let dumped = self.info["build_number"]
            .as_u64()
            .context("dump has no build number")?;
        let timestamp = self.info["timestamp"]
            .as_str()
            .context("dump has no timestamp")?;
        let engine = game.module(ENGINE)?.base;
        let running = game.u32(engine + self.global(ENGINE, "dwBuildNumber")?)?;
        let installed = fs::metadata(game.module(CLIENT)?.path)?.modified()?;
        check(dumped, running.into(), timestamp.parse()?, installed.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_dumps_are_refused() {
        let old = "2026-10-15T20:28:01.381534584+00:00".parse().unwrap();
        let new = "2026-12-17T14:23:00+00:00".parse().unwrap();
        assert!(check(10924, 10924, new, old).is_ok());
        assert!(check(10924, 10986, new, old).is_err());
        assert!(check(10924, 10924, old, new).is_err());
    }
}
