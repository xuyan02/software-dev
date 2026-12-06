use crate::{Error, Result};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::process::Command;

/// Bound on a control call: `connect`, `getprop`, `input`, `screencap`, `shell`. These
/// answer in well under a second; they only take long when the guest is wedged, and `adb`
/// waits for the remote end with no limit of its own (startup stuck in system_server, guest
/// OOM, KVM contention), so a deadline checked only *between* polls never expires and
/// `create()` keeps the container and its port mapping for ever.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Bound on installing an APK. On a software-GPU guest the first install runs dexopt for
/// tens to hundreds of MB and regularly exceeds [`CALL_TIMEOUT`]: a call bound that is right
/// for `getprop` is not a bound for `install`, and killing it only stops the host-side `adb`
/// client while the device keeps installing - the caller is told the install failed and the
/// app may still appear.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Bound on the calls `close()` makes: `emu kill` and `disconnect`. They have to give the
/// container back (memory, cpus, pids and the host port) even when the guest does not answer,
/// so they must not inherit [`CALL_TIMEOUT`] - a cleanup that waits a minute for a wedged
/// adb holds the container, and its port, for that minute.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

async fn run(args: &[&str], deadline: Duration) -> Result<std::process::Output> {
    // The deadline has to end the process, not only the wait: dropping the future
    // leaves the child running (`kill_on_drop` defaults to false), so every timed-out
    // call would keep an adb client alive against the same serial and the caller would
    // never see the host become quiet again.
    let call = Command::new("adb").args(args).kill_on_drop(true).output();
    match tokio::time::timeout(deadline, call).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(Error::Unavailable(format!("adb: {error}"))),
        // A timeout is its own outcome, not "not ready yet": the caller has to be able to
        // tell "the guest answered too slowly" from "the capsule is still starting".
        Err(_) => Err(Error::Timeout(format!(
            "adb {} did not answer within {deadline:?}",
            args.join(" ")
        ))),
    }
}

pub async fn connect(serial: &str) -> Result<()> {
    let output = run(&["connect", serial], CALL_TIMEOUT).await?;
    if !output.status.success() {
        return Err(Error::Backend(format!(
            "adb connect: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Poll `adb connect` until the emulator's adbd answers. The container entrypoint starts the
/// emulator, and qemu needs seconds before it listens on 5555 - and longer before the guest's
/// adbd accepts commands. One `adb connect` right after `podman start` therefore sees
/// `Connection refused`, which used to be taken as "the emulator is broken": the container was
/// removed and `create()` failed on every cold start. The connect belongs to the readiness
/// window, not before it.
pub async fn wait_for_device(serial: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match connect(serial).await {
            Ok(()) => return Ok(()),
            Err(Error::Unavailable(error)) => {
                // adb itself is missing or its server cannot start: polling cannot fix that.
                return Err(Error::Unavailable(error));
            }
            // `Error::Timeout` is retried: a guest that is still booting may answer the next
            // connect, and the window is bounded by `timeout`, not by the call bound.
            Err(_) => {}
        }
        if Instant::now() >= deadline {
            return Err(Error::NotReady(format!(
                "adb could not connect to {serial} within {timeout:?}"
            )));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

pub async fn wait_for_boot(serial: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match run(
            &["-s", serial, "shell", "getprop", "sys.boot_completed"],
            CALL_TIMEOUT,
        )
        .await
        {
            Ok(output) => {
                if output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "1"
                {
                    return Ok(());
                }
            }
            // The device or adbd is not ready yet: keep polling.
            Err(Error::NotReady(_)) => {}
            // A wedged guest may recover inside the boot window; the window itself is the
            // bound, so a slow `getprop` does not end the poll.
            Err(Error::Timeout(_)) => {}
            // adb is unavailable - a missing binary or a dead adb server. Retrying for the whole
            // boot window would report "did not finish booting" and throw away the container for
            // an environment problem the emulator has nothing to do with.
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Err(Error::NotReady(format!(
                "Android did not finish booting within {timeout:?}"
            )));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

pub async fn screenshot(serial: &str) -> Result<Vec<u8>> {
    let output = run(&["-s", serial, "exec-out", "screencap", "-p"], CALL_TIMEOUT).await?;
    if !output.status.success() {
        return Err(Error::Backend(format!(
            "screencap: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    if !output.stdout.starts_with(b"\x89PNG") {
        return Err(Error::Backend("screencap returned non-PNG data".into()));
    }
    Ok(output.stdout)
}

pub async fn tap(serial: &str, x: i32, y: i32) -> Result<()> {
    shell(serial, &format!("input tap {x} {y}")).await
}

pub async fn swipe(
    serial: &str,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    duration_ms: u32,
) -> Result<()> {
    shell(
        serial,
        &format!("input swipe {x1} {y1} {x2} {y2} {duration_ms}"),
    )
    .await
}

pub async fn text(serial: &str, text: &str) -> Result<()> {
    let quoted = quote_text(text)?;
    shell(serial, &format!("input text {quoted}")).await
}

pub async fn key(serial: &str, key: &str) -> Result<()> {
    let code = keycode(key).ok_or_else(|| Error::InvalidRequest(format!("unknown key {key}")))?;
    shell(serial, &format!("input keyevent {code}")).await
}

pub async fn install_apk(serial: &str, local: &Path) -> Result<()> {
    let path = local
        .to_str()
        .ok_or_else(|| Error::InvalidRequest("APK path is not UTF-8".into()))?;
    let output = run(&["-s", serial, "install", "-r", path], INSTALL_TIMEOUT).await?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() || !text.contains("Success") {
        return Err(Error::Backend(format!("adb install: {}", text.trim())));
    }
    Ok(())
}

pub async fn launch(serial: &str, package: &str) -> Result<()> {
    if package.is_empty()
        || !package.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '.' || character == '_'
        })
    {
        return Err(Error::InvalidRequest(format!(
            "invalid Android package name: {package}"
        )));
    }
    shell(
        serial,
        &format!("monkey -p {package} -c android.intent.category.LAUNCHER 1"),
    )
    .await
}

pub async fn emu_kill(serial: &str) -> Result<()> {
    run(&["-s", serial, "emu", "kill"], CLOSE_TIMEOUT).await?;
    Ok(())
}

pub async fn disconnect(serial: &str) -> Result<()> {
    run(&["disconnect", serial], CLOSE_TIMEOUT).await?;
    Ok(())
}

async fn shell(serial: &str, command: &str) -> Result<()> {
    let output = run(&["-s", serial, "shell", command], CALL_TIMEOUT).await?;
    if !output.status.success() {
        return Err(Error::Backend(format!(
            "adb shell {command}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

fn quote_text(text: &str) -> Result<String> {
    if text.contains('\n') || text.contains('\r') {
        return Err(Error::InvalidRequest(
            "Android input text only supports a single line".into(),
        ));
    }
    let encoded = text.replace(' ', "%s");
    Ok(format!("'{}'", encoded.replace('\'', "'\\''")))
}

fn keycode(key: &str) -> Option<i32> {
    let code = match key {
        "Home" => 3,
        "Back" => 4,
        "Call" => 5,
        "EndCall" => 6,
        "VolumeUp" => 24,
        "VolumeDown" => 25,
        "Power" => 26,
        "Camera" => 27,
        "Clear" => 28,
        "Tab" => 61,
        "Space" => 62,
        "Return" | "Enter" => 66,
        "Delete" | "Del" => 67,
        "Menu" => 82,
        "Search" => 84,
        "PageUp" => 92,
        "PageDown" => 93,
        "Escape" | "Esc" => 111,
        "Forward" => 125,
        "Up" | "DPadUp" | "ArrowUp" => 19,
        "Down" | "DPadDown" | "ArrowDown" => 20,
        "Left" | "DPadLeft" | "ArrowLeft" => 21,
        "Right" | "DPadRight" | "ArrowRight" => 22,
        "Center" | "DPadCenter" => 23,
        _ => return None,
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_text_for_adb_shell() {
        assert_eq!(quote_text("hello world").unwrap(), "'hello%sworld'");
        assert_eq!(quote_text("it's ok").unwrap(), "'it'\\''s%sok'");
        assert!(quote_text("a\nb").is_err());
    }

    #[test]
    fn maps_android_keys() {
        assert_eq!(keycode("Back"), Some(4));
        assert_eq!(keycode("Return"), Some(66));
        assert_eq!(keycode("ArrowUp"), Some(19));
        assert_eq!(keycode("NotAKey"), None);
    }
}
