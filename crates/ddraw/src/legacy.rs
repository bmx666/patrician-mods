//! Legacy render state (spec/ddraw.md §4): the values the old SGL state exports store and return. The D3D11 renderer
//! keeps them for the game; the core holds one [`RenderState`].

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderState {
    pub z_buffer_mode: u32,
    pub z_write_mode: u32,
    pub fog_mode: u32,
    pub backface_culling: u8,
    pub polygon_draw_mode: Option<u32>,
}

impl Default for RenderState {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderState {
    pub const fn new() -> Self {
        Self { z_buffer_mode: 0, z_write_mode: 0, fog_mode: 0, backface_culling: 0xff, polygon_draw_mode: None }
    }

    /// `sgl_SetZBufferMode`: low byte stored, previous low byte returned.
    pub fn set_z_buffer_mode(&mut self, mode: u32) -> u32 {
        let previous = self.z_buffer_mode;
        self.z_buffer_mode = mode & 0xff;
        previous & 0xff
    }

    /// `sgl_SetZWrite`: 0xb on, 0xc off; returns whether it was on.
    pub fn set_z_write(&mut self, enabled: i32) -> bool {
        let previous = self.z_write_mode == 0xb;
        self.z_write_mode = if enabled != 0 { 0xb } else { 0xc };
        previous
    }

    /// `sgl_EnableFog`: 7 on, 8 off; returns whether it was on.
    pub fn enable_fog(&mut self, enabled: i32) -> bool {
        let previous = self.fog_mode == 7;
        self.fog_mode = if enabled != 0 { 7 } else { 8 };
        previous
    }

    /// `sgl_EnableBackfaceCulling`: low byte stored; an unchanged byte returns `enabled` as passed, otherwise the
    /// previous byte.
    pub fn enable_backface_culling(&mut self, enabled: u32) -> u32 {
        let requested = enabled as u8;
        if requested == self.backface_culling {
            return enabled;
        }
        let previous = self.backface_culling as u32;
        self.backface_culling = requested;
        previous
    }

    /// `sgl_SetPolygonDrawMode`: only 0 and 1 are stored.
    pub fn set_polygon_draw_mode(&mut self, mode: i32) {
        if mode == 0 || mode == 1 {
            self.polygon_draw_mode = Some(mode as u32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        let mut state = RenderState::new();
        assert_eq!(state.set_z_buffer_mode(0x1234), 0);
        assert_eq!(state.set_z_buffer_mode(1), 0x34);

        assert!(!state.set_z_write(1));
        assert!(state.set_z_write(0));
        assert_eq!(state.z_write_mode, 0xc);

        assert!(!state.enable_fog(5));
        assert!(state.enable_fog(0));
        assert_eq!(state.fog_mode, 8);
    }

    #[test]
    fn backface_and_polygon() {
        let mut state = RenderState::default();
        assert_eq!(state.enable_backface_culling(0x1ff), 0x1ff);
        assert_eq!(state.enable_backface_culling(0x101), 0xff);
        assert_eq!(state.backface_culling, 1);

        state.set_polygon_draw_mode(2);
        assert_eq!(state.polygon_draw_mode, None);
        state.set_polygon_draw_mode(1);
        state.set_polygon_draw_mode(-1);
        assert_eq!(state.polygon_draw_mode, Some(1));
    }
}
