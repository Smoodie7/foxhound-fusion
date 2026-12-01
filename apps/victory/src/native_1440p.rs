//! A native 1440p-tall SDR display for the supported Series X retail image
//! (the supported build): the title presents at 3840x2160 on Series X, its
//! scene drawn smaller and scaled up by its own temporal pass. With a native
//! output asked for (`VICTORY_NATIVE_1440P=1` for 2560x1440,
//! `VICTORY_NATIVE_ULTRAWIDE=1` for 3440x1440, or `VICTORY_RENDER_1080P=1` for
//! a 1920x1080 scene scaled to 1440p). At 2560x1440, the video settings
//! retain the legacy 4K interface canvas and specify a 1440p output.
//! Ultrawide uses the patched SDR mode and Settings viewport instead.
//!
//! Ported from DexNom's fork (DexNom/VIctory, `apps/victory/src/native_1440p.rs`,
//! GPL-3.0-or-later), its native 1440p part only. Every field is checked
//! against the stock bytes first: another build is refused, not patched.

use anyhow::{Context, Result, ensure};
use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
use victory_hle::streamline::Mode;
use victory_loader::PreparedImage;

/// Whether `bytes` are the stock ones whose BLAKE3 hash (hex) is `hash`.
/// The stock bytes of each place patched are kept as their hash only: no
/// bytes of the title are in this repository.
fn same(bytes: &[u8], hash: &str) -> bool {
    blake3::hash(bytes).to_hex().as_str() == hash
}

pub(super) const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
pub(super) const WIDTH: u32 = 2560;
pub(super) const HEIGHT: u32 = 1440;
/// The 3440x1440 ultrawide output (`VICTORY_NATIVE_ULTRAWIDE=1`), the same
/// 1440p-tall profile a step wider. Height stays `HEIGHT`.
pub(super) const ULTRAWIDE_WIDTH: u32 = 3440;
const SDR_MODE: u32 = 0x0615_c100;
const STOCK_SDR_MODE: &str = "abfb5438d8153b6a0b8d08f33f4f0066e5383925b55aacc5f669131f3f51d4cf";
const UI_POOL: u32 = 0x0247_ad4a;
const STOCK_UI_POOL: &str = "092b2fd9854a87744a1283c450072b33fcee8713120f25e33a760e6e3c0a262c";
const TEMPORAL_SCALE: u32 = 0x028f_1e7e;
const UI_VIEWPORT_LOAD: u32 = 0x0580_48d4;
const STOCK_UI_VIEWPORT_LOAD: &str = "977fec47bc1ce1900aa670cbd98438e24f179b3aa5fb248d5f553a1801e26fd1";
const LEGACY_UI_WIDTH: u32 = 3840;
const LEGACY_UI_HEIGHT: u32 = 2160;
const SETTINGS_COPY: u32 = 0x01d7_0b98;
const STOCK_SETTINGS_COPY: &str = "9d8829e6720f7624fd7004b8905ccfd6e1d9c6610ec186100f8350e091344038";
const SETTINGS_COPY_LEN: usize = 11;
const SETTINGS_PADDING: u32 = 0x055f_f285;
const SETTINGS_PADDING_LEN: usize = 59;

/// The scene drawn for an output `width` tall `HEIGHT`: the full output, or
/// 1920x1080 with `render_1080p`, and its temporal scale of the output.
fn scene_for(width: u32, render_1080p: bool) -> (u32, u32, f32) {
    if render_1080p {
        (1920, 1080, 1920.0 / width as f32)
    } else {
        (width, HEIGHT, 1.0)
    }
}

/// Patches `image` for a `width`x1440 output; the scene is drawn at the full
/// output, or at 1920x1080 with `render_1080p`. `width` is `WIDTH` (2560) or
/// `ULTRAWIDE_WIDTH` (3440). Returns the scene's size.
pub(super) fn prepare(image: &mut PreparedImage, render_1080p: bool, width: u32) -> Result<(u32, u32)> {
    ensure!(
        image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "1440p output is only known for the retail build {RETAIL_BUILD}"
    );

    ensure!(same(field::<16>(image, SDR_MODE)?, STOCK_SDR_MODE), "unexpected Series X SDR mode");
    ensure!(same(field::<5>(image, UI_POOL)?, STOCK_UI_POOL), "unexpected Series X UI pool");
    ensure!(same(field::<8>(image, UI_VIEWPORT_LOAD)?, STOCK_UI_VIEWPORT_LOAD), "unexpected Settings viewport size load");
    ensure!(
        *field::<4>(image, TEMPORAL_SCALE)? == (2.0f32 / 3.0).to_le_bytes(),
        "unexpected Series X temporal scene scale"
    );

    let mut surfaces = ui_surface_bytes(width, HEIGHT)? * 2;
    if width == WIDTH {
        surfaces += ui_surface_bytes(LEGACY_UI_WIDTH, LEGACY_UI_HEIGHT)? * 2;
        prepare_legacy_ui(image)?;
    } else {
        let mode = field::<16>(image, SDR_MODE)?;
        mode[..4].copy_from_slice(&width.to_le_bytes());
        mode[4..8].copy_from_slice(&HEIGHT.to_le_bytes());
        let viewport = field::<8>(image, UI_VIEWPORT_LOAD)?;
        let displacement = (SDR_MODE as i32) - (UI_VIEWPORT_LOAD as i32 + 8);
        viewport[4..].copy_from_slice(&displacement.to_le_bytes());
    }

    let pool_size = u32::try_from(surfaces.next_multiple_of(2 << 20))?;
    field::<5>(image, UI_POOL)?[1..].copy_from_slice(&pool_size.to_le_bytes());

    let (render_width, render_height, render_scale) = scene_for(width, render_1080p);
    *field::<4>(image, TEMPORAL_SCALE)? = render_scale.to_le_bytes();
    Ok((render_width, render_height))
}

fn ui_surface_bytes(width: u32, height: u32) -> Result<u64> {
    let texture = Texture::new(&TextureDesc {
        dimension: Dimension::Tex2d,
        width,
        height,
        depth_or_array: 1,
        mips: 1,
        format: 28,
        samples: 1,
        swizzle: Swizzle::SW_64KB_D_X,
    })
    .map_err(|error| anyhow::anyhow!("UI surface layout for {width}x{height}: {error:?}"))?;
    Ok(texture.size.next_multiple_of(64 * 1024))
}

/// Keep all interface readers on the same legacy canvas through settings
/// copies. Adapted from Remorc-e's VIctory-NVIDIA PR #541 (GPL-3.0-or-later).
fn prepare_legacy_ui(image: &mut PreparedImage) -> Result<()> {
    ensure!(
        same(field::<SETTINGS_COPY_LEN>(image, SETTINGS_COPY)?, STOCK_SETTINGS_COPY),
        "unexpected video settings copy"
    );
    let padding = field::<SETTINGS_PADDING_LEN>(image, SETTINGS_PADDING)?;
    ensure!(padding.iter().all(|&byte| byte == 0xcc), "video settings padding is occupied");

    let pair = |width: u32, height: u32| ((u64::from(height) << 32) | u64::from(width)).to_le_bytes();
    let mut code = Vec::with_capacity(SETTINGS_PADDING_LEN);
    code.extend_from_slice(&[0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]); // Original settings store.
    code.extend_from_slice(&[0xc6, 0x86, 0x38, 0x06, 0, 0, 1]); // Legacy UI flag.
    code.extend_from_slice(&[0x48, 0xb8]); // Load the legacy layout size.
    code.extend_from_slice(&pair(LEGACY_UI_WIDTH, LEGACY_UI_HEIGHT));
    code.extend_from_slice(&[0x48, 0x89, 0x86, 0x3c, 0x06, 0, 0]);
    code.extend_from_slice(&[0x48, 0xb8]); // Load the 1440p output size.
    code.extend_from_slice(&pair(WIDTH, HEIGHT));
    code.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]);
    code.extend_from_slice(&[0xc5, 0xf8, 0x77]); // Original vzeroupper.
    let back = i64::from(SETTINGS_COPY) + SETTINGS_COPY_LEN as i64
        - (i64::from(SETTINGS_PADDING) + code.len() as i64 + 5);
    code.push(0xe9);
    code.extend_from_slice(&i32::try_from(back)?.to_le_bytes());
    ensure!(code.len() <= padding.len(), "video settings patch exceeds padding");
    padding[..code.len()].copy_from_slice(&code);

    let site = field::<SETTINGS_COPY_LEN>(image, SETTINGS_COPY)?;
    let jump = i32::try_from(i64::from(SETTINGS_PADDING) - (i64::from(SETTINGS_COPY) + 5))?;
    site.fill(0x90);
    site[0] = 0xe9;
    site[1..5].copy_from_slice(&jump.to_le_bytes());
    Ok(())
}

/// The title's renderer selection: renderer 6 (the title's own temporal
/// pass), or on Series S with the upscaler there the FidelityFX path, 7.
const RENDERER_SELECTION: u32 = 0x007e_9421;
const STOCK_RENDERER_SELECTION: &str = "f0633abf37df17124108b1e37be64645bd4b2412b0524c2f89334f22bd948464";
/// The FidelityFX path's render size: the console check's result (Series S)
/// is noted as the FidelityFX quality mode and picks the scaled branch,
/// whose scale multiplies the output size.
const UPSCALER_SIZING: u32 = 0x028e_f69a;
const STOCK_UPSCALER_SIZING: &str = "2ae2ac102d12ca003cb218413ef018e4dba68fc2003654a30c1743e13a820ffd";
/// The native branch's load of 1.0, and the scaled branch's of the scale.
const NATIVE_LOAD: u32 = 0x028e_f6a8;
const STOCK_NATIVE_LOAD: &str = "2579c24601d173b086a8136edf54ffd82720e6bf186f9139274bb09a45ddadf5";
const SCALED_LOAD: u32 = 0x028e_f6b2;
const STOCK_SCALED_LOAD: &str = "e218882c95d2e16163a409d55b3451519414eb87c4d6220785dc09852d4e14f4";
/// The scale the scaled branch loads (shared with other code: not written).
const UPSCALER_SCALE: u32 = 0x0615_d95c;

/// Makes the title render through its FidelityFX upscaler path (renderer 7,
/// as Series S does) with the scene at `mode`'s scale of the output, so that
/// DLSS can take its upscale dispatches over (`victory_hle::modules::fidelityfx`).
/// On Series X the stock title uses its own temporal pass instead and never
/// loads its upscaler. The FidelityFX quality mode the title notes is
/// `mode`'s; the temporal scene scale (the title's own pass, and
/// `prepare`'s 1440p patch) is set to the same scale, as the stock Series X
/// image pairs them (2/3 each). Every patched instruction is checked against
/// the stock bytes first; nothing is written if one differs.
///
/// From DexNom's fork (DexNom/VIctory, `apps/victory/src/native_1440p.rs`,
/// `prepare_fsr_4k`, GPL-3.0-or-later), there for a 4K output; kept here
/// with the 1440p one.
pub(super) fn prepare_upscaler(image: &mut PreparedImage, mode: Mode) -> Result<()> {
    ensure!(
        image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "the upscaler path is only known for the retail build {RETAIL_BUILD}"
    );
    ensure!(same(&field::<8>(image, RENDERER_SELECTION)?[..], STOCK_RENDERER_SELECTION), "unexpected renderer selection");
    ensure!(same(&field::<14>(image, UPSCALER_SIZING)?[..], STOCK_UPSCALER_SIZING), "unexpected upscaler render size selection");
    ensure!(same(&field::<10>(image, NATIVE_LOAD)?[..], STOCK_NATIVE_LOAD), "unexpected upscaler native scale load");
    ensure!(same(&field::<8>(image, SCALED_LOAD)?[..], STOCK_SCALED_LOAD), "unexpected upscaler scaled load");
    ensure!(*field::<4>(image, UPSCALER_SCALE)? == (2.0f32 / 3.0).to_le_bytes(), "unexpected upscaler scale");
    let temporal = f32::from_le_bytes(*field::<4>(image, TEMPORAL_SCALE)?);
    ensure!(
        temporal == 2.0 / 3.0 || temporal == 1.0,
        "unexpected temporal scene scale {temporal} (stock 2/3, or 1 with the 1440p output)"
    );
    // Renderer 7 every time it is asked (the console check has run).
    *field::<8>(image, RENDERER_SELECTION)? = [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90];
    // `mov eax, mode; mov [r14+0x90], eax; jmp scaled`.
    *field::<14>(image, UPSCALER_SIZING)? = [0xb8, mode.ffx_mode(), 0, 0, 0, 0x41, 0x89, 0x86, 0x90, 0, 0, 0, 0xeb, 0x0a];
    if mode != Mode::Quality {
        // The jump leaves the native branch unreached: its load's operand
        // becomes a literal of ours, which the scaled branch loads.
        let literal = NATIVE_LOAD + 4;
        *field::<4>(image, literal)? = mode.scale().to_le_bytes();
        let displacement = literal as i32 - (SCALED_LOAD as i32 + 8);
        *field::<4>(image, SCALED_LOAD + 4)? = displacement.to_le_bytes();
    }
    *field::<4>(image, TEMPORAL_SCALE)? = mode.scale().to_le_bytes();
    Ok(())
}

fn field<const N: usize>(image: &mut PreparedImage, rva: u32) -> Result<&mut [u8; N]> {
    let offset = image.info.rva_to_file_offset(rva).context("display profile field missing")? as usize;
    image
        .bytes
        .get_mut(offset..offset + N)
        .context("incomplete display profile field")?
        .try_into()
        .context("invalid display profile field length")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the retail executable named by `VICTORY_DISPLAY_PROFILE_TEST_IMAGE`
    /// (not part of the repository): check the legacy UI at 2560x1440
    /// and the existing display-mode patch at 3440x1440.
    #[test]
    fn patches_the_retail_image_for_1440p() {
        let Some(path) = std::env::var_os("VICTORY_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for (width, render_1080p, scene) in [
            (WIDTH, false, (2560, 1440)),
            (WIDTH, true, (1920, 1080)),
            (ULTRAWIDE_WIDTH, false, (3440, 1440)),
        ] {
            let mut image = victory_loader::prepare(&bytes).unwrap();
            assert_eq!(prepare(&mut image, render_1080p, width).unwrap(), scene);
            let mode = *field::<16>(&mut image, SDR_MODE).unwrap();
            let scale = f32::from_le_bytes(*field::<4>(&mut image, TEMPORAL_SCALE).unwrap());
            assert_eq!((width as f32 * scale) as u32, scene.0);
            let load = *field::<8>(&mut image, UI_VIEWPORT_LOAD).unwrap();
            let site = *field::<SETTINGS_COPY_LEN>(&mut image, SETTINGS_COPY).unwrap();
            if width == WIDTH {
                assert!(same(&mode, STOCK_SDR_MODE));
                assert!(same(&load, STOCK_UI_VIEWPORT_LOAD));
                assert_eq!(&field::<5>(&mut image, UI_POOL).unwrap()[1..], &0x05e0_0000u32.to_le_bytes());
                assert_eq!(site[0], 0xe9);
                let displacement = i32::from_le_bytes(site[1..5].try_into().unwrap());
                assert_eq!((SETTINGS_COPY + 5).wrapping_add_signed(displacement), SETTINGS_PADDING);
                let code = field::<SETTINGS_PADDING_LEN>(&mut image, SETTINGS_PADDING).unwrap();
                let dimensions = |at: usize| {
                    let width = u32::from_le_bytes(code[at..at + 4].try_into().unwrap());
                    let height = u32::from_le_bytes(code[at + 4..at + 8].try_into().unwrap());
                    (width, height)
                };
                assert_eq!(code[14], 1); // The legacy UI flag.
                assert_eq!(dimensions(17), (3840, 2160));
                assert_eq!(dimensions(34), (2560, 1440));
                let displacement = i32::from_le_bytes(code[53..57].try_into().unwrap());
                assert_eq!((SETTINGS_PADDING + 57).wrapping_add_signed(displacement), SETTINGS_COPY + SETTINGS_COPY_LEN as u32);
            } else {
                assert_eq!(mode[..4], width.to_le_bytes());
                assert_eq!(mode[4..8], HEIGHT.to_le_bytes());
                let displacement = i32::from_le_bytes(load[4..].try_into().unwrap());
                assert_eq!((UI_VIEWPORT_LOAD + 8).wrapping_add_signed(displacement), SDR_MODE);
                assert!(same(&site, STOCK_SETTINGS_COPY));
            }
            // Patched once, the image is no longer the stock one: refused.
            assert!(prepare(&mut image, render_1080p, width).is_err());
        }
    }

    /// The width-dependent scene/scale arithmetic, without the retail image:
    /// the full output at scale 1, and 1920x1080 at 1920/width.
    #[test]
    fn scene_and_scale_follow_the_width() {
        assert_eq!(scene_for(WIDTH, false), (2560, 1440, 1.0));
        assert_eq!(scene_for(WIDTH, true), (1920, 1080, 0.75));
        assert_eq!(scene_for(ULTRAWIDE_WIDTH, false), (3440, 1440, 1.0));
        let (w, h, scale) = scene_for(ULTRAWIDE_WIDTH, true);
        assert_eq!((w, h), (1920, 1080));
        assert!((scale - 1920.0 / 3440.0).abs() < 1e-6, "scale {scale}");
    }

    /// With the retail executable (as above): the upscaler path at each
    /// scale, alone (4K output) and after the 1440p patch; the scaled
    /// branch then loads the mode's scale and the noted mode is its
    /// FidelityFX mode.
    #[test]
    fn patches_the_upscaler_path() {
        let Some(path) = std::env::var_os("VICTORY_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for native in [false, true] {
            for mode in [Mode::Dlaa, Mode::Quality, Mode::Balanced, Mode::Performance, Mode::UltraPerformance] {
                let mut image = victory_loader::prepare(&bytes).unwrap();
                if native {
                    prepare(&mut image, false, WIDTH).unwrap();
                }
                prepare_upscaler(&mut image, mode).unwrap();
                assert_eq!(*field::<8>(&mut image, RENDERER_SELECTION).unwrap(), [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90]);
                let sizing = *field::<14>(&mut image, UPSCALER_SIZING).unwrap();
                assert_eq!(sizing[1], mode.ffx_mode());
                assert_eq!(sizing[12..], [0xeb, 0x0a]);
                // The jump lands on the scaled load.
                assert_eq!(UPSCALER_SIZING + 14 + 0x0a, SCALED_LOAD);
                let disp = i32::from_le_bytes(*field::<4>(&mut image, SCALED_LOAD + 4).unwrap());
                let loaded = (SCALED_LOAD + 8).wrapping_add_signed(disp);
                assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, loaded).unwrap()), mode.scale());
                assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, TEMPORAL_SCALE).unwrap()), mode.scale());
                // The shared constant stays as it was.
                assert_eq!(*field::<4>(&mut image, UPSCALER_SCALE).unwrap(), (2.0f32 / 3.0).to_le_bytes());
                // Patched once, refused.
                assert!(prepare_upscaler(&mut image, mode).is_err());
            }
        }
    }
}
