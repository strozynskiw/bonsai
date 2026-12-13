//! Native Linux alerts over the freedesktop notification service.
use std::{collections::HashMap, time::Duration};

use futures_lite::StreamExt;
use zbus::{Connection, Message, Proxy, Variant};

use super::{Kind, TEST_BODY};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

async fn service() -> zbus::Result<Proxy<'static>> {
    Proxy::new_owned(Connection::session().await?, SERVICE, PATH, SERVICE).await
}

pub(super) async fn authorize() -> Result<(), &'static str> {
    const UNAVAILABLE: &str = "No desktop notification service is available.";
    let proxy = service().await.map_err(|_| UNAVAILABLE)?;
    let _: Vec<String> = proxy
        .call("GetCapabilities", &())
        .await
        .map_err(|_| UNAVAILABLE)?;
    Ok(())
}

async fn notify(proxy: &Proxy<'_>, body: &str, actions: &[&str]) -> zbus::Result<Message> {
    // No replacement, icon or hints. Leave the lifetime to the desktop.
    let hints = HashMap::<&str, Variant<'_>>::new();
    proxy
        .call_method(
            "Notify",
            &("Bonsai", 0u32, "", "Bonsai", body, actions, hints, -1i32),
        )
        .await
}

pub(super) async fn test_alert() -> Result<(), &'static str> {
    const FAILED: &str = "Could not send the test alert. Check your desktop notification service.";
    let proxy = service().await.map_err(|_| FAILED)?;
    notify(&proxy, TEST_BODY, &[])
        .await
        .and_then(|reply| reply.body().deserialize::<u32>())
        .map(|_| ())
        .map_err(|_| FAILED)
}

pub(super) async fn clicked(id: u64, kind: Kind) -> anyhow::Result<bool> {
    show_and_wait(&service().await?, &kind.message(id)).await
}

async fn show_and_wait(proxy: &Proxy<'_>, body: &str) -> anyhow::Result<bool> {
    // A daemon can emit ActionInvoked before the Notify reply reaches us.
    // Queue actions and dismissals together, in their original order.
    let mut signals = proxy.receive_all_signals().await?;
    let reply = notify(proxy, body, &["default", "Open"]).await?;
    let notification: u32 = reply.body().deserialize()?;
    let header = reply.header();
    let owner = header
        .sender()
        .ok_or_else(|| anyhow::anyhow!("Missing notification service identity"))?;
    let wait = async {
        while let Some(signal) = signals.next().await {
            let header = signal.header();
            // A restarted service can reuse the previous daemon's IDs.
            if header.sender() != Some(owner) {
                return Ok(false);
            }
            match header.member().map(|name| name.as_str()) {
                Some("ActionInvoked") => {
                    let (target, action): (u32, String) = signal.body().deserialize()?;
                    if target == notification {
                        return Ok(action == "default");
                    }
                }
                Some("NotificationClosed") => {
                    let (target, _reason): (u32, u32) = signal.body().deserialize()?;
                    if target == notification {
                        return Ok(false);
                    }
                }
                _ => {}
            }
        }
        Ok(false)
    };
    tokio::time::timeout(Duration::from_secs(3600), wait)
        .await
        .unwrap_or(Ok(false))
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    use futures_lite::future::try_zip;
    use zbus::{MessageStream, connection::Builder};

    use super::*;

    // Simulate a daemon that handles the gesture before replying to Notify.
    // Send an unrelated signal first, and a close after the click, so the
    // listener has to respect both the notification ID and signal order.
    async fn respond(server: &Connection, opened: bool) -> anyhow::Result<()> {
        let mut calls = MessageStream::from(server);
        while let Some(call) = calls.next().await {
            let call = call?;
            if call.header().member().map(|name| name.as_str()) != Some("Notify") {
                continue;
            }
            let target = if opened { 42u32 } else { 41u32 };
            server
                .emit_signal(
                    None::<&str>,
                    PATH,
                    SERVICE,
                    "NotificationClosed",
                    &(41u32, 2u32),
                )
                .await?;
            server
                .emit_signal(
                    None::<&str>,
                    PATH,
                    SERVICE,
                    "ActionInvoked",
                    &(target, "default"),
                )
                .await?;
            server
                .emit_signal(
                    None::<&str>,
                    PATH,
                    SERVICE,
                    "NotificationClosed",
                    &(42u32, 2u32),
                )
                .await?;
            server.reply(&call.header(), &42u32).await?;
            return Ok(());
        }
        anyhow::bail!("Disconnected before Notify")
    }

    async fn exercise(address: &str) -> anyhow::Result<()> {
        let server = Builder::address(address).build().await?;
        server.request_name(SERVICE).await?;
        let client = Builder::address(address).build().await?;
        let proxy = Proxy::new(&client, SERVICE, PATH, SERVICE).await?;
        for opened in [true, false] {
            let (_, result) =
                try_zip(respond(&server, opened), show_and_wait(&proxy, TEST_BODY)).await?;
            anyhow::ensure!(result == opened, "Expected open={opened}, got {result}");
        }
        Ok(())
    }

    #[test]
    fn immediate_notification_actions_are_matched_in_order() -> anyhow::Result<()> {
        // Never claim the notification service or send alerts on the user's bus.
        let mut bus = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()?;
        let result = tauri::async_runtime::block_on(async {
            let mut address = String::new();
            let stdout = bus
                .stdout
                .take()
                .ok_or_else(|| anyhow::anyhow!("No session bus output"))?;
            BufReader::new(stdout).read_line(&mut address)?;
            tokio::time::timeout(Duration::from_secs(10), exercise(address.trim())).await?
        });
        let _ = bus.kill();
        bus.wait()?;
        result
    }
}
