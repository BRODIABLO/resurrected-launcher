//! The League product record (#409): everything that says which product's League this
//! launcher runs. Logic reads [`LEAGUE`]; it never names the product itself.

/// One product's League: its service project, installs and the file names and formats
/// it shares with the game. All of it is fixed by released builds and installs.
pub struct League {
    /// The service's project id: the catalog product id of the Standard release.
    pub project: &'static str,
    /// Standard's mod folder, which the League never shares.
    pub standard_folder: &'static str,
    /// The League's own product id, so its installed-release record never replaces
    /// Standard's.
    pub product: &'static str,
    /// The League's mod folder and save folder.
    pub folder: &'static str,
    /// The exact `modinfo.json` naming `folder`, at the mod root and in `<folder>.mpq`.
    pub modinfo: &'static [u8],
    pub modinfo_sha256: &'static str,
    /// Where global plugins and patches wait during a League game, relative to the game.
    pub held: &'static str,
    /// The variable that hands the game its run id.
    pub run_env: &'static str,
    /// The departure marker the game writes.
    pub session_file: &'static str,
    /// The game's challenge facts files are `<facts_prefix>-<mode>.txt`.
    pub facts_prefix: &'static str,
    /// Line 1 of a facts file.
    pub facts_header: &'static str,
    /// The service's confirmed challenge track, handed to the game, and its line 1.
    pub track_file: &'static str,
    pub track_header: &'static str,
    /// The season's pinned challenge catalog, handed to the game.
    pub catalog_file: &'static str,
}

/// The League this launcher runs: PD2R's. `src/league.json` is the UI's part of it.
pub const LEAGUE: League = League {
    project: "pd2r",
    standard_folder: "PD2Resurrected",
    product: "pd2r-alpha",
    folder: "PD2RLeague",
    // As PD2R's Alpha staging (`tools/alpha_stage.py`) writes it.
    modinfo: b"{\n  \"name\": \"PD2RLeague\",\n  \"savepath\": \"PD2RLeague/\"\n}",
    modinfo_sha256: "d757587159e1cefbb9683e6dd2fd24b032800a6a7aff1697445dc144d3f96fed",
    held: "d2rloader/pd2r-league-held",
    run_env: "PD2R_ALPHA_RUN",
    session_file: "pd2r-session.json",
    facts_prefix: "pd2r-challenges",
    facts_header: "pd2r-challenge-facts 1",
    track_file: "pd2r-challenges-track.txt",
    track_header: "pd2r-challenge-track 1",
    catalog_file: "pd2r-challenges-catalog.json",
};

impl League {
    /// The service route of `rest` in this League's project. Every League and market
    /// call goes through here.
    pub fn route(&self, rest: &str) -> String {
        format!("/v1/projects/{}/{rest}", self.project)
    }

    /// The route of `what` for one season line.
    pub fn season_route(&self, season: &str, mode: &str, what: &str) -> String {
        self.route(&format!("seasons/{season}/{mode}/{what}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_name_the_project() {
        assert_eq!(LEAGUE.route("access"), "/v1/projects/pd2r/access");
        assert_eq!(
            LEAGUE.season_route("alpha-1", "softcore", "launch"),
            "/v1/projects/pd2r/seasons/alpha-1/softcore/launch"
        );
    }

    #[test]
    fn the_ui_record_is_this_record() {
        let ui: serde_json::Value =
            serde_json::from_str(include_str!("../../../src/league.json")).unwrap();
        assert_eq!(
            ui,
            serde_json::json!({"project": LEAGUE.project, "product": LEAGUE.product,
                "folder": LEAGUE.folder, "held": LEAGUE.held})
        );
    }
}
