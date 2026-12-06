//! Save one screenshot of `https://www.baidu.com` and close the capsule.
//!
//! The path is the argument (default `baidu.png`). It is written with `create_new`, like the
//! demo's screenshots (`src/bin/browsercapsule.rs`): the README recommends `/tmp/baidu.png`,
//! and `/tmp` is shared by every user on the host, so a predictable path there can be a file
//! another account pre-created - as a link into a file of the current user, for instance. An
//! existing path is refused instead of overwritten; name a fresh one.

use browser_capsule::BrowserCapsule;
use std::io::Write;
use std::time::Duration;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "baidu.png".to_string());

    let capsule = BrowserCapsule::create().await?;
    capsule.navigate("https://www.baidu.com").await?;

    // Baidu renders some content after readyState becomes complete.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let png = capsule.screenshot().await?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(&png)?;
    println!("saved {path} ({} bytes)", png.len());

    capsule.close().await?;
    Ok(())
}
