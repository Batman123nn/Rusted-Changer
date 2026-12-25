//! Wayland hides key presses from other programs, so KDE has to watch Insert for us.
//! Windows lets us register Insert as a hotkey ourselves.
use futures::channel::mpsc::UnboundedSender;
#[cfg(target_os = "linux")]
use zbus::blocking::{Connection, Proxy};

#[cfg(target_os = "linux")]
const KDE: &str = "org.kde.kglobalaccel";
#[cfg(target_os = "linux")]
const INSERT: i32 = 0x0100_0006;
#[cfg(target_os = "linux")]
// Component, action, and their display names.
const ACTION: [&str; 4] = [
    "skinchanger",
    "toggle",
    "Skin changer",
    "Show or hide the menu",
];

#[cfg(target_os = "linux")]
fn kde(connection: &Connection) -> zbus::Result<Proxy<'_>> {
    Proxy::new(connection, KDE, "/kglobalaccel", "org.kde.KGlobalAccel")
}

#[cfg(target_os = "linux")]
/// Sends a message at every press. Returns only on failure or when nobody listens.
pub fn listen<T>(tx: &UnboundedSender<T>, message: impl Fn() -> T) -> anyhow::Result<()> {
    let connection = Connection::session()?;
    let accel = kde(&connection)?;
    let _: () = accel.call("doRegister", &(&ACTION[..],))?;
    // 2 = active now, 4 = use this key instead of a remembered one.
    let keys: Vec<i32> = accel.call("setShortcut", &(&ACTION[..], &[INSERT][..], 6u32))?;
    anyhow::ensure!(
        keys == [INSERT],
        "KDE did not give us Insert; is it already in use?"
    );
    let path: zbus::zvariant::OwnedObjectPath = accel.call("getComponent", &(ACTION[0],))?;
    let component = Proxy::new(&connection, KDE, path, "org.kde.kglobalaccel.Component")?;
    for _ in component.receive_signal("globalShortcutPressed")? {
        if tx.unbounded_send(message()).is_err() {
            break;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
/// Gives Insert back to other programs.
pub fn release() {
    let released = Connection::session()
        .and_then(|c| kde(&c)?.call::<_, _, bool>("unregister", &(ACTION[0], ACTION[1])));
    if let Err(e) = released {
        eprintln!("could not release Insert: {e}");
    }
}

/// Sends a message at every press. Returns only on failure or when nobody listens.
#[cfg(windows)]
pub fn listen<T>(tx: &UnboundedSender<T>, message: impl Fn() -> T) -> anyhow::Result<()> {
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::{MOD_NOREPEAT, RegisterHotKey, VK_INSERT},
        WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY},
    };
    // Without a window the hotkey belongs to this thread, and goes away with it.
    let null = std::ptr::null_mut();
    if unsafe { RegisterHotKey(null, 1, MOD_NOREPEAT, VK_INSERT.into()) } == 0 {
        let error = std::io::Error::last_os_error();
        anyhow::bail!("Windows did not give us Insert; is it already in use? {error}");
    }
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, null, 0, 0) } > 0 {
        if msg.message == WM_HOTKEY && tx.unbounded_send(message()).is_err() {
            break;
        }
    }
    Ok(())
}

/// Windows gives Insert back when we exit.
#[cfg(windows)]
pub fn release() {}
