//! Wayland hides key presses from other programs, so KDE has to watch Insert for us.
use futures::channel::mpsc::UnboundedSender;
use zbus::blocking::{Connection, Proxy};

const KDE: &str = "org.kde.kglobalaccel";
const INSERT: i32 = 0x0100_0006;
// Component, action, and their display names.
const ACTION: [&str; 4] = [
    "skinchanger",
    "toggle",
    "Skin changer",
    "Show or hide the menu",
];

fn kde(connection: &Connection) -> zbus::Result<Proxy<'_>> {
    Proxy::new(connection, KDE, "/kglobalaccel", "org.kde.KGlobalAccel")
}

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

/// Gives Insert back to other programs.
pub fn release() {
    let released = Connection::session()
        .and_then(|c| kde(&c)?.call::<_, _, bool>("unregister", &(ACTION[0], ACTION[1])));
    if let Err(e) = released {
        eprintln!("could not release Insert: {e}");
    }
}
