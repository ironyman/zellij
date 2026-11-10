//! With the `bundled_conpty` feature on Windows, fetches Microsoft's ConPTY (`conpty.dll` +
//! `OpenConsole.exe`) so `src/console_host_windows.rs` can embed it in the binary.
//!
//! The NuGet package is downloaded once into `<target dir>/conpty/` (shared by dev and release
//! builds) and checked against a pinned SHA-256. To build offline, point `ZELLIJ_CONPTY_NUPKG`
//! at a copy of the package.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const CONPTY_VERSION: &str = "1.25.260930003";
const CONPTY_NUPKG_SHA256: &str =
    "02b07b349af66d801159bdf9e440d4a1ce78bb951f37fc8609731665afdae7ee";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=ZELLIJ_CONPTY_NUPKG");
    if env::var_os("CARGO_FEATURE_BUNDLED_CONPTY").is_none()
        || env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
    {
        return;
    }
    let (runtime, openconsole_arch) = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => ("win-x64", "x64"),
        Ok("aarch64") => ("win-arm64", "arm64"),
        Ok("x86") => ("win-x86", "x86"),
        other => panic!(
            "bundled_conpty: no ConPTY build for target arch {:?}",
            other
        ),
    };
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let nupkg = match env::var_os("ZELLIJ_CONPTY_NUPKG") {
        Some(path) => PathBuf::from(path),
        None => download_nupkg(&cache_dir(&out_dir)),
    };
    let hash = sha256_file(&nupkg);
    if hash != CONPTY_NUPKG_SHA256 {
        panic!(
            "bundled_conpty: {} has SHA-256 {}, expected {} (ConPTY {})",
            nupkg.display(),
            hash,
            CONPTY_NUPKG_SHA256,
            CONPTY_VERSION
        );
    }

    let extract_dir = out_dir.join("conpty-package");
    let _ = fs::remove_dir_all(&extract_dir);
    fs::create_dir_all(&extract_dir).unwrap();
    let members = [
        format!("runtimes/{}/native/conpty.dll", runtime),
        format!("build/native/runtimes/{}/OpenConsole.exe", openconsole_arch),
    ];
    // Windows' tar.exe (bsdtar) extracts zip archives, which a .nupkg is.
    let status = Command::new(system32("tar.exe"))
        .arg("-xf")
        .arg(&nupkg)
        .arg("-C")
        .arg(&extract_dir)
        .args(&members)
        .status()
        .expect("bundled_conpty: failed to run tar.exe");
    assert!(
        status.success(),
        "bundled_conpty: extracting {} failed",
        nupkg.display()
    );
    for (member, name) in members.iter().zip(["conpty.dll", "OpenConsole.exe"]) {
        fs::copy(extract_dir.join(member), out_dir.join(name)).unwrap_or_else(|e| {
            panic!("bundled_conpty: {} missing from the package: {}", member, e)
        });
    }
    println!("cargo:rustc-env=ZELLIJ_CONPTY_VERSION={}", CONPTY_VERSION);
}

/// `<target dir>/conpty`, found from `OUT_DIR` (`<target dir>/[<triple>/]<profile>/build/<pkg>/out`).
fn cache_dir(out_dir: &Path) -> PathBuf {
    let profile_dir = out_dir.ancestors().nth(3).unwrap_or(out_dir);
    profile_dir.parent().unwrap_or(profile_dir).join("conpty")
}

fn download_nupkg(cache_dir: &Path) -> PathBuf {
    let file_name = format!("microsoft.windows.console.conpty.{}.nupkg", CONPTY_VERSION);
    let nupkg = cache_dir.join(&file_name);
    if nupkg.is_file() && sha256_file(&nupkg) == CONPTY_NUPKG_SHA256 {
        return nupkg;
    }
    fs::create_dir_all(cache_dir).unwrap();
    let partial = cache_dir.join(format!("{}.{}.partial", file_name, std::process::id()));
    let url = format!(
        "https://api.nuget.org/v3-flatcontainer/microsoft.windows.console.conpty/{}/{}",
        CONPTY_VERSION, file_name
    );
    println!("cargo:warning=bundled_conpty: downloading {}", url);
    let status = Command::new(system32("curl.exe"))
        .args(["-fsSL", "--retry", "3", "-o"])
        .arg(&partial)
        .arg(&url)
        .status()
        .expect("bundled_conpty: failed to run curl.exe");
    if !status.success() {
        let _ = fs::remove_file(&partial);
        panic!(
            "bundled_conpty: downloading {} failed (set ZELLIJ_CONPTY_NUPKG to build offline)",
            url
        );
    }
    fs::rename(&partial, &nupkg).unwrap();
    nupkg
}

/// The Windows copy of a tool, so eg. Git Bash's GNU tar (no zip support) isn't picked up.
fn system32(exe: &str) -> PathBuf {
    let root = env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    Path::new(&root).join("System32").join(exe)
}

fn sha256_file(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let bytes = fs::read(path)
        .unwrap_or_else(|e| panic!("bundled_conpty: reading {}: {}", path.display(), e));
    Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}
