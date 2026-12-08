//! Desktop integration on Linux, without an installer.
//!
//! GNOME (and other desktops) take an app's dock/top-bar icon from a
//! `.desktop` file whose name matches the window's app id. On startup we write
//! `myreader.desktop` and the icon into the user's data directory, pointing at
//! the binary that is currently running, so a plain `./myreader` shows up with
//! its icon and in "Open With" for PDFs. Files are only rewritten when their
//! contents change (e.g. the binary was moved).

use std::path::{Path, PathBuf};

const APP_ID: &str = "myreader";
const ICON_SVG: &str = include_str!("../packaging/linux/myreader.svg");
const DESKTOP_TEMPLATE: &str = include_str!("../packaging/linux/myreader.desktop");

/// Registers the running binary with the desktop. Failures are ignored: the
/// app works fine without it, just with a generic icon.
pub fn register() {
  if cfg!(target_os = "linux") {
    let _ = try_register();
  }
}

fn try_register() -> std::io::Result<()> {
  let Some(data) = data_home() else {
    return Ok(());
  };
  let exe = std::env::current_exe()?;

  // An absolute icon path avoids depending on icon-theme caches.
  let icon = data.join(APP_ID).join(format!("{APP_ID}.svg"));
  write_if_changed(&icon, ICON_SVG)?;

  let entry = desktop_entry(&exe, &icon);
  let desktop = data.join("applications").join(format!("{APP_ID}.desktop"));
  if write_if_changed(&desktop, &entry)? {
    // Refresh the "Open With" (MIME) cache in the background; best effort.
    let _ = std::process::Command::new("update-desktop-database")
      .arg(desktop.parent().unwrap_or(&data))
      .stdout(std::process::Stdio::null())
      .stderr(std::process::Stdio::null())
      .spawn();
  }
  Ok(())
}

fn desktop_entry(exe: &Path, icon: &Path) -> String {
  DESKTOP_TEMPLATE
    .lines()
    .map(|line| {
      if line.starts_with("Exec=") {
        format!("Exec={} %f", quote_exec(&exe.to_string_lossy()))
      } else if line.starts_with("Icon=") {
        format!("Icon={}", icon.display())
      } else {
        line.to_string()
      }
    })
    .collect::<Vec<_>>()
    .join("\n")
    + "\n"
}

/// Quotes a path for a desktop entry's `Exec` key (Desktop Entry spec):
/// inside double quotes, `"`, `` ` ``, `$` and `\` are backslash-escaped,
/// and `%` is doubled since it introduces field codes.
fn quote_exec(path: &str) -> String {
  let mut out = String::from("\"");
  for c in path.chars() {
    match c {
      '"' | '`' | '$' | '\\' => {
        out.push('\\');
        out.push(c);
      }
      '%' => out.push_str("%%"),
      _ => out.push(c),
    }
  }
  out.push('"');
  out
}

/// Writes `contents` unless the file already holds exactly that. Returns
/// whether it wrote.
fn write_if_changed(path: &Path, contents: &str) -> std::io::Result<bool> {
  if std::fs::read_to_string(path).is_ok_and(|old| old == contents) {
    return Ok(false);
  }
  if let Some(dir) = path.parent() {
    std::fs::create_dir_all(dir)?;
  }
  std::fs::write(path, contents)?;
  Ok(true)
}

fn data_home() -> Option<PathBuf> {
  std::env::var_os("XDG_DATA_HOME")
    .map(PathBuf::from)
    .filter(|p| p.is_absolute())
    .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn entry_points_at_running_binary_and_icon() {
    let entry = desktop_entry(
      Path::new("/opt/my apps/myreader"),
      Path::new("/h/.local/share/myreader/myreader.svg"),
    );
    assert!(entry.contains("Exec=\"/opt/my apps/myreader\" %f\n"));
    assert!(entry.contains("Icon=/h/.local/share/myreader/myreader.svg\n"));
    assert!(entry.contains("Name=MyReader\n"));
    assert!(entry.contains("MimeType=application/pdf;\n"));
  }

  #[test]
  fn quotes_special_characters() {
    assert_eq!(quote_exec("/a/b$c\"d%e"), "\"/a/b\\$c\\\"d%%e\"");
  }
}
