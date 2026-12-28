use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use transit_registry::stops::{GtfsStopRef, StopPlacement};

use super::StopNameOptions;

/// Composable, language-aware stop and station naming policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamePolicy {
    /// Human-readable policy name (e.g. `"generic"`, `"polish"`, `"finnish"`, `"german"`).
    pub name: String,
    /// Token-level abbreviation expansions applied during `normalize_stop_name`.
    pub abbreviations: Vec<(String, String)>,
    /// Leading prefixes stripped in `normalize_station_name` (lowercase, with trailing space).
    pub station_prefixes: Vec<String>,
    /// Leading operator/mode tokens stripped when computing stop-group keys.
    pub group_prefixes: Vec<String>,
    /// Trailing operator/station tokens stripped when computing stop-group keys.
    pub group_suffix_words: Vec<String>,
    /// Leading prefixes penalized when choosing a canonical merged display name.
    pub noisy_station_prefixes: Vec<String>,
    /// Trailing operator/station tags penalized when choosing a canonical merged display name.
    pub trailing_operator_tags: Vec<String>,
    /// Strip depot prefixes like `"R-2"` (`r-<digits>`) from stop-group keys.
    pub strip_depot_r_prefix: bool,
}

impl Default for NamePolicy {
    fn default() -> Self {
        Self::generic()
    }
}

impl NamePolicy {
    /// Language-neutral baseline normalization (punctuation/case cleanup, no locale abbreviations).
    pub fn generic() -> Self {
        Self {
            name: "generic".to_string(),
            abbreviations: Vec::new(),
            station_prefixes: Vec::new(),
            group_prefixes: vec!["metro".into()],
            group_suffix_words: Vec::new(),
            noisy_station_prefixes: Vec::new(),
            trailing_operator_tags: Vec::new(),
            strip_depot_r_prefix: false,
        }
    }

    /// Normalizes punctuation, whitespace, casing, and configured language abbreviations.
    pub fn normalize_stop_name(&self, raw_name: &str) -> String {
        let cleaned: String = raw_name
            .chars()
            .map(|character| match character {
                '(' | ')' | '[' | ']' | ',' => ' ',
                other => other,
            })
            .collect();
        cleaned
            .trim()
            .to_lowercase()
            .split_whitespace()
            .map(|token| {
                self.abbreviations
                    .iter()
                    .find(|(abbreviation, _)| abbreviation == token)
                    .map(|(_, expanded)| expanded.as_str())
                    .unwrap_or(token)
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Normalizes a station name for merging OSM buildings/platforms/stops into a single `StationId`.
    pub fn normalize_station_name(&self, raw_name: &str) -> String {
        let mut normalized = self.normalize_stop_name(raw_name);
        for prefix in &self.station_prefixes {
            if let Some(rest) = normalized.strip_prefix(prefix.as_str())
                && !rest.is_empty()
            {
                normalized = rest.to_string();
                break;
            }
        }
        normalized
    }

    /// Cleans a GTFS stop's display name and extracts its stop code without duplicating embedded codes.
    pub fn clean_stop_name_and_code(
        &self,
        raw_name: &str,
        raw_stop_code: &str,
        raw_platform_code: &str,
        options: &StopNameOptions,
    ) -> (String, Option<String>) {
        let trimmed_name = raw_name.trim();
        let explicit_code = if !raw_stop_code.trim().is_empty() {
            Some(raw_stop_code.trim())
        } else if !raw_platform_code.trim().is_empty() {
            Some(raw_platform_code.trim())
        } else {
            None
        };

        let format_code = |code: &str| {
            if options.preserve_code_display_casing {
                code.to_string()
            } else {
                code.to_lowercase()
            }
        };

        if let Some(code) = explicit_code {
            let mut display_name = trimmed_name;
            if options.strip_redundant_code_suffix {
                let (prefix, last_token) = strip_last_token(trimmed_name);
                if !prefix.is_empty() && last_token.eq_ignore_ascii_case(code) {
                    display_name = prefix;
                }
            }
            return (display_name.to_string(), Some(format_code(code)));
        }

        if options.strip_extracted_trailing_code {
            let (prefix, last_token) = strip_last_token(trimmed_name);
            if !prefix.is_empty()
                && is_embedded_code_token(last_token, options.trailing_code_min_digits)
            {
                return (prefix.to_string(), Some(format_code(last_token)));
            }
        }

        (trimmed_name.to_string(), None)
    }

    /// Tokenizes a stop name into canonical group-key tokens (with parentheticals, bay codes,
    /// configured prefixes, and configured suffix words stripped). Returns `(tokens, stripped_suffix)`.
    pub fn stop_group_tokens(
        &self,
        raw: &str,
        options: &StopNameOptions,
    ) -> (Vec<String>, bool) {
        let mut without_parentheses = String::with_capacity(raw.len());
        let mut depth = 0u32;
        for character in raw.chars() {
            match character {
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                _ if depth == 0 => without_parentheses.push(character),
                _ => {}
            }
        }
        let normalized = self.normalize_stop_name(&without_parentheses);
        let mut tokens: Vec<String> = normalized.split_whitespace().map(str::to_string).collect();

        if options.strip_group_bay_code
            && tokens.len() > 1
            && let Some(last) = tokens.last()
            && last.len() == 2
            && last.starts_with('0')
            && last.bytes().all(|byte| byte.is_ascii_digit())
        {
            tokens.pop();
        }

        while let Some(first) = tokens.first() {
            let is_depot = self.strip_depot_r_prefix
                && first.starts_with("r-")
                && first.len() > 2
                && first[2..].bytes().all(|byte| byte.is_ascii_digit());
            let is_prefix = self
                .group_prefixes
                .iter()
                .any(|prefix| prefix.eq_ignore_ascii_case(first));
            if (is_depot || is_prefix) && tokens.len() > 1 {
                tokens.remove(0);
            } else {
                break;
            }
        }

        let mut stripped_suffix = false;
        while let Some(last) = tokens.last() {
            let is_suffix = self
                .group_suffix_words
                .iter()
                .any(|suffix| suffix.eq_ignore_ascii_case(last));
            if is_suffix && tokens.len() > 1 {
                tokens.pop();
                stripped_suffix = true;
            } else {
                break;
            }
        }

        (tokens, stripped_suffix)
    }

    /// Computes the canonical stop-group key for hub/sibling transfer linking.
    pub fn stop_group_key(&self, raw: &str, options: &StopNameOptions) -> String {
        let (tokens, _) = self.stop_group_tokens(raw, options);
        tokens.join(" ")
    }

    pub fn has_noisy_station_prefix(&self, name: &str) -> bool {
        let lower = name.trim().to_lowercase();
        self.noisy_station_prefixes
            .iter()
            .any(|prefix| lower.starts_with(prefix.as_str()))
    }

    pub fn has_trailing_operator_tag(&self, name: &str) -> bool {
        let Some(last) = name.split_whitespace().last() else {
            return false;
        };
        self.trailing_operator_tags
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(last))
    }

    /// Picks a clean canonical `display_name` when multiple GTFS stops merge into one stop,
    /// breaking ties using feed priority (lower value = higher priority).
    pub fn choose_merged_display_name(
        &self,
        refs: &[GtfsStopRef],
        priorities: &[u8],
        osm_name: Option<&str>,
        placement: StopPlacement,
    ) -> Option<String> {
        if refs.len() <= 1 {
            return None;
        }
        let first = refs[0].name.trim();
        if !first.is_empty()
            && refs
                .iter()
                .all(|gtfs_ref| gtfs_ref.name.trim().eq_ignore_ascii_case(first))
        {
            return Some(first.to_string());
        }

        let mut stats: HashMap<&str, (usize, u8)> = HashMap::new();
        for (index, gtfs_ref) in refs.iter().enumerate() {
            let trimmed = gtfs_ref.name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let priority = priorities.get(index).copied().unwrap_or(100);
            let entry = stats.entry(trimmed).or_insert((0, priority));
            entry.0 += 1;
            entry.1 = entry.1.min(priority);
        }

        if placement == StopPlacement::OsmStationExact
            && let Some(osm) = osm_name.map(str::trim).filter(|name| !name.is_empty())
            && !osm.contains('(')
            && !self.has_noisy_station_prefix(osm)
            && stats
                .keys()
                .any(|gtfs_name| gtfs_name.eq_ignore_ascii_case(osm))
        {
            return Some(osm.to_string());
        }

        stats
            .into_iter()
            .min_by(
                |(name_a, (count_a, priority_a)), (name_b, (count_b, priority_b))| {
                    let key_a = (
                        name_a.contains('('),
                        self.has_noisy_station_prefix(name_a),
                        self.has_trailing_operator_tag(name_a),
                        name_a.chars().count(),
                        *priority_a,
                        std::cmp::Reverse(*count_a),
                        *name_a,
                    );
                    let key_b = (
                        name_b.contains('('),
                        self.has_noisy_station_prefix(name_b),
                        self.has_trailing_operator_tag(name_b),
                        name_b.chars().count(),
                        *priority_b,
                        std::cmp::Reverse(*count_b),
                        *name_b,
                    );
                    key_a.cmp(&key_b)
                },
            )
            .map(|(name, _)| name.to_string())
    }
}

/// Case-insensitive, leading-zero-tolerant comparison for stop/platform codes.
pub fn codes_conflict(left: Option<&str>, right: Option<&str>) -> bool {
    match (left, right) {
        (Some(left_code), Some(right_code)) => {
            let left_normalized = left_code.trim().to_ascii_lowercase();
            let right_normalized = right_code.trim().to_ascii_lowercase();
            if left_normalized.is_empty() || right_normalized.is_empty() {
                return false;
            }
            left_normalized != right_normalized
                && left_normalized.trim_start_matches('0')
                    != right_normalized.trim_start_matches('0')
        }
        _ => false,
    }
}

fn is_embedded_code_token(token: &str, min_digits: usize) -> bool {
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    (token.len() >= 2 && token.starts_with('0')) || token.len() >= min_digits.max(1)
}

fn strip_last_token(name: &str) -> (&str, &str) {
    let trimmed = name.trim();
    match trimmed.rfind(char::is_whitespace) {
        Some(index) => (trimmed[..index].trim_end(), trimmed[index..].trim_start()),
        None => ("", trimmed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_policy_expands_abbreviations_and_strips_prefixes_without_affecting_generic() {
        let mut custom = NamePolicy::generic();
        custom.name = "custom".to_string();
        custom.abbreviations = vec![("st.".into(), "station".into())];
        custom.station_prefixes = vec!["central ".into()];
        custom.group_suffix_words = vec!["rail".into()];
        custom.strip_depot_r_prefix = true;

        let generic = NamePolicy::generic();
        let options = StopNameOptions::default();

        assert_eq!(custom.normalize_stop_name("St. North"), "station north");
        assert_eq!(generic.normalize_stop_name("St. North"), "st. north");
        assert_eq!(custom.normalize_station_name("Central Hub"), "hub");
        assert_eq!(
            custom.stop_group_key("R-2 Depot East", &options),
            custom.stop_group_key("Depot East", &options)
        );
        assert_eq!(
            custom.stop_group_key("Metro Alpha", &options),
            custom.stop_group_key("Alpha", &options)
        );
        assert_eq!(
            custom.stop_group_key("Alpha Rail", &options),
            custom.stop_group_key("Alpha (Platform 1)", &options)
        );
    }

    #[test]
    fn preserves_code_display_casing_and_compares_case_insensitively() {
        let policy = NamePolicy::generic();
        let options = StopNameOptions::default();
        assert_eq!(
            policy.clean_stop_name_and_code("Harbor 25", "H2527", "", &options),
            ("Harbor 25".to_string(), Some("H2527".to_string()))
        );
        assert!(!codes_conflict(Some("H2527"), Some("h2527")));
        assert!(!codes_conflict(Some("01"), Some("1")));
        assert!(codes_conflict(Some("01"), Some("02")));
    }
}
