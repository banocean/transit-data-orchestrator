use crate::config::NamePolicy;

/// Polish transit naming conventions (ZTM/WTP, MPK, PKP, WKD, SKM, ZKM, GZM).
pub fn polish() -> NamePolicy {
    NamePolicy {
        name: "polish".to_string(),
        abbreviations: vec![
            ("dw.".into(), "dworzec".into()),
            ("pl.".into(), "plac".into()),
            ("al.".into(), "aleja".into()),
            ("os.".into(), "osiedle".into()),
            ("ul.".into(), "ulica".into()),
            ("r.".into(), "rondo".into()),
            ("św.".into(), "świętego".into()),
            ("ks.".into(), "księdza".into()),
            ("gen.".into(), "generała".into()),
        ],
        station_prefixes: vec![
            "dworzec pkp ".into(),
            "stacja kolejowa ".into(),
            "stacja ".into(),
            "pkp ".into(),
        ],
        group_prefixes: vec![
            "metro".into(),
            "pkp".into(),
            "wkd".into(),
            "skm".into(),
            "stacja".into(),
        ],
        group_suffix_words: vec!["wkd".into(), "pkp".into(), "skm".into()],
        noisy_station_prefixes: vec![
            "dworzec pkp ".into(),
            "pkp ".into(),
            "dw. pkp ".into(),
            "stacja ".into(),
        ],
        trailing_operator_tags: vec!["wkd".into(), "pkp".into(), "skm".into()],
        strip_depot_r_prefix: true,
    }
}

/// Finnish transit naming conventions (HSL / VR).
pub fn finnish() -> NamePolicy {
    NamePolicy {
        name: "finnish".to_string(),
        abbreviations: vec![("as.".into(), "asema".into())],
        station_prefixes: Vec::new(),
        group_prefixes: vec!["metro".into()],
        group_suffix_words: vec![
            "asema".into(),
            "as.".into(),
            "rautatieasema".into(),
            "terminaali".into(),
            "tulo".into(),
        ],
        noisy_station_prefixes: Vec::new(),
        trailing_operator_tags: vec!["asema".into()],
        strip_depot_r_prefix: false,
    }
}

/// German and Austrian transit naming conventions (VBB, BVG, Wiener Linien, DB).
pub fn german() -> NamePolicy {
    NamePolicy {
        name: "german".to_string(),
        abbreviations: vec![
            ("str.".into(), "straße".into()),
            ("bhf.".into(), "bahnhof".into()),
            ("bhf".into(), "bahnhof".into()),
            ("hbf.".into(), "hauptbahnhof".into()),
            ("hbf".into(), "hauptbahnhof".into()),
            ("pl.".into(), "platz".into()),
        ],
        station_prefixes: vec!["bahnhof ".into(), "s+u ".into(), "u ".into(), "s ".into()],
        group_prefixes: vec!["s+u".into(), "s".into(), "u".into(), "bahnhof".into()],
        group_suffix_words: vec!["bahnhof".into()],
        noisy_station_prefixes: vec!["s+u ".into()],
        trailing_operator_tags: vec!["bahnhof".into()],
        strip_depot_r_prefix: false,
    }
}

/// Czech and Slovak transit naming conventions (PID, IDS BK).
pub fn czech_slovak() -> NamePolicy {
    NamePolicy {
        name: "czech_slovak".to_string(),
        abbreviations: vec![
            ("nám.".into(), "náměstí".into()),
            ("nádr.".into(), "nádraží".into()),
            ("ul.".into(), "ulice".into()),
        ],
        station_prefixes: vec!["stanice ".into(), "žst. ".into()],
        group_prefixes: vec!["metro".into(), "stanice".into()],
        group_suffix_words: Vec::new(),
        noisy_station_prefixes: vec!["žst. ".into()],
        trailing_operator_tags: Vec::new(),
        strip_depot_r_prefix: false,
    }
}

#[cfg(test)]
mod tests {
    use crate::config::StopNameOptions;

    use super::*;

    #[test]
    fn polish_normalizer_handles_abbreviations_and_depots_without_affecting_generic() {
        let polish_policy = polish();
        let generic_policy = NamePolicy::generic();
        let options = StopNameOptions::default();

        assert_eq!(
            polish_policy.normalize_stop_name("Dw. Centralny"),
            "dworzec centralny"
        );
        assert_eq!(
            polish_policy.normalize_stop_name("R. Daszyńskiego"),
            "rondo daszyńskiego"
        );
        assert_eq!(
            generic_policy.normalize_stop_name("R. Luxemburg"),
            "r. luxemburg"
        );
        assert_eq!(
            polish_policy.normalize_station_name("Dworzec PKP Warszawa Zachodnia"),
            "warszawa zachodnia"
        );
        assert_eq!(
            polish_policy.stop_group_key("R-2 Zajezdnia Praga", &options),
            polish_policy.stop_group_key("Zajezdnia Praga", &options)
        );
        assert_eq!(
            polish_policy.stop_group_key("Metro Politechnika", &options),
            polish_policy.stop_group_key("Politechnika", &options)
        );
        assert_eq!(
            polish_policy.stop_group_key("Warszawa Zachodnia WKD", &options),
            polish_policy.stop_group_key("Warszawa Zachodnia (Peron 9)", &options)
        );
    }

    #[test]
    fn finnish_policy_preserves_code_casing() {
        let policy = finnish();
        let options = StopNameOptions::default();
        assert_eq!(
            policy.clean_stop_name_and_code("Pohjoisranta 25", "H2527", "", &options),
            ("Pohjoisranta 25".to_string(), Some("H2527".to_string()))
        );
    }
}
