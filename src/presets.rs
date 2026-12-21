//! Built-in Lavalink v4 filter settings.
use crate::protocol::{EqualizerBand, Filters, LowPass, Rotation, Timescale};

const PRESETS: &[(&str, fn() -> Filters)] = &[
    ("flat", flat),
    ("bassboost", bassboost),
    ("nightcore", nightcore),
    ("vaporwave", vaporwave),
    ("8d", eight_d),
    ("podcast", podcast),
    ("soft", soft),
];

pub fn lookup_preset(name: &str) -> Option<Filters> {
    PRESETS
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name.trim()))
        .map(|(_, build)| build())
}

pub fn list_presets() -> Vec<&'static str> {
    PRESETS.iter().map(|&(name, _)| name).collect()
}

pub fn flat() -> Filters {
    Filters::default()
}

fn equalized(gains: [f32; 15]) -> Filters {
    Filters {
        equalizer: Some(
            gains
                .into_iter()
                .enumerate()
                .map(|(band, gain)| EqualizerBand {
                    band: band as u8,
                    gain,
                })
                .collect(),
        ),
        ..flat()
    }
}

pub fn bassboost() -> Filters {
    equalized([
        0.45, 0.4, 0.32, 0.2, 0.1, 0.05, 0., 0., 0., 0., 0., 0., 0., 0., 0.,
    ])
}

pub fn podcast() -> Filters {
    // Reduce rumble and emphasize the speech presence range.
    equalized([
        -0.2, -0.16, -0.1, -0.05, 0., 0., 0., 0.04, 0.08, 0.12, 0.15, 0.1, 0.04, 0., 0.,
    ])
}

fn tempo(speed: f64, pitch: f64) -> Filters {
    Filters {
        timescale: Some(Timescale {
            speed: Some(speed),
            pitch: Some(pitch),
            rate: None,
        }),
        ..flat()
    }
}

pub fn nightcore() -> Filters {
    tempo(1.25, 1.2)
}
pub fn vaporwave() -> Filters {
    tempo(0.85, 0.8)
}

pub fn eight_d() -> Filters {
    Filters {
        rotation: Some(Rotation {
            rotation_hz: Some(0.2),
        }),
        ..flat()
    }
}

pub fn soft() -> Filters {
    Filters {
        low_pass: Some(LowPass {
            smoothing: Some(10.0),
        }),
        ..flat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_round_trips_case_insensitively() {
        assert_eq!(
            list_presets(),
            [
                "flat",
                "bassboost",
                "nightcore",
                "vaporwave",
                "8d",
                "podcast",
                "soft"
            ]
        );
        for name in list_presets() {
            let f = lookup_preset(name).unwrap();
            assert_eq!(lookup_preset(&name.to_uppercase()).unwrap(), f);
            assert_eq!(f == Filters::default(), name == "flat");
        }
        assert_eq!(lookup_preset("unknown"), None);
        assert_eq!(lookup_preset(""), None);
    }

    #[test]
    fn equalizers_cover_valid_bands() {
        for f in [bassboost(), podcast()] {
            let bands = f.equalizer.unwrap();
            assert_eq!(bands.len(), 15);
            for (i, band) in bands.iter().enumerate() {
                assert_eq!(band.band as usize, i);
                assert!((-0.25..=1.0).contains(&band.gain));
            }
        }
        assert!(bassboost().equalizer.unwrap()[0].gain > 0.);
        assert!(podcast().equalizer.unwrap()[0].gain < 0.);
    }

    #[test]
    fn effects_use_v4_fields() {
        let fast = nightcore().timescale.unwrap();
        let slow = vaporwave().timescale.unwrap();
        assert!(fast.speed.unwrap() > 1. && fast.pitch.unwrap() > 1.);
        assert!(slow.speed.unwrap() < 1. && slow.pitch.unwrap() < 1.);
        assert_eq!(
            serde_json::to_value(eight_d()).unwrap()["rotation"]["rotationHz"],
            0.2
        );
        assert_eq!(
            serde_json::to_value(soft()).unwrap()["lowPass"]["smoothing"],
            10.0
        );
    }
}
