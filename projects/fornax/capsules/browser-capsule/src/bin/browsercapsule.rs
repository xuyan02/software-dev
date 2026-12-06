use anyhow::{Context, Result};
use browser_capsule::{BrowserCapsule, Input};
use clap::{Parser, Subcommand};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Parser, Debug)]
#[command(name = "browsercapsule", about = "Try the browser-capsule library")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Create a capsule, navigate, screenshot/input, then close.
    Demo {
        #[arg(long, default_value = "https://example.com")]
        url: String,
        /// Image tag to create the capsule from (default: the library's default image).
        /// `install.sh --image <tag>` builds such a tag; this is the CLI entry point for it.
        #[arg(long)]
        image: Option<String>,
        /// Directory the two screenshots are written to (default: the OS temp directory).
        #[arg(long)]
        out_dir: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    match args.command {
        Command::Demo {
            url,
            image,
            out_dir,
        } => {
            let out_dir = out_dir.unwrap_or_else(std::env::temp_dir);
            let started = Instant::now();
            let capsule = match image {
                Some(image) => BrowserCapsule::create_with_image(&image).await?,
                None => BrowserCapsule::create().await?,
            };
            println!(
                "created in {:.2} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );

            capsule.navigate(&url).await?;
            println!("navigated to {url}");

            let shot = capsule.screenshot().await?;
            let before = write_screenshot(&out_dir, "browser-capsule-before", &shot)?;
            println!("before: {} ({} bytes)", before.display(), shot.len());

            capsule
                .input(Input::Click {
                    x: 640,
                    y: 400,
                    button: 1,
                })
                .await?;
            capsule
                .input(Input::Text {
                    text: "hello from browser-capsule".into(),
                })
                .await?;
            capsule
                .input(Input::Key {
                    key: "Return".into(),
                })
                .await?;
            println!("sent click + text + Return");

            let shot = capsule.screenshot().await?;
            let after = write_screenshot(&out_dir, "browser-capsule-after", &shot)?;
            println!("after:  {} ({} bytes)", after.display(), shot.len());

            capsule.close().await?;
            println!("browser capsule closed and removed");
        }
    }
    Ok(())
}

/// Write one screenshot under a name that cannot collide with an existing file.
///
/// The demo used to write `/tmp/NAME-before.png` with `fs::write`, which follows symlinks and
/// truncates: `/tmp` is shared by every user on the host, so another local account could
/// pre-create that predictable path as a link into a file of the current user and the demo would
/// overwrite it (and two concurrent demos would overwrite each other's screenshots). A unique name
/// plus `create_new` makes the write exclusive.
fn write_screenshot(dir: &Path, stem: &str, bytes: &[u8]) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    let path = dir.join(format!("{stem}-{}-{nanos}.png", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("create {}", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `install.sh --image <tag>` is only usable end to end if the demo can be pointed at
    /// that tag; this pins that the option exists and reaches the demo command.
    #[test]
    fn demo_accepts_an_image_tag() {
        let args = Args::try_parse_from(["browsercapsule", "demo", "--image", "localhost/bc:dev"])
            .expect("demo --image must parse");
        match args.command {
            Command::Demo { image, .. } => {
                assert_eq!(image.as_deref(), Some("localhost/bc:dev"));
            }
        }
    }

    #[test]
    fn demo_defaults_to_the_library_image() {
        let args = Args::try_parse_from(["browsercapsule", "demo"]).expect("demo must parse");
        match args.command {
            Command::Demo { image, .. } => assert_eq!(image, None),
        }
    }
}
