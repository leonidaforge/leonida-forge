//! Placing stream channels on the device's layout.
//!
//! The container's streams are mono or stereo. A device may offer one channel,
//! two, or a surround layout. Mono is placed on every channel, stereo keeps its
//! left and right in the first two channels and leaves the rest silent, and a
//! stereo stream on a mono device is averaged. Nothing else is invented: a
//! channel count this build does not map is refused rather than guessed.

/// Maps interleaved source frames onto `device` channels, appending to `out`.
pub fn map(
    source: &[f32],
    source_channels: u16,
    device_channels: u16,
    out: &mut Vec<f32>,
) -> Result<(), String> {
    let source_channels = usize::from(source_channels.max(1));
    let device_channels = usize::from(device_channels.max(1));
    match (source_channels, device_channels) {
        (1, 1) | (2, 2) => out.extend_from_slice(source),
        (1, _) => {
            for frame in source.chunks(1) {
                for _ in 0..device_channels {
                    out.push(frame[0]);
                }
            }
        }
        (2, 1) => {
            for frame in source.chunks(2) {
                let left = frame[0];
                let right = frame.get(1).copied().unwrap_or(left);
                out.push((left + right) * 0.5);
            }
        }
        // Stereo onto a wider layout: front left and right, the rest silent.
        (2, _) => {
            for frame in source.chunks(2) {
                out.push(frame[0]);
                out.push(frame.get(1).copied().unwrap_or(frame[0]));
                for _ in 2..device_channels {
                    out.push(0.0);
                }
            }
        }
        (channels, _) => {
            return Err(format!(
                "a stream with {channels} channels is not mapped by this build"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_layouts_copy_through() {
        let mut out = Vec::new();
        map(&[0.1, 0.2, 0.3, 0.4], 2, 2, &mut out).unwrap();
        assert_eq!(out, [0.1, 0.2, 0.3, 0.4]);
        let mut out = Vec::new();
        map(&[0.5, -0.5], 1, 1, &mut out).unwrap();
        assert_eq!(out, [0.5, -0.5]);
    }

    #[test]
    fn mono_fills_every_device_channel() {
        let mut out = Vec::new();
        map(&[0.25, 0.5], 1, 2, &mut out).unwrap();
        assert_eq!(out, [0.25, 0.25, 0.5, 0.5]);
        let mut out = Vec::new();
        map(&[0.25], 1, 6, &mut out).unwrap();
        assert_eq!(out, [0.25; 6]);
    }

    #[test]
    fn stereo_averages_onto_a_mono_device() {
        let mut out = Vec::new();
        map(&[0.4, 0.2, 1.0, 0.0], 2, 1, &mut out).unwrap();
        assert!((out[0] - 0.3).abs() < 1e-6);
        assert!((out[1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn stereo_onto_a_wider_layout_leaves_the_rest_silent() {
        let mut out = Vec::new();
        map(&[0.7, -0.7], 2, 4, &mut out).unwrap();
        assert_eq!(out, [0.7, -0.7, 0.0, 0.0]);
    }

    #[test]
    fn a_source_the_build_does_not_map_is_refused() {
        let mut out = Vec::new();
        let error = map(&[0.0; 6], 3, 2, &mut out).unwrap_err();
        assert!(error.contains("3 channels"), "{error}");
        assert!(out.is_empty());
    }

    #[test]
    fn a_trailing_partial_frame_does_not_panic() {
        let mut out = Vec::new();
        map(&[0.1, 0.2, 0.3], 2, 2, &mut out).unwrap();
        assert_eq!(out, [0.1, 0.2, 0.3]);
    }
}
