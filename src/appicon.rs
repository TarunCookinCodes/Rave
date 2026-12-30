//! Rave's app icon: the Rave logo tile (red square, white R with a lightning bolt),
//! pre-rendered at 256x256 RGBA in vendor/rave-logo-256.rgba from the brand artwork.

const SIZE: u32 = 256;
const RGBA: &[u8] = include_bytes!("../vendor/rave-logo-256.rgba");

pub fn rave_icon() -> Option<tao::window::Icon> {
    if RGBA.len() != (SIZE * SIZE * 4) as usize {
        return None;
    }
    tao::window::Icon::from_rgba(RGBA.to_vec(), SIZE, SIZE).ok()
}
