//! The menu. Insert shows and hides it on KDE and Windows; elsewhere, bind `skinchanger --toggle` to a key.
//! It never touches the game itself: `skinchanger-core` does that.
mod catalog;
mod choice;
mod insert;
mod menu;

#[cfg(windows)]
use std::net::{TcpListener as Listener, TcpStream as Stream};
#[cfg(target_os = "linux")]
use std::{
    io::ErrorKind,
    os::unix::net::{UnixListener as Listener, UnixStream as Stream},
    path::PathBuf,
};
use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
};

use anyhow::{Context, Result, anyhow, ensure};
use catalog::{Kind, Picture};
use futures::{StreamExt, channel::mpsc::unbounded};
use gpui::{App, QuitMode, WindowHandle, prelude::*};
use menu::{Menu, Settings};

pub enum Event {
    Toggle,
    Quit,
    /// A line printed by the game part.
    Core(String),
    Skins(Result<Vec<Kind>>),
    Picture(String),
}

fn quit() -> ! {
    insert::release();
    std::process::exit(0)
}

fn main() -> Result<()> {
    #[cfg(target_os = "linux")]
    let path = {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
        PathBuf::from(dir).join("skinchanger.sock")
    };
    // shortcut: a fixed local port, so another program on it stops us from starting; pick a
    // free port at start and save it if that ever happens.
    #[cfg(windows)]
    let path = "127.0.0.1:47613";
    let running = Stream::connect(&path);
    if std::env::args().any(|arg| arg == "--toggle") {
        running.map_err(|e| anyhow!("the skin changer is not running: {e}"))?;
        return Ok(());
    }
    ensure!(running.is_err(), "the skin changer is already running");
    #[cfg(target_os = "linux")]
    if let Err(e) = std::fs::remove_file(&path)
        && e.kind() != ErrorKind::NotFound
    {
        return Err(e.into());
    }
    let listener = Listener::bind(path)?;
    let settings = Settings::load()?;

    let core = std::env::current_exe()?.with_file_name("skinchanger-core");
    let mut core = Command::new(&core)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "cannot start {}; build with the build script",
                core.display()
            )
        })?;
    let core_input = core.stdin.take().context("no pipe to the game part")?;
    let core_output = core.stdout.take().context("no pipe from the game part")?;

    let (tx, mut rx) = unbounded();
    let events = tx.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(core_output).lines().map_while(Result::ok) {
            let _ = events.unbounded_send(Event::Core(line));
        }
        let ended = core.wait();
        eprintln!("the game part ended: {ended:?}");
        let text = "status Stopped after an error, restart the skin changer";
        let _ = events.unbounded_send(Event::Core(text.into()));
    });
    let events = tx.clone();
    std::thread::spawn(move || {
        if let Err(e) = insert::listen(&events, || Event::Toggle) {
            eprintln!("Insert is unavailable, use --toggle instead: {e:#}");
        }
    });
    let events = tx.clone();
    std::thread::spawn(move || {
        for _ in listener.incoming().flatten() {
            let _ = events.unbounded_send(Event::Toggle);
        }
    });
    let events = tx.clone();
    std::thread::spawn(move || {
        let _ = events.unbounded_send(Event::Skins(catalog::load()));
    });
    let (want, wanted) = mpsc::channel::<Picture>();
    let wanted = Arc::new(Mutex::new(wanted));
    for _ in 0..6 {
        let (wanted, events) = (wanted.clone(), tx.clone());
        std::thread::spawn(move || {
            loop {
                let next = wanted.lock().unwrap().recv();
                let Ok(picture) = next else { break };
                match catalog::fetch_picture(&picture) {
                    Ok(()) => drop(events.unbounded_send(Event::Picture(picture.id))),
                    Err(e) => eprintln!("no picture for {}: {e:#}", picture.id),
                }
            }
        });
    }
    ctrlc::set_handler(|| quit())?;

    gpui_platform::application()
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            println!("Ready. Press Insert to open the menu, Ctrl+C to quit");
            let menu = cx.new(|cx| Menu::new(settings, core_input, want, tx, cx));
            cx.spawn(async move |cx| {
                // Hiding destroys the surface, so nothing sits above the game while closed.
                let mut window: Option<WindowHandle<Menu>> = None;
                while let Some(event) = rx.next().await {
                    match event {
                        Event::Quit => quit(),
                        Event::Toggle => {
                            if let Some(shown) = window.take() {
                                let _ = shown.update(cx, |_, window, _| window.remove_window());
                                continue;
                            }
                            let menu = menu.clone();
                            match cx.update(|cx| menu::open(menu, cx)).await {
                                Ok(handle) => window = Some(handle),
                                Err(e) => eprintln!("could not open the menu: {e:#}"),
                            }
                        }
                        event => menu.update(cx, |menu, cx| {
                            menu.handle(event);
                            cx.notify();
                        }),
                    }
                }
            })
            .detach();
        });
    Ok(())
}
