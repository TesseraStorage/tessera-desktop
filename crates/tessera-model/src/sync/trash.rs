//! Move a local file to the OS trash, with a reserved staging folder fallback.

use std::fs;
use std::path::Path;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;

use super::paths::LOCAL_TRASH_DIR;

/// Recycle Bin API for a path. Directories must use DeleteDirectory.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn recycle_bin_method(is_dir: bool) -> &'static str {
    if is_dir {
        "DeleteDirectory"
    } else {
        "DeleteFile"
    }
}

pub fn move_local_to_trash(abs: &Path, root: &Path) -> std::io::Result<()> {
    if !abs.exists() {
        return Ok(());
    }
    if move_to_os_trash(abs).is_ok() {
        return Ok(());
    }
    move_to_staging_trash(abs, root)
}

fn move_to_os_trash(abs: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux_trash(abs)
    }
    #[cfg(target_os = "macos")]
    {
        macos_trash(abs)
    }
    #[cfg(windows)]
    {
        windows_trash(abs)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = abs;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "os trash unavailable",
        ))
    }
}

#[cfg(target_os = "linux")]
fn linux_trash(abs: &Path) -> std::io::Result<()> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no home"))?;
    let files = home.join(".local/share/Trash/files");
    let info = home.join(".local/share/Trash/info");
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;
    let base = abs
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing name"))?;
    let mut dest = files.join(base);
    let mut info_path = info.join(format!("{}.trashinfo", base.to_string_lossy()));
    for i in 1..10_000 {
        if !dest.exists() && !info_path.exists() {
            break;
        }
        let name = format!("{}.{}", base.to_string_lossy(), i);
        dest = files.join(&name);
        info_path = info.join(format!("{name}.trashinfo"));
    }
    let payload = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        abs.display(),
        chrono::Local::now().format("%Y-%m-%dT%H:%M:%S")
    );
    fs::write(&info_path, payload)?;
    if let Err(err) = fs::rename(abs, &dest) {
        let _ = fs::remove_file(&info_path);
        return Err(err);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_trash(abs: &Path) -> std::io::Result<()> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no home"))?;
    let trash = home.join(".Trash");
    fs::create_dir_all(&trash)?;
    let base = abs
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing name"))?;
    let mut dest = trash.join(base);
    for i in 1..10_000 {
        if !dest.exists() {
            break;
        }
        dest = trash.join(format!("{} {}", base.to_string_lossy(), i));
    }
    fs::rename(abs, dest)
}

#[cfg(windows)]
fn windows_trash(abs: &Path) -> std::io::Result<()> {
    // Recycle Bin via PowerShell keeps the implementation free of extra Win32
    // bindings. Failure falls through to the staging folder.
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let status = std::process::Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-Command",
            &{
                let method = recycle_bin_method(abs.is_dir());
                format!(
                    "Add-Type -AssemblyName Microsoft.VisualBasic; [Microsoft.VisualBasic.FileIO.FileSystem]::{method}('{}','OnlyErrorDialogs','SendToRecycleBin')",
                    abs.display().to_string().replace('\'', "''")
                )
            },
        ])
        .status()?;
    if status.success() && !abs.exists() {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            "recycle bin unavailable",
        ))
    }
}

fn move_to_staging_trash(abs: &Path, root: &Path) -> std::io::Result<()> {
    let rel = abs.strip_prefix(root).unwrap_or(abs.file_name().map(Path::new).unwrap_or(abs));
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let mut dest = root.join(LOCAL_TRASH_DIR).join(stamp.to_string()).join(rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if dest.exists() {
        dest = dest.with_file_name(format!(
            "{}-{}",
            dest.file_name().unwrap_or_default().to_string_lossy(),
            uuid_short()
        ));
    }
    if fs::rename(abs, &dest).is_err() {
        fs::copy(abs, &dest)?;
        fs::remove_file(abs)?;
    }
    Ok(())
}

fn uuid_short() -> String {
    format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0) % 0xffff)
}

#[cfg(test)]
mod tests {
    use super::recycle_bin_method;

    #[test]
    fn directories_use_delete_directory() {
        assert_eq!(recycle_bin_method(true), "DeleteDirectory");
        assert_eq!(recycle_bin_method(false), "DeleteFile");
    }
}
