//! Byte layouts of surfaces by format.

use windows::Win32::Graphics::Direct3D9::{
    D3DFMT_A1R5G5B5, D3DFMT_A2B10G10R10, D3DFMT_A2W10V10U10, D3DFMT_A4L4, D3DFMT_A4R4G4B4, D3DFMT_A8, D3DFMT_A8L8,
    D3DFMT_A8P8, D3DFMT_A8R3G3B2, D3DFMT_A8R8G8B8, D3DFMT_D15S1, D3DFMT_D16, D3DFMT_D16_LOCKABLE, D3DFMT_D24S8,
    D3DFMT_D24X4S4, D3DFMT_D24X8, D3DFMT_D32, D3DFMT_DXT1, D3DFMT_DXT2, D3DFMT_DXT3, D3DFMT_DXT4, D3DFMT_DXT5,
    D3DFMT_G16R16, D3DFMT_L6V5U5, D3DFMT_L8, D3DFMT_P8, D3DFMT_Q8W8V8U8, D3DFMT_R3G3B2, D3DFMT_R5G6B5, D3DFMT_R8G8B8,
    D3DFMT_UYVY, D3DFMT_V8U8, D3DFMT_V16U16, D3DFMT_X1R5G5B5, D3DFMT_X4R4G4B4, D3DFMT_X8L8V8U8, D3DFMT_X8R8G8B8,
    D3DFMT_YUY2, D3DFORMAT,
};

/// The number of bytes per pixel of `format`. Covers every Direct3D 8 format that Direct3D 9 still has (i.e. all except `W11V11U10`).
/// Returns `None` for any other format and for block-compressed formats.
pub(crate) const fn bytes_per_pixel(format: D3DFORMAT) -> Option<u32> {
    match format {
        D3DFMT_A8R8G8B8 | D3DFMT_X8R8G8B8 | D3DFMT_X8L8V8U8 | D3DFMT_Q8W8V8U8 | D3DFMT_V16U16 | D3DFMT_A2B10G10R10
        | D3DFMT_G16R16 | D3DFMT_A2W10V10U10 | D3DFMT_D24S8 | D3DFMT_D24X8 | D3DFMT_D24X4S4 | D3DFMT_D32 => Some(4),
        D3DFMT_R8G8B8 => Some(3),
        D3DFMT_R5G6B5 | D3DFMT_X1R5G5B5 | D3DFMT_A1R5G5B5 | D3DFMT_A4R4G4B4 | D3DFMT_X4R4G4B4 | D3DFMT_A8R3G3B2
        | D3DFMT_A8L8 | D3DFMT_A8P8 | D3DFMT_V8U8 | D3DFMT_L6V5U5 | D3DFMT_UYVY | D3DFMT_YUY2 | D3DFMT_D16
        | D3DFMT_D16_LOCKABLE | D3DFMT_D15S1 => Some(2),
        D3DFMT_R3G3B2 | D3DFMT_A8 | D3DFMT_P8 | D3DFMT_L8 | D3DFMT_A4L4 => Some(1),
        _ => None,
    }
}

/// The layout of a surface level as rows of bytes. Rows are one pitch apart in a locked surface.
/// For block-compressed formats, a row is a row of 4x4 blocks, with partial blocks counted as whole ones.
pub(crate) struct Layout {
    pub(super) rows: u32,
    pub(super) row_bytes: u32,
}

impl Layout {
    /// The layout of a `width` by `height` level of `format`. Returns `None` if the format's layout is unknown.
    pub(crate) fn new(format: D3DFORMAT, width: u32, height: u32) -> Option<Self> {
        let (side, block) = match format {
            D3DFMT_DXT1 => (4, 8),
            D3DFMT_DXT2 | D3DFMT_DXT3 | D3DFMT_DXT4 | D3DFMT_DXT5 => (4, 16),
            // An uncompressed pixel is a 1x1 block.
            _ => (1, bytes_per_pixel(format)?),
        };
        Some(Self {
            rows: height.div_ceil(side),
            row_bytes: width.div_ceil(side).saturating_mul(block),
        })
    }

    /// The size of the level in bytes. Excludes any padding between rows.
    pub(crate) const fn bytes(self) -> u32 {
        self.rows.saturating_mul(self.row_bytes)
    }
}
