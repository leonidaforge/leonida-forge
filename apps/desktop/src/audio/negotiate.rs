//! Choosing one output configuration from what a device reports.
//!
//! A device offers a list of ranges: each range fixes a channel count and a
//! sample format and spans a rate interval. The choice prefers the stream's own
//! rate, then a rate the converter can reach with a small ratio, then a stereo
//! layout, then the format that needs the least conversion. Nothing here talks
//! to a backend, so the rules can be tested for devices this machine does not
//! have.

/// A sample format the device can take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    F32,
    F64,
    I16,
    I32,
    I8,
    U8,
    U16,
}

impl Format {
    /// Formats this build can write, best first. A format that is absent from
    /// a device's list is never chosen.
    const PREFERENCE: [Format; 7] = [
        Format::F32,
        Format::I16,
        Format::I32,
        Format::U16,
        Format::I8,
        Format::U8,
        Format::F64,
    ];

    fn rank(self) -> usize {
        Self::PREFERENCE
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(usize::MAX)
    }
}

/// One configuration range a device reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub channels: u16,
    pub min_rate: u32,
    pub max_rate: u32,
    pub format: Format,
}

/// What was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    pub rate: u32,
    pub channels: u16,
    pub format: Format,
}

#[cfg(test)]
impl Choice {
    /// True when the chosen rate differs from the stream's rate, so the
    /// caller must convert.
    pub fn needs_resampling(&self, stream_rate: u32) -> bool {
        self.rate != stream_rate
    }
}

/// Rates the converter covers well, in the order they are preferred when the
/// stream's own rate is unavailable.
const FALLBACK_RATES: [u32; 5] = [48_000, 44_100, 96_000, 32_000, 192_000];

/// Picks a configuration. Returns `None` when the device reports nothing this
/// build can write.
pub fn choose(candidates: &[Candidate], stream_rate: u32) -> Option<Choice> {
    let mut rates = vec![stream_rate];
    rates.extend(FALLBACK_RATES.iter().copied().filter(|r| *r != stream_rate));
    // Also consider each range's own extremes, so a device that only offers,
    // say, 16 kHz is still usable instead of reported as unsupported.
    for candidate in candidates {
        for rate in [candidate.min_rate, candidate.max_rate] {
            if !rates.contains(&rate) {
                rates.push(rate);
            }
        }
    }
    let mut best: Option<(u32, Choice)> = None;
    for rate in rates {
        let supported: Vec<&Candidate> = candidates
            .iter()
            .filter(|candidate| candidate.min_rate <= rate && rate <= candidate.max_rate)
            .collect();
        if supported.is_empty() {
            continue;
        }
        let Some(candidate) = preferred(supported) else {
            continue;
        };
        let choice = Choice {
            rate,
            channels: candidate.channels,
            format: candidate.format,
        };
        // The rate order above is the priority: the first rate that works
        // wins, and among its candidates the layout rule decides.
        let better = match &best {
            Some((best_rate, _)) => {
                rate_rank(rate, stream_rate) < rate_rank(*best_rate, stream_rate)
            }
            None => true,
        };
        if better {
            best = Some((rate, choice));
        }
    }
    best.map(|(_, choice)| choice)
}

/// Lower is better: the stream's own rate first, then the fallback order.
fn rate_rank(rate: u32, stream_rate: u32) -> usize {
    if rate == stream_rate {
        return 0;
    }
    FALLBACK_RATES
        .iter()
        .position(|candidate| *candidate == rate)
        .map(|index| index + 1)
        .unwrap_or(FALLBACK_RATES.len() + 1)
}

/// The layout rule: stereo before mono before anything else, then the format
/// that needs the least conversion, then the fewest channels.
fn preferred(supported: Vec<&Candidate>) -> Option<&Candidate> {
    let channel_rank = |channels: u16| match channels {
        2 => 0,
        1 => 1,
        _ => 2,
    };
    supported.into_iter().min_by_key(|candidate| {
        (
            channel_rank(candidate.channels),
            candidate.format.rank(),
            candidate.channels,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(channels: u16, min_rate: u32, max_rate: u32, format: Format) -> Candidate {
        Candidate {
            channels,
            min_rate,
            max_rate,
            format,
        }
    }

    #[test]
    fn the_stream_rate_wins_when_the_device_takes_it() {
        let candidates = [
            candidate(2, 44_100, 48_000, Format::F32),
            candidate(2, 48_000, 192_000, Format::I16),
        ];
        let choice = choose(&candidates, 48_000).unwrap();
        assert_eq!(choice.rate, 48_000);
        assert_eq!(choice.channels, 2);
        assert_eq!(choice.format, Format::F32);
        assert!(!choice.needs_resampling(48_000));
    }

    #[test]
    fn a_device_without_the_stream_rate_falls_back_and_says_so() {
        let candidates = [candidate(2, 44_100, 48_000, Format::F32)];
        let choice = choose(&candidates, 48_000).unwrap();
        assert_eq!(choice.rate, 48_000);
        let candidates = [candidate(2, 44_100, 44_100, Format::F32)];
        let choice = choose(&candidates, 48_000).unwrap();
        assert_eq!(choice.rate, 44_100);
        assert!(choice.needs_resampling(48_000));
    }

    #[test]
    fn a_44k_only_device_is_used_rather_than_refused() {
        let candidates = [candidate(2, 44_100, 44_100, Format::I16)];
        let choice = choose(&candidates, 48_000).unwrap();
        assert_eq!(choice.rate, 44_100);
        assert_eq!(choice.format, Format::I16);
    }

    #[test]
    fn a_high_rate_device_keeps_the_stream_rate_when_it_can() {
        let candidates = [candidate(2, 48_000, 192_000, Format::F32)];
        let choice = choose(&candidates, 48_000).unwrap();
        assert_eq!(choice.rate, 48_000);
        assert!(!choice.needs_resampling(48_000));
    }

    #[test]
    fn a_device_that_only_reports_high_rates_is_resampled_up() {
        let candidates = [candidate(2, 96_000, 192_000, Format::F32)];
        let choice = choose(&candidates, 48_000).unwrap();
        assert_eq!(choice.rate, 96_000);
        assert!(choice.needs_resampling(48_000));
    }

    #[test]
    fn formats_follow_the_preference_order() {
        let candidates = [
            candidate(2, 48_000, 48_000, Format::I32),
            candidate(2, 48_000, 48_000, Format::F32),
            candidate(2, 48_000, 48_000, Format::I16),
        ];
        assert_eq!(choose(&candidates, 48_000).unwrap().format, Format::F32);
        let candidates = [
            candidate(2, 48_000, 48_000, Format::I32),
            candidate(2, 48_000, 48_000, Format::I16),
        ];
        assert_eq!(choose(&candidates, 48_000).unwrap().format, Format::I16);
    }

    #[test]
    fn stereo_is_preferred_over_mono_and_multichannel() {
        let candidates = [candidate(1, 48_000, 48_000, Format::F32)];
        assert_eq!(choose(&candidates, 48_000).unwrap().channels, 1);
        let candidates = [
            candidate(6, 48_000, 48_000, Format::F32),
            candidate(2, 48_000, 48_000, Format::I16),
        ];
        assert_eq!(choose(&candidates, 48_000).unwrap().channels, 2);
        let candidates = [candidate(6, 48_000, 48_000, Format::F32)];
        // A surround device is usable: mono and stereo map onto its first
        // channels and the rest stay silent.
        assert_eq!(choose(&candidates, 48_000).unwrap().channels, 6);
    }

    #[test]
    fn a_device_with_no_usable_range_is_reported() {
        assert!(choose(&[], 48_000).is_none());
    }

    #[test]
    fn an_unusual_rate_range_is_still_usable() {
        let candidates = [candidate(2, 16_000, 16_000, Format::I16)];
        let choice = choose(&candidates, 48_000).unwrap();
        assert_eq!(choice.rate, 16_000);
    }
}
