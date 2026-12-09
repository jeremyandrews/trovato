#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
pub(crate) mod tests {
    use super::*;
    use crate::theme::colour::{Vision, apca_lc, contrast};

    const HARBOUR: &str = include_str!("../../tests/fixtures/bg27b_themes/harbour/theme.toml");
    const COVE: &str = include_str!("../../tests/fixtures/bg27b_themes/cove/theme.toml");

    /// Harbour's `[[palettes]]` tables, for a test manifest.
    pub(crate) fn harbour_palettes_toml() -> &'static str {
        &HARBOUR[HARBOUR.find("[[palettes]]").unwrap()..]
    }

    fn parse_palettes(manifest: &str) -> Vec<Result<Palette, String>> {
        #[derive(serde::Deserialize)]
        struct Manifest {
            palettes: Vec<ManifestPalette>,
        }
        let manifest: Manifest = toml::from_str(manifest).unwrap();
        manifest
            .palettes
            .into_iter()
            .map(ManifestPalette::check)
            .collect()
    }

    /// Harbour's `bonaccia` and `burrasca`, then Cove's `secca`.
    pub(crate) fn fixtures() -> Vec<Palette> {
        [HARBOUR, COVE]
            .into_iter()
            .flat_map(parse_palettes)
            .map(Result::unwrap)
            .collect()
    }

    /// Every palette a theme in the repository declares: the test fixtures'
    /// and any shipped theme's.
    pub(crate) fn repository_palettes() -> Vec<Palette> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut roots = vec![root.join("../../themes")];
        roots.extend(
            std::fs::read_dir(root.join("tests/fixtures"))
                .unwrap()
                .map(|e| e.unwrap().path()),
        );
        let (themes, refused) = crate::theme::registry::discover_with_refusals(&roots);
        assert!(
            refused
                .iter()
                .all(|(t, _)| !t.machine_name.starts_with("bg27")),
            "{refused:?}"
        );
        let mut palettes: Vec<Palette> = Vec::new();
        for palette in themes.into_iter().flat_map(|t| t.schema.palettes) {
            if !palettes.contains(&palette) {
                palettes.push(palette);
            }
        }
        assert!(palettes.len() >= 3, "the fixtures at least");
        palettes
    }

    #[test]
    fn every_fixture_palette_passes_and_reports_body_text_apca() {
        for palette in repository_palettes() {
            palette.check().unwrap();
            for mode in Mode::ALL {
                let t = palette.tokens(mode);
                println!(
                    "{} {}: body text APCA Lc {:.1} on --page, {:.1} on --surface",
                    palette.id,
                    mode.as_str(),
                    apca_lc(t.text.to_linear(), t.page.to_linear()),
                    apca_lc(t.text.to_linear(), t.surface.to_linear()),
                );
            }
        }
    }

    fn oklch(l: f64, c: f64, h: f64) -> Oklch {
        Oklch { l, c, h }
    }

    #[test]
    fn a_palette_breaking_a_rule_is_refused_naming_it() {
        type Break = fn(&mut Tokens);
        let cases: &[(Mode, Break, &str)] = &[
            (
                Mode::Light,
                |t| t.accent = oklch(0.6, 0.35, 150.0),
                "--accent is outside the sRGB gamut",
            ),
            (
                Mode::Light,
                |t| t.surface_header = oklch(0.6, 0.03, 230.0),
                "light mode needs every surface at 0.5 or more",
            ),
            (
                Mode::Dark,
                |t| t.surface_code = oklch(0.5, 0.01, 250.0),
                "dark mode needs every surface at 0.05 or less",
            ),
            (
                Mode::Dark,
                |t| t.page = oklch(0.17, 0.01, 240.0),
                "--page lightness 0.170 is under 0.18",
            ),
            (
                Mode::Dark,
                |t| t.text = oklch(0.96, 0.01, 230.0),
                "--text lightness 0.960 is over 0.95",
            ),
            (
                Mode::Dark,
                |t| (t.page, t.text) = (oklch(0.18, 0.0, 0.0), oklch(0.95, 0.0, 0.0)),
                "body text needs 7:1 to 15:1 in dark mode",
            ),
            (Mode::Dark, |t| t.text = oklch(0.78, 0.01, 230.0), "APCA"),
            (
                Mode::Light,
                |t| t.text = oklch(0.5, 0.02, 240.0),
                "body text needs 7:1",
            ),
            (
                Mode::Light,
                |t| t.text_muted = oklch(0.6, 0.02, 240.0),
                "--text-muted on --page",
            ),
            (
                Mode::Dark,
                |t| t.text_faint = oklch(0.6, 0.02, 235.0),
                "--text-faint on --page",
            ),
            (
                Mode::Light,
                |t| t.diff_del = oklch(0.7, 0.06, 20.0),
                "--text on --diff-del",
            ),
            (
                Mode::Light,
                |t| t.ok = oklch(0.62, 0.19, 27.0),
                "--ok and --error are",
            ),
            (
                Mode::Dark,
                |t| t.diff_add = t.diff_del,
                "--diff-add and --diff-del are",
            ),
            (
                Mode::Light,
                |t| t.accent = oklch(0.7, 0.1, 235.0),
                "--accent on --page",
            ),
        ];
        let base = fixtures().remove(0);
        for (mode, breaks, rule) in cases {
            let mut palette = base.clone();
            breaks(match mode {
                Mode::Light => &mut palette.light,
                Mode::Dark => &mut palette.dark,
            });
            let reason = palette.check().unwrap_err();
            assert!(
                reason.starts_with(&format!("palette bonaccia, {}: ", mode.as_str()))
                    && reason.contains(rule),
                "{rule}: {reason}"
            );
        }
    }

    #[test]
    fn a_palette_missing_a_token_or_not_written_in_oklch_is_refused() {
        let fixture = harbour_palettes_toml();
        for (from, to, reason) in [
            ("text-faint = ", "# ", "missing field `text-faint`"),
            ("text = \"oklch(0.26", "text = \"oklch(26%", "oklch(L C H)"),
            ("surface = ", "surfaces = ", "unknown field `surfaces`"),
            (
                "[palettes.dark]",
                "[palettes.night]",
                "has no dark token set",
            ),
        ] {
            assert!(fixture.contains(from), "{from}");
            let refused = parse_palettes(&fixture.replacen(from, to, 1)).remove(0);
            let refused = refused.unwrap_err();
            assert!(refused.starts_with("palette bonaccia"), "{refused}");
            assert!(refused.contains(reason), "{reason}: {refused}");
        }
    }

    /// Body text is held to 7:1 in every simulation, not only for typical
    /// vision: this blue passes on the red diff tint until protanopia
    /// darkens the tint.
    #[test]
    fn body_text_is_checked_in_every_simulation() {
        let mut palette = fixtures().remove(0);
        palette.light.text = oklch(0.32, 0.18, 270.0);
        let (text, tint) = (
            palette.light.text.to_linear(),
            palette.light.diff_del.to_linear(),
        );
        let typical = contrast(text, tint);
        let protan = contrast(
            Vision::Protanopia.simulate(text),
            Vision::Protanopia.simulate(tint),
        );
        assert!(typical >= 7.0 && protan < 7.0, "{typical} {protan}");
        let reason = palette.check().unwrap_err();
        assert!(
            reason.contains("--text on --diff-del") && reason.contains("under protanopia"),
            "{reason}"
        );
    }
}
