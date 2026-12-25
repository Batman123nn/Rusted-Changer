use std::{fs, fs::File, os::unix::fs::FileExt, path::PathBuf};

use anyhow::{Context, Result, bail};

use crate::offsets::Offsets;

pub struct Process {
    pub pid: u32,
    mem: File,
}

pub struct Module {
    pub base: u64,
    pub path: PathBuf,
}

/// True only for the exact argument, not for look-alikes such as `-insecure2`.
fn has_insecure(cmdline: &[u8]) -> bool {
    cmdline.split(|b| *b == 0).any(|arg| arg == b"")
}

fn find_module(maps: &str, name: &str) -> Option<(u64, PathBuf)> {
    maps.lines().find_map(|line| {
        let path = PathBuf::from(line.get(line.find('/')?..)?);
        if path.file_name()? != name {
            return None;
        }
        Some((u64::from_str_radix(line.split('-').next()?, 16).ok()?, path))
    })
}

impl Process {
    pub fn attach() -> Result<Self> {
        for entry in fs::read_dir("/proc")? {
            let entry = entry?;
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            if fs::read_to_string(entry.path().join("comm")).is_ok_and(|c| c.trim() == "cs2") {
                let mem = File::open(entry.path().join("mem"))
                    .context("cannot open CS2 memory; build with ./build.sh")?;
                return Ok(Self { pid, mem });
            }
        }
        bail!("CS2 is not running")
    }

    pub fn is_running(&self) -> bool {
        fs::exists(format!("/proc/{}", self.pid)).unwrap_or(false)
    }

    /// Every write path must call this first. An unreadable command line is a refusal.
    pub fn require_insecure(&self) -> Result<()> {
        let cmdline = fs::read(format!("/proc/{}/cmdline", self.pid))
            .context("cannot read the CS2 command line")?;
        if !has_insecure(&cmdline) {
            bail!("CS2 was not started with -insecure");
        }
        Ok(())
    }

    pub fn module(&self, name: &str) -> Result<Module> {
        let maps = fs::read_to_string(format!("/proc/{}/maps", self.pid))?;
        let (base, path) =
            find_module(&maps, name).with_context(|| format!("{name} is not loaded"))?;
        // The game runs in Steam's container, so resolve the path from its own root.
        let inside = PathBuf::from(format!("/proc/{}/root", self.pid))
            .join(path.strip_prefix("/").unwrap_or(&path));
        Ok(Module {
            base,
            path: if inside.exists() { inside } else { path },
        })
    }

    pub fn bytes<const N: usize>(&self, address: u64) -> Result<[u8; N]> {
        let mut buffer = [0; N];
        self.mem
            .read_exact_at(&mut buffer, address)
            .with_context(|| format!("cannot read {address:#x}"))?;
        Ok(buffer)
    }

    /// Finds the single place in the module's code that matches, or refuses.
    pub fn find_code(&self, module: &str, pattern: &str) -> Result<u64> {
        let Module { base, path } = self.module(module)?;
        let maps = fs::read_to_string(format!("/proc/{}/maps", self.pid))?;
        let name = path
            .file_name()
            .context("module has no name")?
            .to_string_lossy()
            .into_owned();
        let pattern: Vec<Option<u8>> = pattern
            .split(' ')
            .map(|b| {
                if b == "?" {
                    Ok(None)
                } else {
                    u8::from_str_radix(b, 16).map(Some)
                }
            })
            .collect::<Result<_, _>>()?;
        let mut found = Vec::new();
        for line in maps.lines().filter(|l| l.ends_with(&format!("/{name}"))) {
            let mut parts = line.split(' ');
            let (range, access) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            if !access.contains('x') {
                continue;
            }
            let (start, end) = range.split_once('-').context("bad map line")?;
            let (start, end) = (
                u64::from_str_radix(start, 16)?,
                u64::from_str_radix(end, 16)?,
            );
            let mut code = vec![0; (end - start) as usize];
            self.mem.read_exact_at(&mut code, start)?;
            found.extend(matches(&code, &pattern).map(|at| start + at as u64));
        }
        match found[..] {
            [address] => Ok(address),
            _ => bail!(
                "{} matches in {module} at {base:#x}; the game has changed",
                found.len()
            ),
        }
    }

    /// The only way to get write access, so the safety checks cannot be skipped.
    pub fn writer(&self, offsets: &Offsets) -> Result<Writer> {
        self.require_insecure()?;
        offsets.require_current(self)?;
        let path = format!("/proc/{}/mem", self.pid);
        Ok(Writer(File::options().write(true).open(path)?))
    }

    pub fn u16(&self, address: u64) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(address)?))
    }

    pub fn u32(&self, address: u64) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(address)?))
    }

    pub fn u64(&self, address: u64) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(address)?))
    }
}

fn matches(code: &[u8], pattern: &[Option<u8>]) -> impl Iterator<Item = usize> {
    code.windows(pattern.len())
        .enumerate()
        .filter_map(move |(at, bytes)| {
            bytes
                .iter()
                .zip(pattern)
                .all(|(b, p)| p.is_none_or(|p| p == *b))
                .then_some(at)
        })
}

pub struct Writer(File);

impl Writer {
    pub fn write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        self.0
            .write_all_at(bytes, address)
            .with_context(|| format!("cannot write {address:#x}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insecure_must_match_exactly() {
        assert!(has_insecure(b"cs2\0-insecure\0-novid\0"));
        assert!(!has_insecure(b"cs2\0-novid\0"));
        assert!(!has_insecure(b"cs2\0-insecure2\0"));
        assert!(!has_insecure(b"cs2\0+say -insecure\0"));
        assert!(!has_insecure(b""));
    }

    #[test]
    fn module_path_may_contain_spaces() {
        let maps = "7f00-7f10 r--p 0 0:0 1    /a/Counter-Strike Global Offensive/libclient.so\n";
        let (base, path) = find_module(maps, "libclient.so").unwrap();
        assert_eq!(base, 0x7f00);
        assert_eq!(
            path.to_str(),
            Some("/a/Counter-Strike Global Offensive/libclient.so")
        );
        assert!(find_module(maps, "client.so").is_none());
    }

    #[test]
    fn code_patterns_support_wildcards() {
        let pattern = [Some(1), None, Some(3)];
        assert_eq!(
            matches(&[1, 9, 3, 1, 3, 3], &pattern).collect::<Vec<_>>(),
            [0, 3]
        );
    }
}
