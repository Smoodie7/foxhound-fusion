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
//! against the SHA-256 its author published (`scripts\get-mfg-unlocker.ps1`). The DLL is checked
//! again right before it is loaded, held open so that nothing can change it in between: a file
//! someone else put or changed there is fetched again or refused, never loaded. The layer keeps
//! asking Streamline how many frames the card can generate (`streamline.rs`, `FG_RAISE`), so
//! without the mod it stays at what the card gives.

use std::fs::File;
use std::io::Read;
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

/// The DLL's SHA-256 as the fetcher pins it (its `$module` line): written in one place only.
fn pinned() -> Option<[u8; 32]> {
    let line = FETCH.lines().find(|l| l.trim_start().starts_with("$module"))?;
    let hex = line.split('\'').nth(1)?.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let digit = |c: u8| (c as char).to_digit(16);
    let mut out = [0u8; 32];
    for (byte, pair) in out.iter_mut().zip(hex.chunks_exact(2)) {
        *byte = u8::try_from(digit(pair[0])? << 4 | digit(pair[1])?).ok()?;
    }
    Some(out)
}

/// SHA-256 of `bytes`, by Windows (bcrypt's one-call hash with its SHA-256 pseudo-handle).
fn sha256(bytes: &[u8]) -> Option<[u8; 32]> {
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptHash(
            algorithm: *mut core::ffi::c_void,
            secret: *const u8,
            secret_len: u32,
            input: *const u8,
            input_len: u32,
            output: *mut u8,
            output_len: u32,
        ) -> i32;
    }
    /// `BCRYPT_SHA256_ALG_HANDLE`.
    const SHA256: usize = 0x41;
    let len = u32::try_from(bytes.len()).ok()?;
    let mut out = [0u8; 32];
    // SAFETY: a pseudo-handle bcrypt defines; input and output buffers of the lengths given.
    let status = unsafe { BCryptHash(SHA256 as *mut _, std::ptr::null(), 0, bytes.as_ptr(), len, out.as_mut_ptr(), 32) };
    (status >= 0).then_some(out)
}

/// The DLL opened so that nothing may write, rename or delete it while it is held, if it is the
/// pinned file. `Err` says why not.
fn open_checked(dll: &Path) -> std::result::Result<File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    /// `FILE_SHARE_READ` alone: others may read it (the loader does), not change it.
    const SHARE_READ: u32 = 1;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .open(dll)
        .map_err(|e| format!("{} cannot be opened ({e})", dll.display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| format!("{} cannot be read ({e})", dll.display()))?;
    let want = pinned().ok_or("the pinned checksum is missing from the fetcher")?;
    match sha256(&bytes) {
        Some(got) if got == want => Ok(file),
        Some(_) => Err(format!("{} is not the pinned release", dll.display())),
        None => Err("Windows could not hash it".to_owned()),
    }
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

/// With the mod asked for: fetched where missing or not the pinned file, checked, then loaded. A
/// mod that cannot be had, is not the pinned file, or does not load leaves the run at the frame
/// generation the card gives, and says so.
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
    let held = match open_checked(&dll) {
        Ok(file) => file,
        Err(why) => {
            if dll.is_file() {
                println!("MFG Unlocker: {why}; downloading the pinned release again.");
            } else {
                println!("MFG Unlocker is asked for (Frame Generation past what the card gives) and not on this PC yet: downloading it.");
            }
            if let Err(e) = fetch(&to) {
                println!("{e:#}: frame generation stays at what the card gives.");
                return;
            }
            match open_checked(&dll) {
                Ok(file) => file,
                Err(why) => {
                    println!("MFG Unlocker not loaded: {why}. Frame generation stays at what the card gives.");
                    return;
                }
            }
        }
    };
    let wide: Vec<u16> = dll.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is a NUL-terminated path that outlives the call; the file is the checked one,
    // held open without write sharing until the loader has mapped it.
    let loaded = unsafe { LoadLibraryW(wide.as_ptr()) };
    drop(held);
    if loaded.is_null() {
        // SAFETY: a plain query of this thread's last error.
        let code = unsafe { GetLastError() };
        println!("MFG Unlocker did not load (Windows error {code}): frame generation stays at what the card gives.");
    } else {
        println!("MFG Unlocker loaded ({}). Backspace opens its menu.", dll.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pinned_checksum_is_read_from_the_fetcher() {
        let pin = pinned().expect("a pinned checksum");
        assert_eq!(pin[..4], [0xa9, 0xb1, 0xc0, 0x17]);
    }

    #[test]
    fn windows_hashes_as_sha256() {
        // FIPS 180-2's "abc".
        let abc = sha256(b"abc").expect("bcrypt");
        assert_eq!(abc[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(abc[28..], [0xf2, 0x00, 0x15, 0xad]);
    }
}
