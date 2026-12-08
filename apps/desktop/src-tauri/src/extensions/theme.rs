use super::ExtensionError;
use std::collections::BTreeMap;

const NEBULA: &str = include_str!("../../../../../packages/design-system/src/nebula.css");

pub(super) const COLOR_TOKENS: &[&str] = &[
    "--nebula-canvas",
    "--nebula-panel",
    "--nebula-rail",
    "--nebula-raised",
    "--nebula-border",
    "--nebula-text",
    "--nebula-muted",
    "--nebula-accent",
    "--nebula-cyan",
    "--nebula-danger",
    "--nebula-terminal-failure",
    "--nebula-terminal-failure-text",
    "--nebula-accent-border",
    "--nebula-active",
    "--nebula-hover",
    "--nebula-scrim",
];

fn declared_colors() -> impl Iterator<Item = (&'static str, &'static str)> {
    NEBULA.lines().filter_map(|line| {
        let (key, value) = line.trim().split_once(':')?;
        let value = value.trim().strip_suffix(';')?;
        let digits = value.strip_prefix('#')?;
        (key.starts_with("--nebula-") && digits.bytes().all(|digit| digit.is_ascii_hexdigit()))
            .then_some((key, value))
    })
}

fn luminance(value: &str) -> Option<f64> {
    let digits = value.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let color = u32::from_str_radix(digits, 16).ok()?;
    let channel = |shift: u32| {
        let value = f64::from((color >> shift) & 255) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    Some(0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0))
}

pub(super) fn check_contrast(overrides: &BTreeMap<String, String>) -> Result<(), ExtensionError> {
    let mut colors: BTreeMap<_, _> = declared_colors().collect();
    for (key, value) in overrides {
        if !COLOR_TOKENS.contains(&key.as_str()) {
            return Err(ExtensionError::UnknownToken);
        }
        if luminance(value).is_none() {
            return Err(ExtensionError::InvalidManifest);
        }
        colors.insert(key.as_str(), value.as_str());
    }
    for (text, background, minimum) in [
        ("--nebula-text", "--nebula-canvas", 4.5),
        ("--nebula-text", "--nebula-panel", 4.5),
        ("--nebula-text", "--nebula-raised", 4.5),
        ("--nebula-muted", "--nebula-canvas", 4.5),
        ("--nebula-muted", "--nebula-panel", 4.5),
        ("--nebula-accent", "--nebula-canvas", 3.0),
    ] {
        let color = |key| {
            colors
                .get(key)
                .and_then(|value| luminance(value))
                .ok_or(ExtensionError::InvalidManifest)
        };
        let (text, background) = (color(text)?, color(background)?);
        if (text.max(background) + 0.05) / (text.min(background) + 0.05) < minimum {
            return Err(ExtensionError::ContrastTooLow);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn color_tokens_match_nebula_and_defaults_pass_contrast() {
        assert_eq!(
            declared_colors()
                .map(|(name, _)| name)
                .collect::<BTreeSet<_>>(),
            COLOR_TOKENS.iter().copied().collect()
        );
        assert_eq!(check_contrast(&BTreeMap::new()), Ok(()));
    }
}
