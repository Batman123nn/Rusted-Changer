//! Runs game functions on the game's own main thread. The thread is stopped at the start of
//! `FrameStageNotify`, so our call behaves as if the game had made it just before.
#[cfg(all(test, target_os = "linux"))]
use std::collections::BTreeMap;
use std::time::Duration;
#[cfg(target_os = "linux")]
use std::{io, mem, ptr::null_mut, time::Instant};

#[cfg(target_os = "linux")]
use anyhow::{Context, Result, bail, ensure};
#[cfg(target_os = "linux")]
use libc::{c_int, c_long, c_uint, c_void, pid_t, user_regs_struct};

#[cfg(windows)]
#[path = "remote_windows.rs"]
mod windows;
#[cfg(windows)]
pub use windows::*;

const TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(target_os = "linux")]
const RED_ZONE: u64 = 128;
/// Bytes on the stopped thread's stack that a caller may fill for the length of a call.
pub const SCRATCH: u64 = 0x200;

#[cfg(target_os = "linux")]
fn ptrace(request: c_uint, pid: pid_t, address: usize, data: usize) -> io::Result<c_long> {
    let result = unsafe { libc::ptrace(request, pid, address as *mut c_void, data as *mut c_void) };
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// The game never came to the breakpoint, as while it is loading. Nothing was called or changed.
#[derive(Debug)]
pub struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the game is busy")
    }
}
impl std::error::Error for Busy {}

/// The time to wait for the game ran out.
#[derive(Debug)]
struct TimedOut;

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the game did not respond in time")
    }
}
impl std::error::Error for TimedOut {}

#[cfg(target_os = "linux")]
fn debug_register(index: usize) -> usize {
    mem::offset_of!(libc::user, u_debugreg) + index * 8
}

#[cfg(target_os = "linux")]
pub struct MainThread {
    pid: pid_t,
    breakpoint: u64,
    /// Registers at the breakpoint; put back before the game continues.
    entry: Option<user_regs_struct>,
    running: bool,
}

#[cfg(target_os = "linux")]
impl MainThread {
    fn attach(pid: u32, breakpoint: u64) -> Result<Self> {
        let pid = pid as pid_t;
        ptrace(libc::PTRACE_SEIZE, pid, 0, 0).context("cannot attach to the game")?;
        let mut thread = Self {
            pid,
            breakpoint,
            entry: None,
            running: true,
        };
        thread.interrupt()?;
        // A hardware breakpoint: no game code is changed.
        ptrace(
            libc::PTRACE_POKEUSER,
            pid,
            debug_register(0),
            breakpoint as usize,
        )?;
        ptrace(libc::PTRACE_POKEUSER, pid, debug_register(7), 1)?;
        Ok(thread)
    }

    /// Stops the main thread the next time it enters `breakpoint` with `stage` as argument.
    pub fn stop_at(pid: u32, breakpoint: u64, stage: u32) -> Result<Self> {
        Self::stop_within(pid, breakpoint, stage, TIMEOUT)
    }

    fn stop_within(pid: u32, breakpoint: u64, stage: u32, time: Duration) -> Result<Self> {
        let mut thread = Self::attach(pid, breakpoint)?;
        let deadline = Instant::now() + time;
        loop {
            thread.resume(0)?;
            let regs = match thread.wait_breakpoint(deadline, false) {
                Err(e) if e.is::<TimedOut>() => return Err(Busy.into()),
                regs => regs?,
            };
            if regs.rsi as u32 == stage {
                thread.entry = Some(regs);
                return Ok(thread);
            }
        }
    }

    #[cfg(test)]
    /// Counts how often each stage is reached, changing nothing.
    pub fn count_stages(pid: u32, breakpoint: u64, time: Duration) -> Result<BTreeMap<u32, u32>> {
        let mut counts = BTreeMap::new();
        let mut thread = Self::attach(pid, breakpoint)?;
        let end = Instant::now() + time;
        while Instant::now() < end {
            thread.resume(0)?;
            let regs = thread.wait_breakpoint(Instant::now() + TIMEOUT, false)?;
            *counts.entry(regs.rsi as u32).or_insert(0) += 1;
        }
        Ok(counts)
    }

    fn entry(&self) -> Result<user_regs_struct> {
        self.entry
            .context("the game is not stopped at the breakpoint")
    }

    pub fn scratch(&self) -> Result<u64> {
        Ok((self.entry()?.rsp - RED_ZONE - SCRATCH) & !0xf)
    }

    /// Calls a game function. Its return address is the breakpoint, so we stop again when it
    /// finishes. `write` stores that address on the stack.
    pub fn call<const N: usize>(
        &mut self,
        function: u64,
        arguments: [u64; N],
        float: f32,
        write: impl Fn(u64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        self.start(function, arguments, float, false, write)
    }

    /// Like `call`, but starts behind the function's first instruction, `push rbp`.
    pub fn call_after_push<const N: usize>(
        &mut self,
        function: u64,
        arguments: [u64; N],
        write: impl Fn(u64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        self.start(function, arguments, 0.0, true, write)
    }

    fn start<const N: usize>(
        &mut self,
        function: u64,
        arguments: [u64; N],
        float: f32,
        pushed: bool,
        write: impl Fn(u64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let entry = self.entry()?;
        // At a function's first instruction rsp is 8 below a multiple of 16.
        let stack = self.scratch()? - 0x100 - 8;
        write(stack, &self.breakpoint.to_le_bytes())?;
        let mut regs = entry;
        regs.rip = function;
        regs.rsp = stack;
        if pushed {
            regs.rsp -= 8;
            write(regs.rsp, &entry.rbp.to_le_bytes())?;
        }
        let registers = [
            &mut regs.rdi,
            &mut regs.rsi,
            &mut regs.rdx,
            &mut regs.rcx,
            &mut regs.r8,
            &mut regs.r9,
        ];
        ensure!(N <= registers.len(), "too many arguments");
        for (register, argument) in registers.into_iter().zip(arguments) {
            *register = argument;
        }
        regs.rax = 0;
        regs.orig_rax = u64::MAX;
        self.set_registers(&regs)?;
        self.set_float_argument(float)?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.resume(0)?;
            // Any other stack position is a nested visit, not our return.
            if self.wait_breakpoint(deadline, true)?.rsp == stack + 8 {
                return self.set_registers(&entry);
            }
        }
    }

    fn registers(&self) -> Result<user_regs_struct> {
        let mut regs: user_regs_struct = unsafe { mem::zeroed() };
        ptrace(
            libc::PTRACE_GETREGS,
            self.pid,
            0,
            &mut regs as *mut _ as usize,
        )?;
        Ok(regs)
    }

    fn set_registers(&self, regs: &user_regs_struct) -> Result<()> {
        ptrace(libc::PTRACE_SETREGS, self.pid, 0, regs as *const _ as usize)?;
        Ok(())
    }

    /// Puts `value` in xmm0. Nothing to restore: a function may change it freely.
    fn set_float_argument(&self, value: f32) -> Result<()> {
        let mut regs: libc::user_fpregs_struct = unsafe { mem::zeroed() };
        ptrace(
            libc::PTRACE_GETFPREGS,
            self.pid,
            0,
            &mut regs as *mut _ as usize,
        )?;
        regs.xmm_space[..4].copy_from_slice(&[value.to_bits(), 0, 0, 0]);
        ptrace(
            libc::PTRACE_SETFPREGS,
            self.pid,
            0,
            &regs as *const _ as usize,
        )?;
        Ok(())
    }

    fn resume(&mut self, signal: c_int) -> Result<()> {
        ptrace(libc::PTRACE_CONT, self.pid, 0, signal as usize)?;
        self.running = true;
        Ok(())
    }

    fn wait(&mut self, deadline: Instant) -> Result<c_int> {
        let mut status = 0;
        loop {
            match unsafe { libc::waitpid(self.pid, &mut status, libc::__WALL | libc::WNOHANG) } {
                0 if Instant::now() > deadline => bail!(TimedOut),
                0 => std::thread::sleep(Duration::from_micros(50)),
                -1 => return Err(io::Error::last_os_error().into()),
                _ => break,
            }
        }
        ensure!(libc::WIFSTOPPED(status), "the game exited");
        self.running = false;
        Ok(status)
    }

    fn interrupt(&mut self) -> Result<()> {
        ptrace(libc::PTRACE_INTERRUPT, self.pid, 0, 0)?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let status = self.wait(deadline)?;
            // The breakpoint may be reached at the same moment. Its signal would kill the game,
            // so it is taken here, also if it is still waiting to be delivered.
            let signal = libc::WSTOPSIG(status);
            if status >> 16 != 0 {
                if !self.trap_is_waiting()? {
                    return Ok(());
                }
                self.resume(0)?;
            } else if signal == libc::SIGTRAP && self.registers()?.rip == self.breakpoint {
                return Ok(());
            } else {
                self.resume(signal)?;
            }
        }
    }

    fn trap_is_waiting(&self) -> Result<bool> {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.pid))?;
        let waiting = (status.lines())
            .find_map(|line| line.strip_prefix("SigPnd:"))
            .context("no list of waiting signals")?;
        let waiting = u64::from_str_radix(waiting.trim(), 16)?;
        Ok(waiting >> (libc::SIGTRAP - 1) & 1 == 1)
    }

    fn wait_breakpoint(&mut self, deadline: Instant, calling: bool) -> Result<user_regs_struct> {
        loop {
            let status = self.wait(deadline)?;
            let mut signal = libc::WSTOPSIG(status);
            if status >> 16 != 0 {
                signal = 0;
            } else if signal == libc::SIGTRAP {
                let regs = self.registers()?;
                if regs.rip == self.breakpoint {
                    return Ok(regs);
                }
            } else if calling
                && [
                    libc::SIGSEGV,
                    libc::SIGBUS,
                    libc::SIGILL,
                    libc::SIGFPE,
                    libc::SIGABRT,
                ]
                .contains(&signal)
            {
                // Swallow it: dropping `self` puts the thread back where it was.
                bail!("the game function failed with signal {signal}");
            }
            self.resume(signal)?;
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for MainThread {
    fn drop(&mut self) {
        // A breakpoint left behind would kill the game, so clear it before detaching.
        if self.running
            && let Err(e) = self.interrupt()
        {
            eprintln!("could not stop the game to clean up: {e:#}");
        }
        if let Some(entry) = self.entry
            && let Err(e) = self.set_registers(&entry)
        {
            eprintln!("could not restore the game thread: {e:#}");
        }
        let _ = ptrace(libc::PTRACE_POKEUSER, self.pid, debug_register(7), 0);
        let _ = ptrace(libc::PTRACE_POKEUSER, self.pid, debug_register(0), 0);
        let _ = ptrace(libc::PTRACE_DETACH, self.pid, 0, 0);
    }
}

#[cfg(target_os = "linux")]
/// Keeps Ctrl+C from ending the tool while the game thread is stopped.
pub fn block_signals() {
    unsafe {
        let mut set = mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGHUP);
        libc::sigprocmask(libc::SIG_BLOCK, &set, null_mut());
    }
}

#[cfg(target_os = "linux")]
/// True once a blocked Ctrl+C is waiting.
pub fn stop_requested() -> bool {
    unsafe {
        let mut set = mem::zeroed();
        libc::sigpending(&mut set);
        [libc::SIGINT, libc::SIGTERM, libc::SIGHUP]
            .iter()
            .any(|s| libc::sigismember(&set, *s) == 1)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{
        fs::File,
        hint::black_box,
        os::unix::fs::FileExt,
        sync::atomic::{AtomicU64, Ordering::SeqCst},
    };

    use super::*;

    static FRAMES: AtomicU64 = AtomicU64::new(0);
    static SUM: AtomicU64 = AtomicU64::new(0);

    #[inline(never)]
    extern "C" fn notify(_this: u64, stage: u64) {
        FRAMES.fetch_add(black_box(stage) + 1, SeqCst);
    }
    #[inline(never)]
    extern "C" fn add(a: u64, b: u64, c: f32) {
        // Formatting uses aligned SSE, so a misaligned stack would crash here.
        let text = black_box(format!("{:.3}", a as f64 / 2.0));
        SUM.fetch_add(a + b + c as u64 + text.len() as u64, SeqCst);
    }
    #[inline(never)]
    extern "C" fn crash(address: u64, _: u64) {
        unsafe { (address as *mut u64).write_volatile(1) }
    }

    /// Adds its argument to `SUM`; starts with `push rbp`.
    #[unsafe(naked)]
    extern "C" fn framed(_a: u64) {
        std::arch::naked_asm!(
            "push rbp",
            "mov rbp, rsp",
            "lock add qword ptr [rip + {sum}], rdi",
            "pop rbp",
            "ret",
            sum = sym SUM
        )
    }

    struct Child(pid_t);
    impl Drop for Child {
        fn drop(&mut self) {
            unsafe {
                libc::kill(self.0, libc::SIGKILL);
                libc::waitpid(self.0, null_mut(), 0);
            }
        }
    }

    #[test]
    fn calls_run_and_crashes_are_undone() {
        let child = Child(unsafe { libc::fork() });
        if child.0 == 0 {
            loop {
                for stage in 0..4 {
                    black_box(notify as extern "C" fn(u64, u64))(0, stage);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let pid = child.0 as u32;
        let memory = File::options()
            .read(true)
            .write(true)
            .open(format!("/proc/{pid}/mem"))
            .unwrap();
        let read = |value: &AtomicU64| {
            let mut bytes = [0; 8];
            memory
                .read_exact_at(&mut bytes, value.as_ptr() as u64)
                .unwrap();
            u64::from_le_bytes(bytes)
        };
        let write = |at: u64, bytes: &[u8]| Ok(memory.write_all_at(bytes, at)?);
        let entry = notify as *const () as u64;

        let counts = MainThread::count_stages(pid, entry, Duration::from_millis(100)).unwrap();
        assert_eq!(counts.keys().copied().collect::<Vec<_>>(), [0, 1, 2, 3]);

        for round in 1..=20 {
            let mut thread = MainThread::stop_at(pid, entry, 2).unwrap();
            thread
                .call(add as *const () as u64, [40, 2], 5.0, write)
                .unwrap();
            thread
                .call(add as *const () as u64, [40, 2], 5.0, write)
                .unwrap();
            drop(thread);
            assert_eq!(read(&SUM), round * 2 * (42 + 5 + 6));
        }

        let before = read(&SUM);
        let mut thread = MainThread::stop_at(pid, entry, 2).unwrap();
        // `push rbp` is one byte.
        thread
            .call_after_push(framed as *const () as u64 + 1, [7], write)
            .unwrap();
        drop(thread);
        assert_eq!(read(&SUM), before + 7);

        let mut thread = MainThread::stop_at(pid, entry, 1).unwrap();
        assert!(
            thread
                .call(crash as *const () as u64, [8, 0], 0.0, write)
                .is_err()
        );
        drop(thread);

        // A stage that never comes, as while the game is loading.
        // Many times, since giving up just as the breakpoint is reached once killed the process.
        for round in 0..300 {
            let time = Duration::from_micros(2000 + round * 7);
            let busy = MainThread::stop_within(pid, entry, 9, time);
            let e = busy.err().unwrap();
            assert!(e.is::<Busy>(), "round {round}: {e:?}");
        }

        let before = read(&FRAMES);
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            read(&FRAMES) > before,
            "the process must keep running afterwards"
        );
    }
}
