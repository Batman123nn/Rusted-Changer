#[cfg(target_os = "linux")]
use std::{fs, fs::File, os::unix::fs::FileExt};
use std::{io, path::PathBuf};

use anyhow::{Context, Result, bail, ensure};
#[cfg(windows)]
use windows_sys::{
    Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation},
    Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, UNICODE_STRING, WAIT_TIMEOUT},
        System::{
            Diagnostics::{
                Debug::{ReadProcessMemory, WriteProcessMemory},
                ToolHelp::*,
            },
            Memory::*,
            Threading::*,
        },
    },
};

use crate::offsets::Offsets;

#[cfg(target_os = "linux")]
pub const CLIENT: &str = "libclient.so";
#[cfg(target_os = "linux")]
pub const ENGINE: &str = "libengine2.so";
#[cfg(windows)]
pub const CLIENT: &str = "client.dll";
#[cfg(windows)]
pub const ENGINE: &str = "engine2.dll";

pub struct Process {
    pub pid: u32,
    #[cfg(target_os = "linux")]
    mem: File,
    #[cfg(windows)]
    handle: Handle,
}

pub struct Module {
    pub base: u64,
    pub path: PathBuf,
}

/// True only for the exact argument, not for look-alikes such as `-insecure2`.
fn has_insecure(cmdline: &[u8]) -> bool {
    cmdline.split(|b| *b == 0).any(|arg| arg == b"-insecure")
}

#[cfg(target_os = "linux")]
fn find_module(maps: &str, name: &str) -> Option<(u64, PathBuf)> {
    maps.lines().find_map(|line| {
        let path = PathBuf::from(line.get(line.find('/')?..)?);
        if path.file_name()? != name {
            return None;
        }
        Some((u64::from_str_radix(line.split('-').next()?, 16).ok()?, path))
    })
}

#[cfg(target_os = "linux")]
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

    fn read_at(&self, buffer: &mut [u8], address: u64) -> io::Result<()> {
        self.mem.read_exact_at(buffer, address)
    }

    /// The executable mappings of the module, as start and end addresses.
    fn code_ranges(&self, module: &str) -> Result<Vec<(u64, u64)>> {
        let Module { path, .. } = self.module(module)?;
        let maps = fs::read_to_string(format!("/proc/{}/maps", self.pid))?;
        let name = path
            .file_name()
            .context("module has no name")?
            .to_string_lossy()
            .into_owned();
        let mut ranges = Vec::new();
        for line in maps.lines().filter(|l| l.ends_with(&format!("/{name}"))) {
            let mut parts = line.split(' ');
            let (range, access) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            if !access.contains('x') {
                continue;
            }
            let (start, end) = range.split_once('-').context("bad map line")?;
            ranges.push((
                u64::from_str_radix(start, 16)?,
                u64::from_str_radix(end, 16)?,
            ));
        }
        Ok(ranges)
    }

    /// The only way to get write access, so the safety checks cannot be skipped.
    pub fn writer(&self, offsets: &Offsets) -> Result<Writer> {
        self.require_insecure()?;
        offsets.require_current(self)?;
        let path = format!("/proc/{}/mem", self.pid);
        Ok(Writer(File::options().write(true).open(path)?))
    }
}

/// Closes the handle when dropped.
#[cfg(windows)]
pub struct Handle(pub HANDLE);

#[cfg(windows)]
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(windows)]
fn open_process(access: PROCESS_ACCESS_RIGHTS, pid: u32) -> io::Result<Handle> {
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(Handle(handle))
}

/// Text up to the first NUL.
#[cfg(windows)]
fn wide(text: &[u16]) -> String {
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

#[cfg(windows)]
fn snapshot(kind: CREATE_TOOLHELP_SNAPSHOT_FLAGS, pid: u32) -> io::Result<Handle> {
    let handle = unsafe { CreateToolhelp32Snapshot(kind, pid) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(Handle(handle))
}

/// The process id of a running `name`.
#[cfg(windows)]
fn find_process(name: &str) -> io::Result<Option<u32>> {
    let list = snapshot(TH32CS_SNAPPROCESS, 0)?;
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut more = unsafe { Process32FirstW(list.0, &mut entry) } != 0;
    while more {
        if wide(&entry.szExeFile).eq_ignore_ascii_case(name) {
            return Ok(Some(entry.th32ProcessID));
        }
        more = unsafe { Process32NextW(list.0, &mut entry) } != 0;
    }
    Ok(None)
}

#[cfg(windows)]
fn find_module_entry(pid: u32, name: &str) -> Result<MODULEENTRY32W> {
    let list = snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid)
        .context("cannot list the game's modules")?;
    let mut entry = MODULEENTRY32W {
        dwSize: size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    let mut more = unsafe { Module32FirstW(list.0, &mut entry) } != 0;
    while more {
        if wide(&entry.szModule).eq_ignore_ascii_case(name) {
            return Ok(entry);
        }
        more = unsafe { Module32NextW(list.0, &mut entry) } != 0;
    }
    bail!("{name} is not loaded")
}

/// Splits a Windows command line into NUL-separated arguments for `has_insecure`.
// shortcut: splits at spaces and ignores quotes, so a quoted argument such as "+say -insecure"
// counts as -insecure; switch to CommandLineToArgvW if that ever matters.
#[cfg(windows)]
fn arguments(cmdline: &str) -> Vec<u8> {
    cmdline
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("\0")
        .into_bytes()
}

#[cfg(windows)]
impl Process {
    pub fn attach() -> Result<Self> {
        let pid = find_process("cs2.exe")?.context("CS2 is not running")?;
        Self::open(pid)
    }

    pub(crate) fn open(pid: u32) -> Result<Self> {
        let access = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE;
        let handle = open_process(access, pid).context("cannot open CS2 memory")?;
        Ok(Self { pid, handle })
    }

    pub fn is_running(&self) -> bool {
        unsafe { WaitForSingleObject(self.handle.0, 0) == WAIT_TIMEOUT }
    }

    /// Every write path must call this first. An unreadable command line is a refusal.
    pub fn require_insecure(&self) -> Result<()> {
        // u64 keeps the UNICODE_STRING at the start aligned.
        let mut buffer = vec![0u64; 8192];
        let mut length = 0;
        let status = unsafe {
            NtQueryInformationProcess(
                self.handle.0,
                ProcessCommandLineInformation,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 8) as u32,
                &mut length,
            )
        };
        ensure!(
            status >= 0,
            "cannot read the CS2 command line ({status:#x})"
        );
        let text = unsafe {
            let text = &*buffer.as_ptr().cast::<UNICODE_STRING>();
            std::slice::from_raw_parts(text.Buffer, usize::from(text.Length) / 2)
        };
        if !has_insecure(&arguments(&String::from_utf16_lossy(text))) {
            bail!("CS2 was not started with -insecure");
        }
        Ok(())
    }

    pub fn module(&self, name: &str) -> Result<Module> {
        let entry = find_module_entry(self.pid, name)?;
        Ok(Module {
            base: entry.modBaseAddr as u64,
            path: PathBuf::from(wide(&entry.szExePath)),
        })
    }

    fn read_at(&self, buffer: &mut [u8], address: u64) -> io::Result<()> {
        let mut done = 0;
        let ok = unsafe {
            ReadProcessMemory(
                self.handle.0,
                address as _,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut done,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if done != buffer.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    /// The executable pages of the module, as start and end addresses.
    fn code_ranges(&self, module: &str) -> Result<Vec<(u64, u64)>> {
        let entry = find_module_entry(self.pid, module)?;
        let (mut at, end) = (
            entry.modBaseAddr as u64,
            entry.modBaseAddr as u64 + u64::from(entry.modBaseSize),
        );
        let executable =
            PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY;
        let mut ranges = Vec::new();
        while at < end {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            let size = size_of::<MEMORY_BASIC_INFORMATION>();
            if unsafe { VirtualQueryEx(self.handle.0, at as _, &mut info, size) } == 0 {
                return Err(io::Error::last_os_error()).context("cannot list the game's memory");
            }
            let next = info.BaseAddress as u64 + info.RegionSize as u64;
            if info.State == MEM_COMMIT && info.Protect & executable != 0 {
                ranges.push((at, next.min(end)));
            }
            at = next;
        }
        Ok(ranges)
    }

    /// The only way to get write access, so the safety checks cannot be skipped.
    pub fn writer(&self, offsets: &Offsets) -> Result<Writer> {
        self.require_insecure()?;
        offsets.require_current(self)?;
        let access = PROCESS_VM_WRITE | PROCESS_VM_OPERATION | PROCESS_QUERY_INFORMATION;
        Ok(Writer(open_process(access, self.pid)?))
    }
}

impl Process {
    pub fn bytes<const N: usize>(&self, address: u64) -> Result<[u8; N]> {
        let mut buffer = [0; N];
        self.read_at(&mut buffer, address)
            .with_context(|| format!("cannot read {address:#x}"))?;
        Ok(buffer)
    }

    /// Finds the single place in the module's code that matches, or refuses.
    pub fn find_code(&self, module: &str, pattern: &str) -> Result<u64> {
        ensure!(!pattern.is_empty(), "no pattern for this system yet");
        let base = self.module(module)?.base;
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
        for (start, end) in self.code_ranges(module)? {
            let mut code = vec![0; (end - start) as usize];
            self.read_at(&mut code, start)?;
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

#[cfg(target_os = "linux")]
pub struct Writer(File);

#[cfg(target_os = "linux")]
impl Writer {
    pub fn write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        self.0
            .write_all_at(bytes, address)
            .with_context(|| format!("cannot write {address:#x}"))
    }
}

#[cfg(windows)]
pub struct Writer(Handle);

#[cfg(windows)]
impl Writer {
    pub fn write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        let put = || {
            let mut done = 0;
            let ok = unsafe {
                WriteProcessMemory(
                    self.0.0,
                    address as _,
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    &mut done,
                )
            };
            ok != 0 && done == bytes.len()
        };
        if put() {
            return Ok(());
        }
        // Code pages are read-only: open them for the write, then close them again.
        let mut old = 0;
        let (handle, at, size) = (self.0.0, address as _, bytes.len());
        let opened =
            unsafe { VirtualProtectEx(handle, at, size, PAGE_EXECUTE_READWRITE, &mut old) };
        if opened == 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("cannot write {address:#x}"));
        }
        let written = put();
        unsafe { VirtualProtectEx(handle, at, size, old, &mut old) };
        ensure!(written, "cannot write {address:#x}");
        Ok(())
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

    #[cfg(windows)]
    #[test]
    fn windows_command_lines_are_split() {
        let line = r#""C:\Steam\steamapps\common\cs2.exe"  -steam -insecure -novid"#;
        assert!(has_insecure(&arguments(line)));
        assert!(!has_insecure(&arguments("cs2.exe -insecure2 -novid")));
        assert!(!has_insecure(&arguments("")));
    }

    #[cfg(windows)]
    #[test]
    fn reads_and_finds_code_in_a_running_process() {
        static VALUE: u64 = 0x1122_3344_5566_7788;
        let me = Process::open(std::process::id()).unwrap();
        assert_eq!(me.u64(&VALUE as *const u64 as u64).unwrap(), VALUE);
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap();
        let module = me.module(name).unwrap();
        // Every PE file starts with "MZ".
        assert_eq!(me.u16(module.base).unwrap(), 0x5a4d);
        assert!(!me.code_ranges(name).unwrap().is_empty());
        assert!(me.find_code(name, "").is_err());
    }

    #[cfg(target_os = "linux")]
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
