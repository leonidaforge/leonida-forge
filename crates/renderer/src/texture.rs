//! GPU texture creation, including a CPU fallback for block-compressed data
//! when the adapter cannot sample the format directly.

use lforge_scene::{Texture, TextureFormat};

use crate::Error;

pub(crate) struct GpuTexture {
    pub(crate) view: wgpu::TextureView,
}

/// Whether the adapter can sample the block-compressed format directly.
fn compressed_supported(format: TextureFormat, features: wgpu::Features) -> bool {
    if !format.is_compressed() {
        return true;
    }
    features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
}

pub(crate) fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &Texture,
) -> Result<GpuTexture, Error> {
    texture
        .validate()
        .map_err(|reason| Error::Texture(format!("{}: {reason}", texture.name)))?;
    check_device(device, texture)?;
    if compressed_supported(texture.format, device.features())
        && compressed_aligned(texture.format, texture.width, texture.height)
    {
        upload_compressed(device, queue, texture)
    } else {
        upload_decoded(device, queue, texture)
    }
}

/// Refuses a level whose dimensions the device cannot hold. The size in bytes
/// is not a device texture limit: a level larger than one staging buffer is
/// uploaded in bands, so only the destination's dimensions decide.
fn check_device(device: &wgpu::Device, texture: &Texture) -> Result<(), Error> {
    let limits = device.limits();
    if texture.width > limits.max_texture_dimension_2d
        || texture.height > limits.max_texture_dimension_2d
    {
        return Err(Error::Texture(format!(
            "{}: {} x {} exceeds the device texture limit of {}",
            texture.name, texture.width, texture.height, limits.max_texture_dimension_2d
        )));
    }
    Ok(())
}

/// WebGPU requires a block-compressed texture's dimensions to be whole block
/// multiples. A valid source texture may have a smaller logical size; it is
/// decoded to RGBA8 at the logical dimensions instead of being rejected or
/// padded, so UVs still address the full image.
fn compressed_aligned(format: TextureFormat, width: u32, height: u32) -> bool {
    if !format.is_compressed() {
        return true;
    }
    width.is_multiple_of(4) && height.is_multiple_of(4)
}

fn wgpu_format(format: TextureFormat) -> wgpu::TextureFormat {
    match format {
        TextureFormat::Rgba8Unorm => wgpu::TextureFormat::Rgba8Unorm,
        TextureFormat::Rgba8UnormSrgb => wgpu::TextureFormat::Rgba8UnormSrgb,
        TextureFormat::Bgra8Unorm => wgpu::TextureFormat::Bgra8Unorm,
        TextureFormat::Bgra8UnormSrgb => wgpu::TextureFormat::Bgra8UnormSrgb,
        TextureFormat::R8Unorm => wgpu::TextureFormat::R8Unorm,
        TextureFormat::Rg8Unorm => wgpu::TextureFormat::Rg8Unorm,
        TextureFormat::R16Unorm => wgpu::TextureFormat::R16Unorm,
        TextureFormat::Rgba16Unorm => wgpu::TextureFormat::Rgba16Unorm,
        TextureFormat::R16Float => wgpu::TextureFormat::R16Float,
        TextureFormat::Rgba16Float => wgpu::TextureFormat::Rgba16Float,
        TextureFormat::R32Float => wgpu::TextureFormat::R32Float,
        TextureFormat::Rgb10a2Unorm => wgpu::TextureFormat::Rgb10a2Unorm,
        TextureFormat::Bc1Unorm => wgpu::TextureFormat::Bc1RgbaUnorm,
        TextureFormat::Bc1UnormSrgb => wgpu::TextureFormat::Bc1RgbaUnormSrgb,
        TextureFormat::Bc3Unorm => wgpu::TextureFormat::Bc3RgbaUnorm,
        TextureFormat::Bc3UnormSrgb => wgpu::TextureFormat::Bc3RgbaUnormSrgb,
        TextureFormat::Bc4Unorm => wgpu::TextureFormat::Bc4RUnorm,
        TextureFormat::Bc5Unorm => wgpu::TextureFormat::Bc5RgUnorm,
        TextureFormat::Bc6hUf16 => wgpu::TextureFormat::Bc6hRgbUfloat,
        TextureFormat::Bc7Unorm => wgpu::TextureFormat::Bc7RgbaUnorm,
        TextureFormat::Bc7UnormSrgb => wgpu::TextureFormat::Bc7RgbaUnormSrgb,
    }
}

fn create_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    data: &[u8],
) -> Result<GpuTexture, Error> {
    upload_with_chunk(
        device,
        queue,
        label,
        width,
        height,
        format,
        data,
        DEFAULT_UPLOAD_CHUNK,
    )
}

/// Bytes one staging write may hold. It bounds a temporary allocation, not the
/// destination: a texture larger than this is uploaded in bands. The device's
/// own buffer limit is the hard ceiling.
const DEFAULT_UPLOAD_CHUNK: u64 = 32 << 20;

/// The staging band layout of one texture level: `(first block row, block
/// rows)` per write. Every band fits `chunk` bytes and contains whole block
/// rows, which is what a compressed texture copy requires.
fn plan_bands(bytes_per_row: u64, block_rows: u32, chunk: u64) -> Vec<(u32, u32)> {
    let mut bands = Vec::new();
    if block_rows == 0 {
        return bands;
    }
    let per_band = chunk.checked_div(bytes_per_row).map_or(block_rows, |rows| {
        rows.clamp(1, u64::from(block_rows)) as u32
    });
    let mut row = 0;
    while row < block_rows {
        let rows = per_band.min(block_rows - row);
        bands.push((row, rows));
        row += rows;
    }
    bands
}

#[allow(clippy::too_many_arguments)]
fn upload_with_chunk(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    data: &[u8],
    chunk: u64,
) -> Result<GpuTexture, Error> {
    let (block_width, block_height) = format.block_dimensions();
    let block_bytes = format
        .block_copy_size(None)
        .ok_or_else(|| Error::Texture(format!("{label}: {format:?} has no copyable block")))?;
    let blocks_x = width.div_ceil(block_width);
    let block_rows = height.div_ceil(block_height);
    let bytes_per_row = u64::from(blocks_x) * u64::from(block_bytes);
    let needed = bytes_per_row * u64::from(block_rows);
    if u64::try_from(data.len()).unwrap_or(u64::MAX) != needed {
        return Err(Error::Texture(format!(
            "{label}: {width} x {height} {format:?} needs {needed} bytes but holds {}",
            data.len()
        )));
    }
    let chunk = chunk.min(device.limits().max_buffer_size).max(1);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            // Readback keeps the upload verifiable; the flag costs nothing on
            // adapters that already allow it.
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    for (first_row, rows) in plan_bands(bytes_per_row, block_rows, chunk) {
        let start = (u64::from(first_row) * bytes_per_row) as usize;
        let len = (u64::from(rows) * bytes_per_row) as usize;
        let texel_height =
            (u64::from(rows) * u64::from(block_height)).min(u64::from(height)) as u32;
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: first_row * block_height,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            &data[start..start + len],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                // The source rows are tightly packed; `write_texture` needs an
                // explicit pitch whenever more than one row is copied.
                bytes_per_row: Some(bytes_per_row as u32),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width,
                height: texel_height,
                depth_or_array_layers: 1,
            },
        );
    }
    Ok(GpuTexture {
        view: texture.create_view(&Default::default()),
    })
}

fn upload_compressed(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &Texture,
) -> Result<GpuTexture, Error> {
    let format = wgpu_format(texture.format);
    create_texture(
        device,
        queue,
        &texture.name,
        texture.width,
        texture.height,
        format,
        &texture.data,
    )
}

/// Expands block-compressed data to RGBA8 for adapters without BC support.
///
/// The 4 x 4 block decoder is `bcdec_rs`, the same crate `lforge-texture`
/// uses. This loop stays local because it consumes a GPU-ready
/// [`lforge_scene::Texture`] and applies the BC5 normal-map Z interpretation;
/// `lforge-texture` owns source reconstruction and image visualization, and
/// the renderer must not depend on the RAGE parsers.
fn decode_rgba8(texture: &Texture, max_edge: u32) -> Result<Vec<u8>, Error> {
    let (width, height) = (texture.width as usize, texture.height as usize);
    if width == 0 || height == 0 || width > max_edge as usize || height > max_edge as usize {
        return Err(Error::Texture(format!(
            "{}: unsupported decode size {width}x{height} for this device",
            texture.name
        )));
    }
    let rgba = match texture.format {
        TextureFormat::Bc1Unorm | TextureFormat::Bc1UnormSrgb => {
            decode_blocks(texture, 8, Channels::Rgba, |block, out| {
                bcdec_rs::bc1(block, out, 16)
            })?
        }
        TextureFormat::Bc3Unorm | TextureFormat::Bc3UnormSrgb => {
            decode_blocks(texture, 16, Channels::Rgba, |block, out| {
                bcdec_rs::bc3(block, out, 16)
            })?
        }
        TextureFormat::Bc4Unorm => decode_blocks(texture, 8, Channels::Red, |block, out| {
            bcdec_rs::bc4(block, out, 4, false)
        })?,
        TextureFormat::Bc5Unorm => decode_blocks(texture, 16, Channels::RedGreen, |block, out| {
            bcdec_rs::bc5(block, out, 8, false)
        })?,
        TextureFormat::Bc6hUf16 => decode_bc6h(texture)?,
        TextureFormat::Bc7Unorm | TextureFormat::Bc7UnormSrgb => {
            decode_blocks(texture, 16, Channels::Rgba, |block, out| {
                bcdec_rs::bc7(block, out, 16)
            })?
        }
        other => {
            return Err(Error::Texture(format!(
                "{}: no decoder for {other:?}",
                texture.name
            )));
        }
    };
    Ok(rgba)
}

#[derive(Clone, Copy)]
enum Channels {
    Red,
    RedGreen,
    Rgba,
}

impl Channels {
    fn byte_len(self) -> usize {
        match self {
            Channels::Red => 1,
            Channels::RedGreen => 2,
            Channels::Rgba => 4,
        }
    }
}

fn decode_blocks(
    texture: &Texture,
    block_len: usize,
    channels: Channels,
    decode: impl Fn(&[u8], &mut [u8]),
) -> Result<Vec<u8>, Error> {
    let width = texture.width as usize;
    let height = texture.height as usize;
    let blocks_x = width.div_ceil(4);
    let blocks_y = height.div_ceil(4);
    let need = blocks_x * blocks_y * block_len;
    if texture.data.len() < need {
        return Err(Error::Texture(format!(
            "{}: the compressed level needs {need} bytes but holds {}",
            texture.name,
            texture.data.len()
        )));
    }
    let mut rgba = vec![0u8; width * height * 4];
    let stride = channels.byte_len();
    let mut block = vec![0u8; 16 * stride];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let at = (by * blocks_x + bx) * block_len;
            decode(&texture.data[at..at + block_len], &mut block);
            for i in 0..16 {
                let x = bx * 4 + i % 4;
                let y = by * 4 + i / 4;
                if x >= width || y >= height {
                    continue;
                }
                let source = i * stride;
                let target = (y * width + x) * 4;
                match channels {
                    Channels::Rgba => {
                        rgba[target..target + 4].copy_from_slice(&block[source..source + 4]);
                    }
                    Channels::Red => {
                        let value = block[source];
                        rgba[target] = value;
                        rgba[target + 1] = value;
                        rgba[target + 2] = value;
                        rgba[target + 3] = 255;
                    }
                    Channels::RedGreen => {
                        let r = block[source];
                        let g = block[source + 1];
                        // BC5 leaves blue unset; reconstruct the tangent-space
                        // z component of the normal map the format stores.
                        let x = r as f32 / 127.5 - 1.0;
                        let y = g as f32 / 127.5 - 1.0;
                        let z = (1.0 - x * x - y * y).max(0.0).sqrt();
                        rgba[target] = r;
                        rgba[target + 1] = g;
                        rgba[target + 2] =
                            ((z * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
                        rgba[target + 3] = 255;
                    }
                }
            }
        }
    }
    Ok(rgba)
}

fn decode_bc6h(texture: &Texture) -> Result<Vec<u8>, Error> {
    let width = texture.width as usize;
    let height = texture.height as usize;
    let blocks_x = width.div_ceil(4);
    let blocks_y = height.div_ceil(4);
    let need = blocks_x * blocks_y * 16;
    if texture.data.len() < need {
        return Err(Error::Texture(format!(
            "{}: the compressed level needs {need} bytes but holds {}",
            texture.name,
            texture.data.len()
        )));
    }
    let mut rgba = vec![0u8; width * height * 4];
    let mut block = [0u16; 16 * 3];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let at = (by * blocks_x + bx) * 16;
            bcdec_rs::bc6h_half(&texture.data[at..at + 16], &mut block, 4 * 3, false);
            for i in 0..16 {
                let x = bx * 4 + i % 4;
                let y = by * 4 + i / 4;
                if x >= width || y >= height {
                    continue;
                }
                let target = (y * width + x) * 4;
                for channel in 0..3 {
                    let value = half::f16::from_bits(block[i * 3 + channel]).to_f32();
                    rgba[target + channel] = if value.is_finite() {
                        (value.clamp(0.0, 1.0) * 255.0).round() as u8
                    } else {
                        0
                    };
                }
                rgba[target + 3] = 255;
            }
        }
    }
    Ok(rgba)
}

fn upload_decoded(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &Texture,
) -> Result<GpuTexture, Error> {
    if !texture.format.is_compressed() {
        let format = wgpu_format(texture.format);
        return create_texture(
            device,
            queue,
            &texture.name,
            texture.width,
            texture.height,
            format,
            &texture.data,
        );
    }
    let rgba = decode_rgba8(texture, device.limits().max_texture_dimension_2d)?;
    let format = if texture.format.is_srgb() {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    create_texture(
        device,
        queue,
        &texture.name,
        texture.width,
        texture.height,
        format,
        &rgba,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_cover_every_row_within_the_chunk() {
        // 100 bytes per row, 10 rows, 250 bytes per write: three rows at most.
        let bands = plan_bands(100, 10, 250);
        assert_eq!(bands, [(0, 2), (2, 2), (4, 2), (6, 2), (8, 2)]);
        let covered: u32 = bands.iter().map(|(_, rows)| *rows).sum();
        assert_eq!(covered, 10);
        assert!(bands.iter().all(|(_, rows)| *rows as u64 * 100 <= 250));
    }

    #[test]
    fn a_chunk_smaller_than_one_row_still_makes_progress() {
        let bands = plan_bands(1024, 4, 16);
        assert_eq!(bands, [(0, 1), (1, 1), (2, 1), (3, 1)]);
    }

    #[test]
    fn a_texture_that_fits_one_chunk_is_one_band() {
        assert_eq!(plan_bands(4096, 64, DEFAULT_UPLOAD_CHUNK), [(0, 64)]);
    }

    #[test]
    fn block_rows_are_the_band_unit_for_a_compressed_format() {
        // BC1: 8 bytes per 4 x 4 block. A 64 x 16 texture has 16 block rows.
        assert_eq!(wgpu::TextureFormat::Bc1RgbaUnorm.block_dimensions(), (4, 4));
        let bands = plan_bands(64, 16, 64);
        assert_eq!(bands.len(), 16);
        assert!(bands.iter().all(|(_, rows)| *rows == 1));
    }

    /// Reads a whole texture back through a buffer, so the upload can be
    /// compared with its source bytes.
    fn read_back(renderer: &crate::Renderer, gpu: &GpuTexture, width: u32, height: u32) -> Vec<u8> {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let bytes_per_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = renderer.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("read back"),
            size: u64::from(bytes_per_row) * u64::from(height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let texture = gpu.view.texture();
        assert_eq!(texture.format(), format);
        let mut encoder = renderer.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let _submission = renderer.queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = sender.send(result);
        });
        renderer
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .expect("poll");
        receiver.recv().expect("map callback").expect("map");
        let mapped = buffer.get_mapped_range(..).expect("mapped range");
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for row in mapped.chunks(bytes_per_row as usize) {
            pixels.extend_from_slice(&row[..(width * 4) as usize]);
        }
        drop(mapped);
        buffer.unmap();
        if let Some(error) = renderer.take_device_error() {
            panic!("device error during readback: {error}");
        }
        pixels
    }

    #[test]
    fn a_banded_upload_matches_a_single_write() {
        let _gpu = crate::gpu_test_lock();
        let Ok(renderer) = crate::Renderer::new() else {
            eprintln!("SKIP: no GPU adapter");
            return;
        };
        let (width, height) = (64u32, 256u32);
        let mut data = Vec::new();
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&[(x % 256) as u8, (y % 256) as u8, 7, 255]);
            }
        }
        // 64 x 4 bytes per row: 256-byte rows. A 4 KiB budget is four bands of
        // 16 rows; the single-write path is one band.
        let banded = upload_with_chunk(
            &renderer.device,
            &renderer.queue,
            "banded",
            width,
            height,
            wgpu::TextureFormat::Rgba8Unorm,
            &data,
            4096,
        )
        .expect("banded upload");
        let whole = upload_with_chunk(
            &renderer.device,
            &renderer.queue,
            "whole",
            width,
            height,
            wgpu::TextureFormat::Rgba8Unorm,
            &data,
            DEFAULT_UPLOAD_CHUNK,
        )
        .expect("single upload");
        assert_eq!(plan_bands(256, 256, 4096).len(), 16);
        assert_eq!(plan_bands(256, 256, DEFAULT_UPLOAD_CHUNK).len(), 1);
        let banded_pixels = read_back(&renderer, &banded, width, height);
        let whole_pixels = read_back(&renderer, &whole, width, height);
        assert_eq!(banded_pixels.len(), data.len());
        if let Some(at) = banded_pixels.iter().zip(&data).position(|(a, b)| a != b) {
            panic!(
                "banded upload differs from the source at byte {at}: {} vs {}; read {:?} whole {:?} source {:?}",
                banded_pixels[at],
                data[at],
                &banded_pixels[..16],
                &whole_pixels[..16],
                &data[..16]
            );
        }
        assert_eq!(banded_pixels, whole_pixels);
    }

    #[test]
    fn a_banded_upload_of_an_unaligned_pitch_keeps_every_row_aligned() {
        let _gpu = crate::gpu_test_lock();
        let Ok(renderer) = crate::Renderer::new() else {
            eprintln!("SKIP: no GPU adapter");
            return;
        };
        // 63 texels of 4 bytes: 252 bytes per row, which is not a multiple of
        // the 256-byte copy alignment. A banded upload must still land row for
        // row, so the pitch is the source pitch and not a padded one.
        let (width, height) = (63u32, 40u32);
        let bytes_per_row = u64::from(width) * 4;
        let mut data = Vec::new();
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&[(x % 256) as u8, (y % 256) as u8, 9, 255]);
            }
        }
        let banded = upload_with_chunk(
            &renderer.device,
            &renderer.queue,
            "unaligned banded",
            width,
            height,
            wgpu::TextureFormat::Rgba8Unorm,
            &data,
            // Five rows a band: eight bands, the last one short.
            bytes_per_row * 5,
        )
        .expect("banded upload");
        assert_eq!(
            plan_bands(bytes_per_row, height, bytes_per_row * 5),
            [
                (0, 5),
                (5, 5),
                (10, 5),
                (15, 5),
                (20, 5),
                (25, 5),
                (30, 5),
                (35, 5)
            ]
        );
        let whole = upload_with_chunk(
            &renderer.device,
            &renderer.queue,
            "unaligned whole",
            width,
            height,
            wgpu::TextureFormat::Rgba8Unorm,
            &data,
            DEFAULT_UPLOAD_CHUNK,
        )
        .expect("single upload");
        let banded_pixels = read_back(&renderer, &banded, width, height);
        assert_eq!(banded_pixels, data, "the banded rows match the source");
        assert_eq!(banded_pixels, read_back(&renderer, &whole, width, height));
    }

    #[test]
    fn a_banded_compressed_upload_keeps_whole_block_rows() {
        let _gpu = crate::gpu_test_lock();
        let Ok(renderer) = crate::Renderer::new() else {
            eprintln!("SKIP: no GPU adapter");
            return;
        };
        if !renderer
            .device
            .features()
            .contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
        {
            eprintln!("SKIP: no BC sampling on this adapter");
            return;
        }
        // 32 x 32 BC1: 8 block rows of 64 bytes each.
        let mut data = Vec::new();
        for block_row in 0..8u32 {
            for block in 0..8u32 {
                let value = (block_row * 8 + block) as u8;
                data.extend_from_slice(&[value, value, value, value, 0, 0, 0, 0]);
            }
        }
        // 160 bytes is two block rows per band.
        let banded = upload_with_chunk(
            &renderer.device,
            &renderer.queue,
            "banded-bc1",
            32,
            32,
            wgpu::TextureFormat::Bc1RgbaUnorm,
            &data,
            160,
        )
        .expect("banded BC1 upload");
        assert_eq!(plan_bands(64, 8, 160), [(0, 2), (2, 2), (4, 2), (6, 2)]);
        // A sampled draw of the banded texture is covered by the render tests;
        // here the upload itself must not be refused or truncated.
        assert_eq!(data.len(), 64 * 8);
        drop(banded);
    }
}
