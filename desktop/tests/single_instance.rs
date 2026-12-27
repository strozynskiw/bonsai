#![cfg(target_os = "linux")]

use std::{env, process::Command, sync::mpsc, time::Duration};

use tauri::test::{mock_builder, mock_context, noop_assets};

const ROLE: &str = "BONSAI_TEST_SINGLE_INSTANCE_ROLE";
const NAME: &str = "org.bonsai.SingleInstanceTest";
const TEST: &str = "second_launch_forwards_arguments_and_exit_releases_the_name";

#[test]
fn second_launch_forwards_arguments_and_exit_releases_the_name() -> anyhow::Result<()> {
    let exe = env::current_exe()?;
    let Ok(role) = env::var(ROLE) else {
        // Bound both children and keep the real desktop bus out of the test.
        let output = Command::new("timeout")
            .args(["45", "dbus-run-session", "--"])
            .arg(exe)
            .args(["--exact", TEST, "--nocapture"])
            .env(ROLE, "primary")
            .output()?;
        anyhow::ensure!(output.status.success(), "{output:?}");
        return Ok(());
    };

    let (send, received) = mpsc::channel();
    let app = mock_builder()
        .plugin(
            tauri_plugin_single_instance::Builder::new()
                .dbus_id(NAME)
                .callback(move |_, args, cwd| send.send((args, cwd)).unwrap())
                .build(),
        )
        .build(mock_context(noop_assets()))?;
    // A successful secondary launch exits in the plugin, before this point.
    anyhow::ensure!(role != "secondary", "second instance started another app");
    if role == "replacement" {
        println!("replacement acquired the name");
        app.cleanup_before_exit();
        return Ok(());
    }

    let cwd = tempfile::Builder::new()
        .prefix("folder with spaces ")
        .tempdir()?;
    let launch = |role: &str| {
        Command::new(&exe)
            .args(["--exact", TEST, "--nocapture"])
            .current_dir(cwd.path())
            .env(ROLE, role)
            .output()
    };
    let second = launch("secondary")?;
    anyhow::ensure!(second.status.success(), "{second:?}");
    let (args, folder) = received.recv_timeout(Duration::from_secs(5))?;
    assert_eq!(&args[1..], ["--exact", TEST, "--nocapture"]);
    assert_eq!(std::path::Path::new(&folder), cwd.path().canonicalize()?);

    app.cleanup_before_exit();
    let replacement = launch("replacement")?;
    anyhow::ensure!(replacement.status.success(), "{replacement:?}");
    assert!(String::from_utf8_lossy(&replacement.stdout).contains("replacement acquired the name"));
    Ok(())
}
