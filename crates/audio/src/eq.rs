//! Equalizer filters and the Equalizer APO / AutoEQ profile formats.
//!
//! An [`EqProfile`] is a preamp plus a list of [`EqFilter`]s. It reads and
//! writes the Equalizer APO text format that AutoEQ publishes as
//! `ParametricEQ.txt`:
//!
//! ```text
//! Preamp: -6.2 dB
//! Filter 1: ON PK Fc 105 Hz Gain -2.3 dB Q 0.70
//! Filter 2: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.71
//! Filter 3: ON HSC 12 dB Fc 10000 Hz Gain -3.0 dB
//! ```
//!
//! Supported filter types are `PK`/`PEQ` (peaking), `LS`/`LSC`/`LSQ`
//! (low shelf), `HS`/`HSC`/`HSQ` (high shelf), `LP`/`LPQ`,
//! `HP`/`HPQ`, `NO` (notch) and `BP` (band pass). Widths are given as
//! `Q x`, `BW Oct x` (converted to Q) or, for shelves, as a slope in dB per
//! octave written right after the type (`LSC 6 dB`, slope 12 dB is the
//! cookbook's S = 1). Lines APO uses for routing (`Device:`, `Channel:`,
//! `Include:` …) and `#` comments are ignored.
//!
//! AutoEQ's `GraphicEQ.txt` (`GraphicEQ: 20 -1.2; 21 -1.3; …`) is a
//! frequency response, not filters. [`fit_graphic_eq`] approximates it with
//! peaking filters on the 31 ISO third-octave centers, solved iteratively so
//! the summed response matches the target at every center. A `GraphicEQ:`
//! line inside a profile passed to [`EqProfile::parse`] is fitted the same way.

// Rust guideline compliant 2026-10-09

use std::fmt::Write as _;

use crate::biquad::Coefficients;

/// The kind of response of one equalizer filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilterKind {
    /// Boosts or cuts a bell around the frequency.
    Peaking,
    /// Boosts or cuts everything below the frequency.
    LowShelf,
    /// Boosts or cuts everything above the frequency.
    HighShelf,
    /// Removes everything above the frequency, 12 dB per octave.
    LowPass,
    /// Removes everything below the frequency, 12 dB per octave.
    HighPass,
    /// Removes a narrow band around the frequency.
    Notch,
    /// Keeps a band around the frequency, at 0 dB peak gain.
    BandPass,
}

/// How wide a filter acts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Width {
    /// Quality factor: higher is narrower.
    Q(f64),
    /// Shelf slope S of the RBJ cookbook, 1.0 being the steepest without overshoot.
    ///
    /// Only meaningful for shelves; other filters treat it as Q = 0.707.
    Slope(f64),
}

/// Which speaker of a stereo stream a filter acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Speaker {
    /// Every channel.
    #[default]
    Both,
    /// Only the first channel.
    Left,
    /// Only the second channel.
    Right,
}

impl Speaker {
    /// Whether a filter for this speaker acts on the channel at `index`.
    pub(crate) fn covers(self, index: usize) -> bool {
        match self {
            Self::Both => true,
            Self::Left => index == 0,
            Self::Right => index == 1,
        }
    }
}

/// One filter of a graphic or parametric equalizer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqFilter {
    /// Response type.
    pub kind: FilterKind,
    /// Center or corner frequency in Hz.
    pub frequency: f64,
    /// Boost (positive) or cut in dB; ignored by pass, notch and band-pass filters.
    pub gain_db: f64,
    /// Bandwidth.
    pub width: Width,
    /// Channels the filter acts on.
    pub speaker: Speaker,
    /// Whether the filter is applied.
    pub enabled: bool,
}

impl EqFilter {
    /// A peaking filter at `frequency` Hz with `gain_db` and quality `q`.
    #[must_use]
    pub fn peaking(frequency: f64, gain_db: f64, q: f64) -> Self {
        Self {
            kind: FilterKind::Peaking,
            frequency,
            gain_db,
            width: Width::Q(q),
            speaker: Speaker::Both,
            enabled: true,
        }
    }

    /// Whether this filter leaves the sound unchanged: a bell or shelf at 0 dB.
    #[must_use]
    pub fn is_flat(&self) -> bool {
        matches!(
            self.kind,
            FilterKind::Peaking | FilterKind::LowShelf | FilterKind::HighShelf
        ) && self.gain_db.abs() < f64::EPSILON
    }

    /// Gain of this filter alone at `frequency` for a stream at `rate` Hz, in dB.
    #[must_use]
    pub fn response_db(&self, frequency: f64, rate: u32) -> f64 {
        Coefficients::design(self, f64::from(rate)).magnitude_db(frequency, f64::from(rate))
    }
}

/// Points per decade at which [`peak_boost_db`] samples the response.
///
/// Dense enough to land within a fraction of a dB of any audible peak; the
/// centers of the filters are sampled on top for very narrow ones.
const PEAK_POINTS_PER_DECADE: u32 = 80;

/// The highest gain `filters` reach together on either speaker, in dB, at least 0.
///
/// This is the true peak of the summed response between 20 Hz and 20 kHz for a
/// stream at `rate` Hz, so filters that overlap count together and filters
/// that cancel do not count at all.
#[must_use]
pub fn peak_boost_db(filters: &[EqFilter], rate: u32) -> f64 {
    let rate = f64::from(rate);
    let designs: Vec<(Speaker, Coefficients)> = filters
        .iter()
        .filter(|filter| filter.enabled)
        .map(|filter| (filter.speaker, Coefficients::design(filter, rate)))
        .collect();
    let grid = (0..=PEAK_POINTS_PER_DECADE * 3)
        .map(|step| 20.0 * 10.0_f64.powf(f64::from(step) / f64::from(PEAK_POINTS_PER_DECADE)));
    let centers = filters
        .iter()
        .map(|filter| filter.frequency)
        .filter(|frequency| (20.0..=20_000.0).contains(frequency));
    grid.chain(centers)
        .flat_map(|frequency| [(frequency, 0), (frequency, 1)])
        .map(|(frequency, channel)| {
            designs
                .iter()
                .filter(|(speaker, _)| speaker.covers(channel))
                .map(|(_, design)| design.magnitude_db(frequency, rate))
                .sum::<f64>()
        })
        .fold(0.0, f64::max)
}

/// Center frequencies of the 10-band graphic equalizer, in Hz.
pub const GRAPHIC_BANDS: [f64; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0,
];

/// Quality of the graphic equalizer bands.
///
/// 1.41 gives each band a width of about one octave, so neighboring bands
/// overlap at roughly half their gain and a row of equal sliders sums to a
/// fairly flat shelf.
pub const GRAPHIC_Q: f64 = 1.41;

/// Largest boost or cut of one graphic band, in dB.
pub const GRAPHIC_LIMIT_DB: f64 = 12.0;

/// The peaking filters of the 10-band graphic equalizer for `gains_db`.
///
/// Gains are clamped to ±12 dB; flat bands produce no filter.
#[must_use]
pub fn graphic_filters(gains_db: &[f64; 10]) -> Vec<EqFilter> {
    GRAPHIC_BANDS
        .iter()
        .zip(gains_db)
        .filter(|(_, gain)| gain.abs() > 1e-9)
        .map(|(&frequency, &gain)| {
            EqFilter::peaking(
                frequency,
                gain.clamp(-GRAPHIC_LIMIT_DB, GRAPHIC_LIMIT_DB),
                GRAPHIC_Q,
            )
        })
        .collect()
}

/// Why an equalizer profile could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("equalizer profile line {line}: {message}")]
pub struct ProfileError {
    line: usize,
    message: String,
}

impl ProfileError {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }

    /// The 1-based line the problem is on.
    #[must_use]
    pub fn line(&self) -> usize {
        self.line
    }
}

/// A preamp and a list of filters, as in an Equalizer APO configuration.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EqProfile {
    /// Gain applied before the filters, in dB.
    pub preamp_db: f64,
    /// The filters, applied in order.
    pub filters: Vec<EqFilter>,
}

impl EqProfile {
    /// Reads an Equalizer APO / AutoEQ `ParametricEQ.txt` or `GraphicEQ.txt` profile.
    ///
    /// `Preamp:` lines add up, `Filter:` lines become filters (`OFF` ones
    /// are kept disabled), and `GraphicEQ:` lines are fitted with
    /// [`fit_graphic_eq`]. A profile with only a `GraphicEQ:` line and no
    /// preamp gets a preamp that cancels its largest boost.
    ///
    /// `Channel:` lines limit what follows to the left or right speaker;
    /// what they give to speakers a stereo stream lacks is left out. The
    /// profile has one preamp, so of differing left and right ones the lower,
    /// which cannot clip, is kept.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError`] for a filter or graphic line that cannot be read.
    pub fn parse(text: &str) -> Result<Self, ProfileError> {
        let mut profile = Self::default();
        let mut has_preamp = false;
        let mut graphic_peak: Option<f64> = None;
        let mut scope = Some(Speaker::Both);
        let (mut left_db, mut right_db) = (0.0, 0.0);
        for (index, raw) in text.lines().enumerate() {
            let line_number = index + 1;
            let line = raw.trim().trim_start_matches('\u{feff}');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((head, rest)) = line.split_once(':') else {
                continue;
            };
            let head = head.trim().to_ascii_lowercase();
            if head == "channel" {
                scope = parse_channels(rest);
                continue;
            }
            let Some(speaker) = scope else {
                continue;
            };
            if head == "preamp" {
                let gain = parse_preamp(rest, line_number)?;
                match speaker {
                    Speaker::Both => profile.preamp_db += gain,
                    Speaker::Left => left_db += gain,
                    Speaker::Right => right_db += gain,
                }
                has_preamp = true;
            } else if head == "filter" || head.starts_with("filter ") {
                profile.filters.push(EqFilter {
                    speaker,
                    ..parse_filter(rest, line_number)?
                });
            } else if head == "graphiceq" {
                let points = parse_points(rest, line_number)?;
                let peak = points.iter().map(|&(_, gain)| gain).fold(0.0, f64::max);
                graphic_peak = Some(graphic_peak.unwrap_or(0.0).max(peak));
                profile.filters.extend(
                    fit_graphic_eq(&points)
                        .into_iter()
                        .map(|filter| EqFilter { speaker, ..filter }),
                );
            }
        }
        profile.preamp_db += f64::min(left_db, right_db);
        if !has_preamp && let Some(peak) = graphic_peak {
            profile.preamp_db = -peak;
        }
        Ok(profile)
    }

    /// Writes the profile in the Equalizer APO format [`EqProfile::parse`] reads.
    #[must_use]
    pub fn to_apo(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "Preamp: {} dB", number(self.preamp_db, 1));
        let mut speaker = Speaker::Both;
        for (index, filter) in self.filters.iter().enumerate() {
            if filter.speaker != speaker {
                speaker = filter.speaker;
                let channel = match speaker {
                    Speaker::Both => "ALL",
                    Speaker::Left => "L",
                    Speaker::Right => "R",
                };
                let _ = writeln!(text, "Channel: {channel}");
            }
            let state = if filter.enabled { "ON" } else { "OFF" };
            let _ = write!(text, "Filter {}: {state} ", index + 1);
            let code = match filter.kind {
                FilterKind::Peaking => "PK",
                FilterKind::LowShelf => "LSC",
                FilterKind::HighShelf => "HSC",
                FilterKind::LowPass => "LPQ",
                FilterKind::HighPass => "HPQ",
                FilterKind::Notch => "NO",
                FilterKind::BandPass => "BP",
            };
            text.push_str(code);
            if let Width::Slope(slope) = filter.width {
                let _ = write!(text, " {} dB", number(slope * 12.0, 2));
            }
            let _ = write!(text, " Fc {} Hz", number(filter.frequency, 1));
            if matches!(
                filter.kind,
                FilterKind::Peaking | FilterKind::LowShelf | FilterKind::HighShelf
            ) {
                let _ = write!(text, " Gain {} dB", number(filter.gain_db, 2));
            }
            if let Width::Q(q) = filter.width {
                let _ = write!(text, " Q {}", number(q, 3));
            }
            text.push('\n');
        }
        text
    }
}

/// Reads the points of an AutoEQ `GraphicEQ.txt` file as (Hz, dB) pairs.
///
/// # Errors
///
/// Returns [`ProfileError`] when there is no `GraphicEQ:` line or a point is malformed.
pub fn parse_graphic_eq(text: &str) -> Result<Vec<(f64, f64)>, ProfileError> {
    for (index, line) in text.lines().enumerate() {
        if let Some((head, rest)) = line.trim().split_once(':')
            && head.trim().eq_ignore_ascii_case("graphiceq")
        {
            return parse_points(rest, index + 1);
        }
    }
    Err(ProfileError::new(1, "no GraphicEQ line"))
}

/// Writes (Hz, dB) pairs as an AutoEQ `GraphicEQ:` line.
#[must_use]
pub fn to_graphic_eq(points: &[(f64, f64)]) -> String {
    let body: Vec<String> = points
        .iter()
        .map(|&(frequency, gain)| format!("{} {}", number(frequency, 1), number(gain, 2)))
        .collect();
    format!("GraphicEQ: {}", body.join("; "))
}

/// ISO third-octave center frequencies the graphic fit places its filters on.
const FIT_CENTERS: [f64; 31] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0,
    500.0, 630.0, 800.0, 1_000.0, 1_250.0, 1_600.0, 2_000.0, 2_500.0, 3_150.0, 4_000.0, 5_000.0,
    6_300.0, 8_000.0, 10_000.0, 12_500.0, 16_000.0, 20_000.0,
];

/// Quality of a third-octave band: sqrt(2^(1/3)) / (2^(1/3) - 1).
const FIT_Q: f64 = 4.318;

/// Rate the fit designs its filters at; the shapes barely move at other rates below 20 kHz.
const FIT_RATE: f64 = 48_000.0;

/// Rounds of correction the fit runs; the error shrinks geometrically and is
/// below 0.05 dB on AutoEQ curves after about 25.
const FIT_ROUNDS: usize = 40;

/// Approximates a graphic EQ curve with peaking filters on third-octave centers.
///
/// `points` are (Hz, dB) pairs in any order; the target between them is
/// interpolated on a logarithmic frequency axis and held flat beyond the
/// ends. Each round moves every filter's gain by the remaining error at its
/// center, which converges because a third-octave bell leaks little into its
/// neighbors. Centers outside the curve's range get no filter.
#[must_use]
pub fn fit_graphic_eq(points: &[(f64, f64)]) -> Vec<EqFilter> {
    let mut sorted: Vec<(f64, f64)> = points
        .iter()
        .copied()
        .filter(|(frequency, gain)| *frequency > 0.0 && frequency.is_finite() && gain.is_finite())
        .collect();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (Some(first), Some(last)) = (sorted.first(), sorted.last()) else {
        return Vec::new();
    };
    let centers: Vec<f64> = FIT_CENTERS
        .iter()
        .copied()
        .filter(|center| *center >= first.0 * 0.9 && *center <= last.0 * 1.1)
        .collect();
    let targets: Vec<f64> = centers.iter().map(|&c| interpolate(&sorted, c)).collect();
    let mut filters: Vec<EqFilter> = centers
        .iter()
        .zip(&targets)
        .map(|(&center, &target)| EqFilter::peaking(center, target, FIT_Q))
        .collect();
    for _ in 0..FIT_ROUNDS {
        let designs: Vec<Coefficients> = filters
            .iter()
            .map(|filter| Coefficients::design(filter, FIT_RATE))
            .collect();
        let mut largest = 0.0_f64;
        for (index, &center) in centers.iter().enumerate() {
            let response: f64 = designs
                .iter()
                .map(|c| c.magnitude_db(center, FIT_RATE))
                .sum();
            let error = targets[index] - response;
            largest = largest.max(error.abs());
            filters[index].gain_db = (filters[index].gain_db + error).clamp(-30.0, 30.0);
        }
        if largest < 0.01 {
            break;
        }
    }
    filters.retain(|filter| filter.gain_db.abs() > 0.005);
    filters
}

/// The curve's gain at `frequency`, interpolated on a log axis.
fn interpolate(points: &[(f64, f64)], frequency: f64) -> f64 {
    let after = points.partition_point(|&(f, _)| f < frequency);
    if after == 0 {
        return points[0].1;
    }
    if after == points.len() {
        return points[points.len() - 1].1;
    }
    let (f0, g0) = points[after - 1];
    let (f1, g1) = points[after];
    if (f1 - f0).abs() < f64::EPSILON {
        return g1;
    }
    let t = (frequency.ln() - f0.ln()) / (f1.ln() - f0.ln());
    g0 + (g1 - g0) * t
}

fn parse_points(text: &str, line: usize) -> Result<Vec<(f64, f64)>, ProfileError> {
    let mut points = Vec::new();
    for pair in text.split(';') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let mut parts = pair.split_whitespace();
        let (Some(frequency), Some(gain), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(ProfileError::new(line, format!("bad point \"{pair}\"")));
        };
        points.push((parse_number(frequency, line)?, parse_number(gain, line)?));
    }
    if points.is_empty() {
        return Err(ProfileError::new(line, "no points"));
    }
    Ok(points)
}

fn parse_preamp(text: &str, line: usize) -> Result<f64, ProfileError> {
    let value = text
        .split_whitespace()
        .next()
        .ok_or_else(|| ProfileError::new(line, "missing preamp value"))?;
    parse_number(value.trim_end_matches("dB"), line)
}

fn parse_number(text: &str, line: usize) -> Result<f64, ProfileError> {
    text.trim()
        .replace(',', ".")
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| ProfileError::new(line, format!("\"{text}\" is not a number")))
}

/// Reads the speakers of a `Channel:` line; `None` when a stereo stream has none of them.
fn parse_channels(text: &str) -> Option<Speaker> {
    let (mut left, mut right) = (false, false);
    for name in text.split_whitespace() {
        match name.to_ascii_uppercase().as_str() {
            "ALL" => (left, right) = (true, true),
            "L" | "1" => left = true,
            "R" | "2" => right = true,
            _ => {}
        }
    }
    match (left, right) {
        (true, true) => Some(Speaker::Both),
        (true, false) => Some(Speaker::Left),
        (false, true) => Some(Speaker::Right),
        (false, false) => None,
    }
}

/// Reads the part of a `Filter:` line after the colon.
fn parse_filter(text: &str, line: usize) -> Result<EqFilter, ProfileError> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut cursor = 0;
    let enabled = match tokens.first().map(|token| token.to_ascii_uppercase()) {
        Some(state) if state == "ON" => true,
        Some(state) if state == "OFF" => false,
        _ => return Err(ProfileError::new(line, "expected ON or OFF")),
    };
    cursor += 1;
    let code = tokens
        .get(cursor)
        .map(|token| token.to_ascii_uppercase())
        .ok_or_else(|| ProfileError::new(line, "missing filter type"))?;
    cursor += 1;
    let (kind, default_width) = match code.as_str() {
        "PK" | "PEQ" | "MODAL" => (FilterKind::Peaking, Width::Q(1.0)),
        "LS" | "LSC" | "LSQ" => (
            FilterKind::LowShelf,
            Width::Q(std::f64::consts::FRAC_1_SQRT_2),
        ),
        "HS" | "HSC" | "HSQ" => (
            FilterKind::HighShelf,
            Width::Q(std::f64::consts::FRAC_1_SQRT_2),
        ),
        "LP" | "LPQ" => (
            FilterKind::LowPass,
            Width::Q(std::f64::consts::FRAC_1_SQRT_2),
        ),
        "HP" | "HPQ" => (
            FilterKind::HighPass,
            Width::Q(std::f64::consts::FRAC_1_SQRT_2),
        ),
        // Equalizer APO's default notch is narrow: Q 30 removes a hum line, not a band.
        "NO" => (FilterKind::Notch, Width::Q(30.0)),
        "BP" => (
            FilterKind::BandPass,
            Width::Q(std::f64::consts::FRAC_1_SQRT_2),
        ),
        other => {
            return Err(ProfileError::new(
                line,
                format!("unsupported filter type {other}"),
            ));
        }
    };
    let mut width = None;
    // A shelf slope comes right after the type: "LSC 6 dB" or "LS 6dB".
    if matches!(kind, FilterKind::LowShelf | FilterKind::HighShelf)
        && let Some(token) = tokens.get(cursor)
        && let Ok(slope) = parse_number(token.trim_end_matches("dB").trim_end_matches("db"), line)
    {
        width = Some(Width::Slope(slope / 12.0));
        cursor += 1;
        if tokens
            .get(cursor)
            .is_some_and(|t| t.eq_ignore_ascii_case("db"))
        {
            cursor += 1;
        }
    }
    let mut frequency = None;
    let mut gain_db = 0.0;
    while cursor < tokens.len() {
        let key = tokens[cursor].to_ascii_uppercase();
        cursor += 1;
        match key.as_str() {
            "FC" => frequency = Some(take_number(&tokens, &mut cursor, &key, line)?),
            "GAIN" => gain_db = take_number(&tokens, &mut cursor, &key, line)?,
            "Q" => width = Some(Width::Q(take_number(&tokens, &mut cursor, &key, line)?)),
            "BW" => {
                if tokens
                    .get(cursor)
                    .is_some_and(|t| t.eq_ignore_ascii_case("oct"))
                {
                    cursor += 1;
                }
                let octaves = take_number(&tokens, &mut cursor, &key, line)?;
                width = Some(Width::Q(bandwidth_to_q(octaves)));
            }
            // Units and the "Oct" of a bandwidth.
            "HZ" | "DB" | "OCT" => {}
            other => return Err(ProfileError::new(line, format!("unexpected \"{other}\""))),
        }
    }
    let frequency = frequency.ok_or_else(|| ProfileError::new(line, "missing Fc"))?;
    Ok(EqFilter {
        kind,
        frequency,
        gain_db,
        width: width.unwrap_or(default_width),
        speaker: Speaker::Both,
        enabled,
    })
}

/// Reads the number at `cursor`, the value of `key`, and moves past it.
fn take_number(
    tokens: &[&str],
    cursor: &mut usize,
    key: &str,
    line: usize,
) -> Result<f64, ProfileError> {
    let token = tokens
        .get(*cursor)
        .ok_or_else(|| ProfileError::new(line, format!("missing value after {key}")))?;
    *cursor += 1;
    parse_number(token, line)
}

/// Converts a bandwidth in octaves to the equivalent quality factor.
fn bandwidth_to_q(octaves: f64) -> f64 {
    let octaves = octaves.max(0.01);
    1.0 / (2.0 * (std::f64::consts::LN_2 / 2.0 * octaves).sinh())
}

/// Formats `value` with at most `decimals` decimals and no trailing zeros.
fn number(value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    };
    if text == "-0" { "0".to_owned() } else { text }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTOEQ: &str = "Preamp: -6.2 dB\n\
        Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.70\n\
        Filter 2: ON PK Fc 105 Hz Gain -2.3 dB Q 0.70\n\
        Filter 3: ON PK Fc 2650 Hz Gain 3.1 dB Q 2.13\n\
        Filter 4: OFF HSC Fc 10000 Hz Gain -4.0 dB Q 0.70\n";

    #[test]
    fn reads_an_autoeq_parametric_profile() {
        let profile = EqProfile::parse(AUTOEQ).unwrap();
        assert!((profile.preamp_db + 6.2).abs() < 1e-9);
        assert_eq!(profile.filters.len(), 4);
        assert_eq!(profile.filters[0].kind, FilterKind::LowShelf);
        assert_eq!(profile.filters[1], EqFilter::peaking(105.0, -2.3, 0.70));
        assert_eq!(profile.filters[2].width, Width::Q(2.13));
        assert!(!profile.filters[3].enabled);
        assert_eq!(profile.filters[3].kind, FilterKind::HighShelf);
    }

    #[test]
    fn reads_every_type_slopes_and_bandwidths() {
        let text = "# comment\n\
            Device: Speakers\n\
            Filter: ON LS 6dB Fc 100 Hz Gain 3 dB\n\
            Filter: ON HSC 12 dB Fc 8000 Hz Gain -2 dB\n\
            Filter: ON LP Fc 18000 Hz\n\
            Filter: ON HPQ Fc 20 Hz Q 0.5\n\
            Filter: ON NO Fc 50 Hz\n\
            Filter: ON BP Fc 1000 Hz BW Oct 1\n\
            Preamp: -1 dB\n\
            Preamp: -0,5 dB\n";
        let profile = EqProfile::parse(text).unwrap();
        assert!((profile.preamp_db + 1.5).abs() < 1e-9);
        let kinds: Vec<FilterKind> = profile.filters.iter().map(|f| f.kind).collect();
        assert_eq!(
            kinds,
            [
                FilterKind::LowShelf,
                FilterKind::HighShelf,
                FilterKind::LowPass,
                FilterKind::HighPass,
                FilterKind::Notch,
                FilterKind::BandPass
            ]
        );
        assert_eq!(profile.filters[0].width, Width::Slope(0.5));
        assert_eq!(profile.filters[1].width, Width::Slope(1.0));
        assert_eq!(profile.filters[3].width, Width::Q(0.5));
        let Width::Q(q) = profile.filters[5].width else {
            panic!("bandwidth becomes Q");
        };
        assert!((q - 1.414).abs() < 0.01, "{q}");
    }

    #[test]
    fn rejects_malformed_filters_with_their_line() {
        let error = EqProfile::parse("Preamp: 0 dB\nFilter 1: ON PK Gain 3 dB Q 1").unwrap_err();
        assert_eq!(error.line(), 2);
        assert!(EqProfile::parse("Filter 1: ON XX Fc 100 Hz").is_err());
        assert!(EqProfile::parse("Filter 1: ON PK Fc abc Hz").is_err());
    }

    #[test]
    fn writes_what_it_reads() {
        let profile = EqProfile::parse(AUTOEQ).unwrap();
        let text = profile.to_apo();
        assert!(
            text.starts_with("Preamp: -6.2 dB\nFilter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.7\n")
        );
        assert_eq!(EqProfile::parse(&text).unwrap(), profile);
        let slope = EqProfile {
            preamp_db: 0.0,
            filters: vec![EqFilter {
                kind: FilterKind::HighShelf,
                frequency: 8_000.0,
                gain_db: -2.0,
                width: Width::Slope(0.5),
                speaker: Speaker::Both,
                enabled: true,
            }],
        };
        assert_eq!(EqProfile::parse(&slope.to_apo()).unwrap(), slope);
    }

    #[test]
    fn channel_lines_choose_the_speaker() {
        let text = "Preamp: -2 dB\n\
            Filter: ON PK Fc 100 Hz Gain 1 dB Q 1\n\
            Channel: L\n\
            Preamp: -1 dB\n\
            Filter: ON PK Fc 200 Hz Gain 2 dB Q 1\n\
            Channel: R\n\
            Preamp: -3 dB\n\
            Filter: ON PK Fc 300 Hz Gain 3 dB Q 1\n\
            Channel: SUB\n\
            Filter: ON PK Fc 40 Hz Gain 9 dB Q 1\n\
            Channel: L R\n\
            Filter: ON PK Fc 400 Hz Gain 4 dB Q 1\n";
        let profile = EqProfile::parse(text).unwrap();
        let speakers: Vec<Speaker> = profile.filters.iter().map(|f| f.speaker).collect();
        assert_eq!(
            speakers,
            [Speaker::Both, Speaker::Left, Speaker::Right, Speaker::Both]
        );
        assert!((profile.preamp_db + 5.0).abs() < 1e-9);
        assert_eq!(EqProfile::parse(&profile.to_apo()).unwrap(), profile);
    }

    #[test]
    fn peak_boost_adds_overlaps_per_speaker() {
        let left = EqFilter {
            speaker: Speaker::Left,
            ..EqFilter::peaking(1_000.0, 6.0, 1.0)
        };
        let right = EqFilter {
            speaker: Speaker::Right,
            ..left
        };
        assert!((peak_boost_db(&[left, right], 48_000) - 6.0).abs() < 0.05);
        assert!((peak_boost_db(&[left, left], 48_000) - 12.0).abs() < 0.05);
        assert!(peak_boost_db(&[EqFilter::peaking(1_000.0, -6.0, 1.0)], 48_000) < 0.05);
        assert!(peak_boost_db(&[], 48_000).abs() < 1e-9);
    }

    #[test]
    fn graphic_eq_round_trips() {
        let text = "GraphicEQ: 20 -1.2; 21 -1.3; 22 -1.35; 1000 0; 20000 -4";
        let points = parse_graphic_eq(text).unwrap();
        assert_eq!(points[2], (22.0, -1.35));
        assert_eq!(to_graphic_eq(&points), text);
        assert!(parse_graphic_eq("Preamp: 1 dB").is_err());
        assert!(parse_graphic_eq("GraphicEQ: 20").is_err());
    }

    #[test]
    fn graphic_fit_matches_the_curve_at_its_centers() {
        // A Harman-like tilt: bass boost, presence dip, treble roll-off.
        let points: Vec<(f64, f64)> = (0..=120)
            .map(|step| {
                let frequency = 20.0 * 1000.0_f64.powf(f64::from(step) / 120.0);
                let octave = (frequency / 1_000.0).log2();
                let gain = 6.0 / (1.0 + (frequency / 120.0).powi(2))
                    - 3.0 * (-(octave - 1.5).powi(2)).exp()
                    - 0.8 * octave.max(0.0);
                (frequency, gain)
            })
            .collect();
        let filters = fit_graphic_eq(&points);
        assert!(filters.len() > 20);
        for &center in &FIT_CENTERS[..30] {
            let response: f64 = filters.iter().map(|f| f.response_db(center, 48_000)).sum();
            let target = interpolate(&points, center);
            assert!(
                (response - target).abs() < 0.3,
                "{center}: {response} vs {target}"
            );
        }
        let profile = EqProfile::parse(&to_graphic_eq(&points)).unwrap();
        assert!(profile.preamp_db <= -5.0, "{}", profile.preamp_db);
        assert_eq!(profile.filters.len(), filters.len());
    }

    #[test]
    fn graphic_bands_skip_flat_sliders() {
        let mut gains = [0.0; 10];
        gains[0] = 20.0;
        gains[5] = -3.0;
        let filters = graphic_filters(&gains);
        assert_eq!(filters.len(), 2);
        assert!((filters[0].gain_db - 12.0).abs() < 1e-9);
        assert!((filters[0].response_db(31.0, 44_100) - 12.0).abs() < 0.1);
        assert!((filters[1].response_db(1_000.0, 44_100) + 3.0).abs() < 0.1);
    }
}
