//! The browser prowl drives: one Chrome for Testing build, named here and downloaded the first
//! time it is needed into prowl's home folder. The zip is checked against the SHA-256 written
//! here before anything is unpacked.

use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// The version prowl is measured against; `DEVELOPMENT.md` says how to move to a new one.
pub const CHROME: &str = "159.0.8154.112";

/// A Chrome for Testing download: its platform name, the SHA-256 of its zip, and the
/// executable's path inside the zip.
type Build = (&'static str, &'static str, &'static str);

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const BUILD: Option<Build> = Some((
    "linux64",
    "6b10f4a9d82f26bff4c2ad4884f3ff955245de7cd8c9ec0745eee485fdd2f4eb",
    "chrome-linux64/chrome",
));
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const BUILD: Option<Build> = Some((
    "linux-arm64",
    "e843c235a8544e90d5db31d8113d49b3cffc40e57e3701280791a455c2994b5d",
    "chrome-linux-arm64/chrome",
));
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const BUILD: Option<Build> = Some((
    "mac-arm64",
    "5e17989f49537c43cc79c976d395f59fdae24d3e5c819922fd7ead662d9ad743",
    "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
));
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const BUILD: Option<Build> = Some((
    "mac-x64",
    "01d22a50096e9d46979845ec0b71ae54c2bc13334a474575ef7c7bd3f6c3a2dd",
    "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
));
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const BUILD: Option<Build> = Some((
    "win64",
    "15213afbf51b58d415731ad42d53fac7e2151b534c4325c2b14c5899e9ca9f31",
    "chrome-win64/chrome.exe",
));
#[cfg(not(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(
        target_os = "macos",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64"),
)))]
const BUILD: Option<Build> = None;

/// A download that receives nothing for this long is stalled.
const IDLE: Duration = Duration::from_secs(30);

fn build() -> Result<Build, String> {
    BUILD.ok_or_else(|| {
        format!(
            "there is no Chrome for Testing build for this system ({} {}).",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })
}

/// prowl's home folder: `PROWL_HOME`, else `.prowl` in the user's home folder. It holds the
/// browser and the default profile and downloads folders.
pub fn home() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("PROWL_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let user = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(user)
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".prowl"))
        .ok_or_else(|| {
            "prowl cannot find your home folder: set PROWL_HOME to a folder it can write.".into()
        })
}

/// The folder one Chrome for Testing version is unpacked into.
fn folder() -> Result<PathBuf, String> {
    Ok(home()?.join(format!("chrome-{CHROME}")))
}

/// The browser's executable, when it is downloaded already.
pub fn installed() -> Option<PathBuf> {
    let (_, _, executable) = BUILD?;
    let path = folder().ok()?.join(executable);
    path.is_file().then_some(path)
}

/// One download at a time in this process: tasks that need the browser together wait for
/// the first one's download instead of writing the same staging files.
static DOWNLOAD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The browser's executable, downloaded and unpacked first when it is missing.
pub async fn chrome() -> Result<PathBuf, String> {
    let (platform, sha256, executable) = build()?;
    if let Some(path) = installed() {
        return Ok(path);
    }
    let _only = DOWNLOAD.lock().await;
    if let Some(path) = installed() {
        return Ok(path);
    }
    let destination = folder()?;
    let home = destination.parent().unwrap_or(&destination).to_path_buf();
    std::fs::create_dir_all(&home)
        .map_err(|e| format!("could not create {}: {e}", home.display()))?;
    eprintln!(
        "prowl: downloading Chrome for Testing {CHROME} to {} (209 MB, once)",
        destination.display()
    );
    // Staging names carry the process id: two prowls downloading at once never share a file.
    let pid = std::process::id();
    let zip = home.join(format!("chrome-{CHROME}.zip.tmp-{pid}"));
    let staging = home.join(format!("chrome-{CHROME}.tmp-{pid}"));
    let url = format!(
        "https://storage.googleapis.com/chrome-for-testing-public/{CHROME}/{platform}/chrome-{platform}.zip"
    );
    let downloaded = download(&url, sha256, &zip).await;
    let unpacked = match downloaded {
        Ok(()) => {
            let (zip, staging, destination) = (zip.clone(), staging, destination.clone());
            // 200 MB of inflating would stall every other task on this thread.
            tokio::task::spawn_blocking(move || {
                let _ = std::fs::remove_dir_all(&staging);
                let result = unpack(&zip, &staging)
                    .and_then(|()| check(&staging, executable))
                    .and_then(|()| place(&staging, &destination, executable));
                let _ = std::fs::remove_dir_all(&staging);
                result
            })
            .await
            .unwrap_or_else(|e| Err(format!("could not unpack Chrome for Testing: {e}")))
        }
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_file(&zip);
    unpacked?;
    eprintln!("prowl: Chrome for Testing {CHROME} is ready");
    Ok(destination.join(executable))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Streams `url` into `file` while hashing it, and checks it against `sha256`: the zip is
/// 200 MB, too much to hold in memory.
async fn download(url: &str, sha256: &str, file: &Path) -> Result<(), String> {
    let failed = |why: String| format!("could not download {url}: {why}");
    let client = reqwest::Client::builder()
        .connect_timeout(IDLE)
        .user_agent(concat!("prowl/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| failed(e.to_string()))?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|e| failed(e.to_string()))?;
    if !response.status().is_success() {
        return Err(failed(format!("HTTP {}", response.status().as_u16())));
    }
    let wrote = |e: std::io::Error| format!("could not write {}: {e}", file.display());
    let mut out = std::io::BufWriter::new(std::fs::File::create(file).map_err(wrote)?);
    let mut digest = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    loop {
        match tokio::time::timeout(IDLE, response.chunk()).await {
            Err(_) => return Err(failed(format!("no data for {} s", IDLE.as_secs()))),
            Ok(Err(e)) => return Err(failed(e.to_string())),
            Ok(Ok(None)) => break,
            Ok(Ok(Some(chunk))) => {
                digest.update(&chunk);
                out.write_all(&chunk).map_err(wrote)?;
            }
        }
    }
    out.flush().map_err(wrote)?;
    let actual = hex(digest.finish().as_ref());
    if actual != sha256 {
        return Err(format!(
            "{url} is not the file prowl expects (SHA-256 {actual}, expected {sha256}); nothing was installed."
        ));
    }
    Ok(())
}

/// Whether `target`, a link's target read from inside `dir` (both relative to the unpacked
/// folder), stays inside that folder.
fn stays_inside(dir: &Path, target: &Path) -> bool {
    let mut depth = dir.components().count();
    for part in target.components() {
        match part {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            _ => return false,
        }
    }
    true
}

/// Unpacks the zip into `dir`, keeping unix modes (chrome, chrome_crashpad_handler and the
/// other helpers must stay executable) and the links inside macOS's app frameworks. Entries
/// that would land outside `dir`, and links pointing outside it, are refused.
fn unpack(zip: &Path, dir: &Path) -> Result<(), String> {
    let bad = |e: zip::result::ZipError| format!("could not unpack Chrome for Testing: {e}");
    let io = |e: std::io::Error| format!("could not unpack Chrome for Testing: {e}");
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip).map_err(io)?).map_err(bad)?;
    std::fs::create_dir_all(dir).map_err(io)?;
    // Links come last, so no file is ever written through one.
    let mut links = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(bad)?;
        let Some(inner) = entry.enclosed_name() else {
            return Err(format!(
                "Chrome for Testing's zip has an entry outside its folder: {}",
                entry.name().unwrap_or_default()
            ));
        };
        let path = dir.join(&inner);
        if entry.is_dir() {
            std::fs::create_dir_all(&path).map_err(io)?;
        } else if entry.is_symlink() {
            let mut target = String::new();
            std::io::Read::read_to_string(&mut entry, &mut target).map_err(io)?;
            let parent = inner.parent().unwrap_or(Path::new(""));
            if !stays_inside(parent, Path::new(&target)) {
                return Err(format!(
                    "Chrome for Testing's zip has a link pointing outside its folder: {} -> {target}",
                    inner.display()
                ));
            }
            links.push((path, target));
        } else {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(io)?;
            }
            let mut file = std::fs::File::create(&path).map_err(io)?;
            std::io::copy(&mut entry, &mut file).map_err(io)?;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(mode & 0o755))
                    .map_err(io)?;
            }
        }
    }
    for (path, target) in links {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &path).map_err(io)?;
        #[cfg(not(unix))]
        return Err(format!(
            "Chrome for Testing's zip has a link, which this system cannot unpack: {} -> {target}",
            path.display()
        ));
    }
    Ok(())
}

fn check(dir: &Path, executable: &str) -> Result<(), String> {
    if dir.join(executable).is_file() {
        Ok(())
    } else {
        Err(format!("Chrome for Testing's zip has no {executable}."))
    }
}

/// Renames the unpacked folder over `destination` in one step, so a prowl starting at the
/// same time never sees a half-written browser. When another prowl got there first, its
/// browser stays; a leftover without the executable is replaced.
fn place(staging: &Path, destination: &Path, executable: &str) -> Result<(), String> {
    if std::fs::rename(staging, destination).is_ok() || destination.join(executable).is_file() {
        return Ok(());
    }
    let _ = std::fs::remove_dir_all(destination);
    std::fs::rename(staging, destination)
        .map_err(|e| format!("could not write {}: {e}", destination.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prowl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A zip with `files` (path, unix mode, body) and `links` (path, target).
    fn zip_of(path: &Path, files: &[(&str, u32, &[u8])], links: &[(&str, &str)]) {
        let mut writer = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, mode, body) in files {
            let options = SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(*mode);
            writer.start_file(*name, options).unwrap();
            writer.write_all(body).unwrap();
        }
        for (name, target) in links {
            writer
                .add_symlink(*name, *target, SimpleFileOptions::default())
                .unwrap();
        }
        writer.finish().unwrap();
    }

    /// macOS builds hold links inside their frameworks; Unix recreates them.
    #[cfg(unix)]
    #[test]
    fn unpacks_with_modes_and_links() {
        let dir = scratch("unpack");
        let zip = dir.join("chrome.zip");
        zip_of(
            &zip,
            &[
                ("chrome-linux64/chrome", 0o755, b"elf"),
                ("chrome-linux64/resources.pak", 0o644, b"pak"),
                ("chrome-linux64/Fw.framework/Versions/A/Fw", 0o755, b"lib"),
            ],
            &[("chrome-linux64/Fw.framework/Versions/Current", "A")],
        );
        let out = dir.join("out");
        unpack(&zip, &out).unwrap();
        check(&out, "chrome-linux64/chrome").unwrap();
        assert_eq!(
            std::fs::read(out.join("chrome-linux64/Fw.framework/Versions/Current/Fw")).unwrap(),
            b"lib"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                |p: &str| std::fs::metadata(out.join(p)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode("chrome-linux64/chrome"), 0o755);
            assert_eq!(mode("chrome-linux64/resources.pak"), 0o644);
            let link = out.join("chrome-linux64/Fw.framework/Versions/Current");
            assert_eq!(std::fs::read_link(link).unwrap(), Path::new("A"));
        }
        assert_eq!(
            check(&out, "chrome-linux64/missing").unwrap_err(),
            "Chrome for Testing's zip has no chrome-linux64/missing."
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Windows builds have no links: one in the zip is refused, not written as a file.
    #[cfg(windows)]
    #[test]
    fn refuses_links_on_windows() {
        let dir = scratch("windows-link");
        let zip = dir.join("chrome.zip");
        zip_of(
            &zip,
            &[("chrome-win64/chrome.exe", 0o755, b"MZ")],
            &[("chrome-win64/Current", "A")],
        );
        let error = unpack(&zip, &dir.join("out")).unwrap_err();
        assert!(error.contains("cannot unpack"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_entries_and_links_outside_the_folder() {
        let dir = scratch("escape");
        let zip = dir.join("chrome.zip");
        zip_of(&zip, &[("../evil", 0o644, b"x")], &[]);
        let error = unpack(&zip, &dir.join("out")).unwrap_err();
        assert!(error.contains("outside its folder"), "{error}");
        assert!(!dir.join("evil").exists());

        zip_of(&zip, &[], &[("chrome-linux64/a/link", "../../../etc")]);
        let error = unpack(&zip, &dir.join("out2")).unwrap_err();
        assert!(error.contains("link pointing outside"), "{error}");
        zip_of(&zip, &[], &[("chrome-linux64/link", "/etc/passwd")]);
        assert!(unpack(&zip, &dir.join("out3")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replaces_the_folder_in_one_step_and_leaves_no_staging_files() {
        let dir = scratch("place");
        let destination = dir.join(format!("chrome-{CHROME}"));
        // A leftover without the executable is replaced.
        std::fs::create_dir_all(destination.join("old")).unwrap();
        let staging = dir.join("staging");
        std::fs::create_dir_all(staging.join("chrome-linux64")).unwrap();
        std::fs::write(staging.join("chrome-linux64/chrome"), b"one").unwrap();
        place(&staging, &destination, "chrome-linux64/chrome").unwrap();
        assert!(!destination.join("old").exists());
        // A complete browser another prowl placed first stays.
        std::fs::create_dir_all(staging.join("chrome-linux64")).unwrap();
        std::fs::write(staging.join("chrome-linux64/chrome"), b"two").unwrap();
        place(&staging, &destination, "chrome-linux64/chrome").unwrap();
        let _ = std::fs::remove_dir_all(&staging);
        assert_eq!(
            std::fs::read(destination.join("chrome-linux64/chrome")).unwrap(),
            b"one"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
