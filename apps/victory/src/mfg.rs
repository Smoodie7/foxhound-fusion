//! MFG Unlocker (github.com/dashdogy/MFG-Unlocker, someone else's MIT-licensed mod): DLSS Frame
//! Generation past what Streamline gives the card. NVIDIA gives the RTX 40 series 2x at most and the
//! RTX 20 and 30 series none; the mod answers for the card, so 3x and 4x run there too (its README:
//! DLSS MFG on RTX 50, 40, 30 and 20, fixed multipliers up to 6x). Not NVIDIA's, not supported by
//! NVIDIA or by this fork; the launcher asks for it (`VICTORY_MFG_UNLOCKER=1`) only where it is
//! needed: 3x or 4x on an RTX 20, 30 or 40, or 2x on an RTX 20 or 30.
//!
//! It is loaded into this process before the layer makes its device or loads Streamline, under its
//! own name from `%LOCALAPPDATA%\victory\mfg-unlocker` (nothing is renamed or put beside the game),
//! and fetched there first if it is missing: release v1.7.2 pinned, the zip and the DLL checked
//! against the SHA-256 its author published (`scripts\get-mfg-unlocker.ps1`). The layer keeps
//! asking Streamline how many frames the card can generate (`streamline.rs`, `FG_RAISE`), so
//! without the mod it stays at what the card gives.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// `scripts\get-mfg-unlocker.ps1`, run by Windows PowerShell.
const FETCH: &str = include_str!("../../../scripts/get-mfg-unlocker.ps1");

/// The mod's DLL, under its own name.
const DLL: &str = "MFGUnlocker.dll";

/// Whether the launcher asked for the mod.
fn asked() -> bool {
    std::env::var_os("VICTORY_MFG_UNLOCKER").is_some_and(|v| v == "1")
}

/// `%LOCALAPPDATA%\victory\mfg-unlocker`.
fn home() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("victory").join("mfg-unlocker"))
}

/// Runs the fetcher into `to`.
fn fetch(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-mfg-unlocker.ps1");
    std::fs::write(&script, FETCH).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(status.success() && to.join(DLL).is_file(), "MFG Unlocker did not arrive (see above)");
    Ok(())
}

/// `victory get-mfg`: fetches the mod (the launcher's Frame Generation 3x or 4x turns it on).
pub fn get() -> Result<()> {
    let to = home().context("no LOCALAPPDATA")?;
    fetch(&to)?;
    println!("MFG Unlocker is in {}. The launcher loads it with Frame Generation 3x or 4x.", to.display());
    Ok(())
}

/// With the mod asked for: fetched where missing, then loaded. A mod that cannot be had or does not
/// load leaves the run at the frame generation the card gives, and says so.
pub fn load() {
    use std::os::windows::ffi::OsStrExt;
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut core::ffi::c_void;
        fn GetLastError() -> u32;
    }
    if !asked() {
        return;
    }
    let Some(to) = home() else { return };
    let dll = to.join(DLL);
    if !dll.is_file() {
        println!("MFG Unlocker is asked for (Frame Generation past what the card gives) and not on this PC yet: downloading it.");
        if let Err(e) = fetch(&to) {
            println!("{e:#}: frame generation stays at what the card gives.");
            return;
        }
    }
    let wide: Vec<u16> = dll.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is a NUL-terminated path that outlives the call.
    if unsafe { LoadLibraryW(wide.as_ptr()) }.is_null() {
        // SAFETY: a plain query of this thread's last error.
        let code = unsafe { GetLastError() };
        println!("MFG Unlocker did not load (Windows error {code}): frame generation stays at what the card gives.");
    } else {
        println!("MFG Unlocker loaded ({}). Backspace opens its menu.", dll.display());
    }
}
