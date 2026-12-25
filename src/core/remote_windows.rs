//! The Windows `MainThread`: the same calls as on Linux, through the Windows debugger API.
//! The breakpoint is put on every thread, and the thread that reaches it is the game thread.
#[cfg(test)]
use std::{collections::BTreeMap, time::Duration};
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    time::Instant,
};

use anyhow::{Context, Result, bail, ensure};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{
            Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler},
            Diagnostics::Debug::*,
            Threading::{ResumeThread, SuspendThread},
        },
    },
    core::BOOL,
};

use super::{Busy, SCRATCH, TIMEOUT, TimedOut};

/// Kept free below the stopped thread's stack pointer. Windows has no red zone: this is margin.
const RED_ZONE: u64 = 128;
/// EFLAGS bit that lets a thread run the instruction its hardware breakpoint is on.
const RESUME_FLAG: u32 = 1 << 16;

/// `GetThreadContext` needs 16-byte alignment, which `CONTEXT` does not declare.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Registers(CONTEXT);

pub struct MainThread {
    pid: u32,
    breakpoint: u64,
    /// Every thread that has the breakpoint, by id. The handles belong to the debugger API.
    threads: Vec<(u32, HANDLE)>,
    /// The thread that reached the breakpoint, and its registers there.
    game: Option<(HANDLE, Registers)>,
    /// The thread of the event the game waits on, while it is stopped.
    stopped: Option<u32>,
    /// Set when the waiting event is the breakpoint, which needs `RESUME_FLAG` to go on.
    at_breakpoint: Option<HANDLE>,
}

fn check(ok: BOOL, what: &str) -> Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error()).context(what.to_owned());
    }
    Ok(())
}

fn registers(thread: HANDLE, flags: CONTEXT_FLAGS) -> Result<Registers> {
    let mut regs: Registers = unsafe { std::mem::zeroed() };
    regs.0.ContextFlags = flags;
    check(
        unsafe { GetThreadContext(thread, &mut regs.0) },
        "cannot read the game thread",
    )?;
    Ok(regs)
}

fn set_registers(thread: HANDLE, regs: &Registers) -> Result<()> {
    check(
        unsafe { SetThreadContext(thread, &regs.0) },
        "cannot change the game thread",
    )
}

/// Puts the breakpoint on the thread, or takes it away with 0.
fn set_breakpoint(thread: HANDLE, address: u64) -> Result<()> {
    let mut regs = registers(thread, CONTEXT_DEBUG_REGISTERS_AMD64)?;
    regs.0.Dr0 = address;
    regs.0.Dr6 = 0;
    // Dr7 bit 0 turns Dr0 on, as an execute breakpoint.
    regs.0.Dr7 = u64::from(address != 0);
    set_registers(thread, &regs)
}

impl MainThread {
    fn attach(pid: u32, breakpoint: u64) -> Result<Self> {
        // Windows refuses now and then right after the last detach (error 31); it passes soon.
        let mut tries = 0;
        while unsafe { DebugActiveProcess(pid) } == FALSE {
            tries += 1;
            if tries == 20 {
                check(FALSE, "cannot attach to the game")?;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let mut thread = Self {
            pid,
            breakpoint,
            threads: Vec::new(),
            game: None,
            stopped: None,
            at_breakpoint: None,
        };
        // The game must outlive us, even if we crash.
        unsafe { DebugSetProcessKillOnExit(FALSE) };
        // Attaching reports every thread and module, then ends with a break.
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let event = thread.next_event(deadline)?;
            if event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT
                && unsafe { event.u.Exception.ExceptionRecord.ExceptionCode }
                    == EXCEPTION_BREAKPOINT
            {
                break;
            }
            thread.resume(DBG_CONTINUE)?;
        }
        // A hardware breakpoint: no game code is changed.
        for &(_, handle) in &thread.threads {
            set_breakpoint(handle, breakpoint)?;
        }
        Ok(thread)
    }

    /// Stops the game thread the next time it enters `breakpoint` with `stage` as argument.
    pub fn stop_at(pid: u32, breakpoint: u64, stage: u32) -> Result<Self> {
        Self::stop_within(pid, breakpoint, stage, TIMEOUT)
    }

    pub(super) fn stop_within(
        pid: u32,
        breakpoint: u64,
        stage: u32,
        time: std::time::Duration,
    ) -> Result<Self> {
        let mut thread = Self::attach(pid, breakpoint)?;
        let deadline = Instant::now() + time;
        loop {
            thread.resume(DBG_CONTINUE)?;
            let (handle, regs) = match thread.wait_breakpoint(deadline, None) {
                Err(e) if e.is::<TimedOut>() => return Err(Busy.into()),
                hit => hit?,
            };
            // The second argument, as on Linux, but Windows passes it in rdx.
            if regs.0.Rdx as u32 == stage {
                thread.game = Some((handle, regs));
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
            thread.resume(DBG_CONTINUE)?;
            let (_, regs) = thread.wait_breakpoint(Instant::now() + TIMEOUT, None)?;
            *counts.entry(regs.0.Rdx as u32).or_insert(0) += 1;
        }
        Ok(counts)
    }

    fn game(&self) -> Result<(HANDLE, Registers)> {
        self.game
            .context("the game is not stopped at the breakpoint")
    }

    pub fn scratch(&self) -> Result<u64> {
        Ok((self.game()?.1.0.Rsp - RED_ZONE - SCRATCH) & !0xf)
    }

    /// Calls a game function. Its return address is the breakpoint, so we stop again when it
    /// finishes. `write` stores that address on the stack. `float` follows the other
    /// arguments: Windows passes it in the xmm register of its position.
    pub fn call<const N: usize>(
        &mut self,
        function: u64,
        arguments: [u64; N],
        float: f32,
        write: impl Fn(u64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        self.start(function, arguments, float, false, write)
    }

    /// Like `call`, but starts behind the function's first 4 bytes, `mov rax, rsp; push rbx`,
    /// which this does instead.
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
        let (handle, entry) = self.game()?;
        // At a function's first instruction rsp is 8 below a multiple of 16. The 0x100 bytes
        // between it and the scratch area hold the shadow space and the stack arguments.
        let stack = self.scratch()? - 0x100 - 8;
        write(stack, &self.breakpoint.to_le_bytes())?;
        let mut regs = entry;
        regs.0.Rip = function;
        regs.0.Rsp = stack;
        if pushed {
            regs.0.Rsp -= 8;
            write(regs.0.Rsp, &entry.0.Rbx.to_le_bytes())?;
        }
        ensure!(N <= 16, "too many arguments");
        let integer = [
            &mut regs.0.Rcx,
            &mut regs.0.Rdx,
            &mut regs.0.R8,
            &mut regs.0.R9,
        ];
        for (register, argument) in integer.into_iter().zip(arguments) {
            *register = argument;
        }
        // The rest go on the stack, above the return address and the shadow space.
        for (i, argument) in arguments.iter().enumerate().skip(4) {
            write(stack + 0x28 + (i as u64 - 4) * 8, &argument.to_le_bytes())?;
        }
        // `mov rax, rsp` before the push.
        regs.0.Rax = if pushed { stack } else { 0 };
        if N < 4 {
            let xmm = M128A {
                Low: float.to_bits().into(),
                High: 0,
            };
            unsafe {
                let vector = &mut regs.0.Anonymous.Anonymous;
                *[
                    &mut vector.Xmm0,
                    &mut vector.Xmm1,
                    &mut vector.Xmm2,
                    &mut vector.Xmm3,
                ][N] = xmm;
            }
        } else {
            ensure!(
                float == 0.0,
                "a float after four arguments is not supported"
            );
        }
        set_registers(handle, &regs)?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.resume(DBG_CONTINUE)?;
            // Any other stack position is a nested visit, not our return.
            if self.wait_breakpoint(deadline, Some(handle))?.1.0.Rsp == stack + 8 {
                return set_registers(handle, &entry);
            }
        }
    }

    /// Waits for the next debug event; the game stays stopped until `resume`.
    fn next_event(&mut self, deadline: Instant) -> Result<DEBUG_EVENT> {
        let mut event = DEBUG_EVENT::default();
        loop {
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .as_millis();
            if unsafe { WaitForDebugEvent(&mut event, wait.clamp(1, 50) as u32) } != 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_SEM_TIMEOUT as i32) {
                return Err(error).context("cannot wait for the game");
            }
            if Instant::now() >= deadline {
                bail!(TimedOut);
            }
        }
        self.stopped = Some(event.dwThreadId);
        unsafe {
            match event.dwDebugEventCode {
                CREATE_PROCESS_DEBUG_EVENT => {
                    let info = event.u.CreateProcessInfo;
                    if !info.hFile.is_null() {
                        CloseHandle(info.hFile);
                    }
                    self.threads.push((event.dwThreadId, info.hThread));
                }
                CREATE_THREAD_DEBUG_EVENT => {
                    self.threads
                        .push((event.dwThreadId, event.u.CreateThread.hThread));
                }
                EXIT_THREAD_DEBUG_EVENT => self.threads.retain(|t| t.0 != event.dwThreadId),
                LOAD_DLL_DEBUG_EVENT if !event.u.LoadDll.hFile.is_null() => {
                    CloseHandle(event.u.LoadDll.hFile);
                }
                EXIT_PROCESS_DEBUG_EVENT => bail!("the game exited"),
                _ => {}
            }
        }
        Ok(event)
    }

    fn resume(&mut self, status: NTSTATUS) -> Result<()> {
        let Some(thread) = self.stopped else {
            return Ok(());
        };
        if let Some(handle) = self.at_breakpoint.take() {
            let mut regs = registers(handle, CONTEXT_CONTROL_AMD64)?;
            regs.0.EFlags |= RESUME_FLAG;
            set_registers(handle, &regs)?;
        }
        check(
            unsafe { ContinueDebugEvent(self.pid, thread, status) },
            "cannot let the game go on",
        )?;
        self.stopped = None;
        Ok(())
    }

    /// Waits until a thread reaches the breakpoint; while calling, only `calling` counts.
    fn wait_breakpoint(
        &mut self,
        deadline: Instant,
        calling: Option<HANDLE>,
    ) -> Result<(HANDLE, Registers)> {
        loop {
            let event = self.next_event(deadline)?;
            if event.dwDebugEventCode != EXCEPTION_DEBUG_EVENT {
                self.resume(DBG_CONTINUE)?;
                continue;
            }
            let info = unsafe { event.u.Exception };
            let code = info.ExceptionRecord.ExceptionCode;
            let handle = self
                .threads
                .iter()
                .find(|t| t.0 == event.dwThreadId)
                .map(|t| t.1);
            if code == EXCEPTION_SINGLE_STEP
                && let Some(handle) = handle
            {
                let regs = registers(handle, CONTEXT_FULL_AMD64)?;
                if regs.0.Rip == self.breakpoint {
                    self.at_breakpoint = Some(handle);
                    if calling.is_none_or(|c| c == handle) {
                        return Ok((handle, regs));
                    }
                    self.resume(DBG_CONTINUE)?;
                    continue;
                }
            }
            let fatal = [
                EXCEPTION_ACCESS_VIOLATION,
                EXCEPTION_ILLEGAL_INSTRUCTION,
                EXCEPTION_PRIV_INSTRUCTION,
                EXCEPTION_INT_DIVIDE_BY_ZERO,
                EXCEPTION_STACK_OVERFLOW,
            ];
            if calling.is_some() && calling == handle && fatal.contains(&code) {
                // Swallow it: dropping `self` puts the thread back where it was.
                bail!("the game function failed with exception {code:#x}");
            }
            // Not ours: the game handles its own exceptions as without us.
            self.resume(DBG_EXCEPTION_NOT_HANDLED)?;
        }
    }

    /// Takes the breakpoint away from every thread, the game running or not.
    fn clear_breakpoints(&self) {
        let running = self.stopped.is_none();
        for &(_, handle) in &self.threads {
            if running {
                unsafe { SuspendThread(handle) };
            }
            if let Err(e) = set_breakpoint(handle, 0) {
                eprintln!("could not clear the breakpoint: {e:#}");
            }
            if running {
                unsafe { ResumeThread(handle) };
            }
        }
    }
}

impl Drop for MainThread {
    fn drop(&mut self) {
        if let Some((handle, entry)) = self.game
            && self.stopped.is_some()
            && let Err(e) = set_registers(handle, &entry)
        {
            eprintln!("could not restore the game thread: {e:#}");
        }
        // A breakpoint left behind would kill the game, so clear it before detaching.
        self.clear_breakpoints();
        let _ = self.resume(DBG_CONTINUE);
        // A thread may have reached the breakpoint just before it was cleared: let it go on.
        let deadline = Instant::now() + std::time::Duration::from_millis(30);
        while let Ok(event) = self.next_event(deadline) {
            let theirs = event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT
                && unsafe { event.u.Exception.ExceptionRecord.ExceptionCode }
                    != EXCEPTION_SINGLE_STEP;
            let status = if theirs {
                DBG_EXCEPTION_NOT_HANDLED
            } else {
                DBG_CONTINUE
            };
            let _ = self.resume(status);
        }
        unsafe { DebugActiveProcessStop(self.pid) };
    }
}

static STOP: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_console_event(kind: u32) -> BOOL {
    STOP.store(true, SeqCst);
    if kind != CTRL_C_EVENT && kind != CTRL_BREAK_EVENT {
        // Closing the window ends us when this returns: give the main loop time to detach.
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    TRUE
}

/// Keeps Ctrl+C from ending the tool while the game thread is stopped.
pub fn block_signals() {
    unsafe { SetConsoleCtrlHandler(Some(on_console_event), TRUE) };
}

/// True once a Ctrl+C has come.
pub fn stop_requested() -> bool {
    STOP.load(SeqCst)
}

#[cfg(test)]
mod tests {
    use std::{hint::black_box, process::Command, ptr::null_mut};

    use windows_sys::Win32::System::{
        Diagnostics::Debug::WriteProcessMemory,
        Threading::{OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_WRITE},
    };

    use super::*;
    use crate::process::{Handle, Process};

    static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static SUM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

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
    extern "C" fn six(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) {
        SUM.fetch_add(
            a + b * 10 + c * 100 + d * 1000 + e * 10_000 + f * 100_000,
            SeqCst,
        );
    }
    #[inline(never)]
    extern "C" fn crash(address: u64, _: u64) {
        unsafe { (address as *mut u64).write_volatile(1) }
    }

    /// Adds its argument and the stack position `rax` got to `SUM`; starts like the sender.
    #[unsafe(naked)]
    extern "C" fn framed(_a: u64) {
        std::arch::naked_asm!(
            "mov rax, rsp",
            "push rbx",
            "lea rbx, [rsp + 8]",
            "sub rax, rbx",
            "add rax, rcx",
            "lock add qword ptr [rip + {sum}], rax",
            "pop rbx",
            "ret",
            sum = sym SUM
        )
    }

    /// Plays the game when started by the test below: calls `notify` like a frame loop.
    #[test]
    #[ignore]
    fn child() {
        if std::env::var_os("SKINCHANGER_TEST_CHILD").is_none() {
            return;
        }
        loop {
            for stage in 0..4 {
                black_box(notify as extern "C" fn(u64, u64))(0, stage);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn calls_run_and_crashes_are_undone() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap().to_owned();
        let child = Child(
            Command::new(&exe)
                .args(["--exact", "remote::windows::tests::child", "--ignored"])
                .env("SKINCHANGER_TEST_CHILD", "1")
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = child.0.id();
        // The child loads at another address, so move ours over by the difference.
        let here = Process::open(std::process::id())
            .unwrap()
            .module(&name)
            .unwrap()
            .base;
        let game = Process::open(pid).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let there = loop {
            match game.module(&name) {
                Ok(module) => break module.base,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(e) => panic!("{e:#}"),
            }
        };
        let moved = |address: u64| address - here + there;
        let memory =
            Handle(unsafe { OpenProcess(PROCESS_VM_WRITE | PROCESS_VM_OPERATION, 0, pid) });
        assert!(!memory.0.is_null());
        let read =
            |value: &std::sync::atomic::AtomicU64| game.u64(moved(value.as_ptr() as u64)).unwrap();
        let write = |at: u64, bytes: &[u8]| {
            let ok = unsafe {
                WriteProcessMemory(
                    memory.0,
                    at as _,
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    null_mut(),
                )
            };
            ensure!(ok != 0, "cannot write {at:#x}");
            Ok(())
        };
        let entry = moved(notify as *const () as u64);
        // Wait until the loop is running.
        while read(&FRAMES) == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }

        let counts = MainThread::count_stages(pid, entry, Duration::from_millis(100)).unwrap();
        assert_eq!(counts.keys().copied().collect::<Vec<_>>(), [0, 1, 2, 3]);

        for round in 1..=20 {
            let mut thread = MainThread::stop_at(pid, entry, 2).unwrap();
            let function = moved(add as *const () as u64);
            thread.call(function, [40, 2], 5.0, write).unwrap();
            thread.call(function, [40, 2], 5.0, write).unwrap();
            drop(thread);
            assert_eq!(read(&SUM), round * 2 * (42 + 5 + 6));
        }

        let before = read(&SUM);
        let mut thread = MainThread::stop_at(pid, entry, 2).unwrap();
        let function = moved(six as *const () as u64);
        thread
            .call(function, [1, 2, 3, 4, 5, 6], 0.0, write)
            .unwrap();
        drop(thread);
        assert_eq!(read(&SUM), before + 654_321);

        let before = read(&SUM);
        let mut thread = MainThread::stop_at(pid, entry, 2).unwrap();
        // `mov rax, rsp; push rbx` is 4 bytes.
        thread
            .call_after_push(moved(framed as *const () as u64) + 4, [7], write)
            .unwrap();
        drop(thread);
        assert_eq!(read(&SUM), before + 7);

        let mut thread = MainThread::stop_at(pid, entry, 1).unwrap();
        assert!(
            thread
                .call(moved(crash as *const () as u64), [8, 0], 0.0, write)
                .is_err()
        );
        drop(thread);

        // A stage that never comes, as while the game is loading.
        // Many times, since giving up just as the breakpoint is reached could kill the process.
        for round in 0..100 {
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
