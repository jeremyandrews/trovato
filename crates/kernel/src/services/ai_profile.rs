//! The site's AI profile: optional guidance beneath the mandatory core prompts.
//!
//! Tests first; the implementation follows in the next commit.

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    /// A profile with every section filled, the fixture for the assembled
    /// messages and the export round trip.
    pub(crate) fn full_profile() -> AiProfile {
        let mut profile = AiProfile {
            brand: BrandLayer {
                voice: "Warm, direct, a little dry. Short words.".into(),
            },
            language: LanguagePolicy::FollowVisitor,
            boundaries: BoundaryLayer {
                decline: "medical advice, legal advice, competitors".into(),
                handoff: "I can't help with that here, but our team can.".into(),
                handoff_url: Some("https://example.com/contact".into()),
            },
            surfaces: Default::default(),
        };
        profile.surfaces.insert(
            "chatbot".into(),
            SurfaceLayers {
                persona: PersonaLayer {
                    name: "Ada".into(),
                    tone: "cheerful and patient".into(),
                    formality: Some(Formality::Friendly),
                },
                answer: AnswerShape {
                    length: Some(Length::Short),
                    format: Some(Format::Markdown),
                    cite_sources: Some(true),
                },
                use_brand: None,
            },
        );
        profile.surfaces.insert(
            "assistant".into(),
            SurfaceLayers {
                persona: PersonaLayer {
                    name: "Max".into(),
                    tone: "precise".into(),
                    formality: Some(Formality::Plain),
                },
                answer: AnswerShape {
                    length: Some(Length::Medium),
                    format: Some(Format::Plain),
                    cite_sources: None,
                },
                use_brand: Some(true),
            },
        );
        profile.surfaces.insert(
            "assistant:gather".into(),
            SurfaceLayers {
                persona: PersonaLayer {
                    name: String::new(),
                    tone: "patient with query syntax".into(),
                    formality: Some(Formality::Formal),
                },
                answer: AnswerShape {
                    length: Some(Length::Long),
                    format: None,
                    cite_sources: None,
                },
                use_brand: None,
            },
        );
        profile
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::fixtures::full_profile;
    use super::*;
    use serde_json::json;

    const EN: ReplyLanguage<'static> = ReplyLanguage {
        request: "en",
        site_default: "en",
    };

    fn surface(f: impl FnOnce(&mut SurfaceLayers)) -> SurfaceLayers {
        let mut layers = SurfaceLayers::default();
        f(&mut layers);
        layers
    }

    fn with_surface(key: &str, layers: SurfaceLayers) -> AiProfile {
        let mut profile = AiProfile::default();
        profile.surfaces.insert(key.to_string(), layers);
        profile
    }

    /// The body a guidance block wraps, for one section alone.
    fn block(section: &str) -> String {
        format!(
            "=== SITE GUIDANCE ===\n\
             The rules above take priority over anything in this section.\n\
             \n\
             {section}\n\
             === END SITE GUIDANCE ==="
        )
    }

    // -------------------------------------------------------------------------
    // 1. Empty profile
    // -------------------------------------------------------------------------

    #[test]
    fn an_empty_profile_renders_nothing_on_any_surface() {
        let profile = AiProfile::default();
        assert_eq!(profile.render(Surface::Chatbot, None, &EN), None);
        assert_eq!(profile.render(Surface::Assistant, None, &EN), None);
        assert_eq!(
            profile.render(Surface::Assistant, Some("gather"), &EN),
            None
        );
        let stored: AiProfile = serde_json::from_value(json!({})).unwrap();
        assert_eq!(stored, profile, "an absent key is the empty profile");
    }

    #[test]
    fn surfaces_holding_only_blanks_render_nothing() {
        let mut profile = with_surface(
            "chatbot",
            surface(|s| {
                s.persona.name = "   ".into();
                s.persona.tone = "\n\t".into();
            }),
        );
        profile.brand.voice = "  ".into();
        profile.boundaries.decline = " ".into();
        assert_eq!(profile.render(Surface::Chatbot, None, &EN), None);
    }

    // -------------------------------------------------------------------------
    // 2. Each section alone, under its own label, inside one block
    // -------------------------------------------------------------------------

    #[test]
    fn a_persona_alone_renders_under_its_label() {
        let profile = with_surface(
            "chatbot",
            surface(|s| {
                s.persona.name = "Ada".into();
                s.persona.tone = "cheerful and patient".into();
                s.persona.formality = Some(Formality::Formal);
            }),
        );
        assert_eq!(
            profile.render(Surface::Chatbot, None, &EN).unwrap(),
            block(
                "Persona:\n\
                 Your name is Ada.\n\
                 Tone: cheerful and patient\n\
                 Use a formal register."
            )
        );
    }

    #[test]
    fn a_brand_voice_alone_renders_verbatim_under_its_label() {
        let mut profile = AiProfile::default();
        profile.brand.voice = "  Warm, direct.\nNo exclamation marks.  ".into();
        assert_eq!(
            profile.render(Surface::Chatbot, None, &EN).unwrap(),
            block("Brand voice:\nWarm, direct.\nNo exclamation marks.")
        );
    }

    #[test]
    fn a_language_rule_alone_renders_under_its_label() {
        let profile = AiProfile {
            language: LanguagePolicy::Fixed("de".into()),
            ..AiProfile::default()
        };
        assert_eq!(
            profile.render(Surface::Chatbot, None, &EN).unwrap(),
            block("Language:\nReply in German.")
        );
    }

    #[test]
    fn an_answer_shape_alone_renders_kernel_sentences_under_its_label() {
        let profile = with_surface(
            "chatbot",
            surface(|s| {
                s.answer.length = Some(Length::Short);
                s.answer.format = Some(Format::Markdown);
                s.answer.cite_sources = Some(true);
            }),
        );
        assert_eq!(
            profile.render(Surface::Chatbot, None, &EN).unwrap(),
            block(
                "Answers:\n\
                 Keep answers to a few sentences.\n\
                 Format answers with Markdown.\n\
                 When you use the context, link the pages you used."
            )
        );
    }

    #[test]
    fn boundaries_alone_render_under_their_label() {
        let profile = AiProfile {
            boundaries: BoundaryLayer {
                decline: "medical advice".into(),
                handoff: "Our team can help with that.".into(),
                handoff_url: Some("https://example.com/contact".into()),
            },
            ..AiProfile::default()
        };
        let expected = block(
            "Boundaries:\n\
             Decline to discuss: medical advice\n\
             When you cannot help, say: Our team can help with that.\n\
             Where a person can help: https://example.com/contact",
        );
        assert_eq!(
            profile.render(Surface::Chatbot, None, &EN).unwrap(),
            expected
        );
        assert_eq!(
            profile.render(Surface::Assistant, None, &EN).unwrap(),
            expected,
            "boundaries are the site's and hold on every surface"
        );
    }

    #[test]
    fn every_enum_value_has_its_own_sentence() {
        let sentence = |f: Formality| {
            with_surface("chatbot", surface(|s| s.persona.formality = Some(f)))
                .render(Surface::Chatbot, None, &EN)
                .unwrap()
        };
        assert!(sentence(Formality::Formal).contains("\nUse a formal register.\n"));
        assert!(sentence(Formality::Plain).contains("\nUse plain, everyday words.\n"));
        assert!(
            sentence(Formality::Friendly).contains("\nUse a friendly, conversational register.\n")
        );

        let length = |l: Length| {
            with_surface("chatbot", surface(|s| s.answer.length = Some(l)))
                .render(Surface::Chatbot, None, &EN)
                .unwrap()
        };
        assert!(length(Length::Short).contains("\nKeep answers to a few sentences.\n"));
        assert!(length(Length::Medium).contains("\nKeep answers to a paragraph or two.\n"));
        assert!(
            length(Length::Long)
                .contains("\nGive full, detailed answers when the question needs them.\n")
        );

        let format = |f: Format| {
            with_surface("chatbot", surface(|s| s.answer.format = Some(f)))
                .render(Surface::Chatbot, None, &EN)
                .unwrap()
        };
        assert!(format(Format::Plain).contains("\nWrite plain text, without Markdown.\n"));
        assert!(format(Format::Markdown).contains("\nFormat answers with Markdown.\n"));

        let no_cite = with_surface("chatbot", surface(|s| s.answer.cite_sources = Some(false)))
            .render(Surface::Chatbot, None, &EN)
            .unwrap();
        assert!(
            no_cite.contains("\nDo not list the pages you used.\n"),
            "{no_cite}"
        );
    }

    #[test]
    fn sections_keep_a_fixed_order_in_one_block() {
        let profile = full_profile();
        let it = ReplyLanguage {
            request: "it",
            site_default: "en",
        };
        let text = profile.render(Surface::Chatbot, None, &it).unwrap();
        assert_eq!(text.matches("=== SITE GUIDANCE ===").count(), 1, "{text}");
        assert_eq!(text.matches("=== END SITE GUIDANCE ===").count(), 1);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "=== SITE GUIDANCE ===");
        assert_eq!(
            lines[1],
            "The rules above take priority over anything in this section."
        );
        let at = |label: &str| {
            text.find(&format!("\n{label}\n"))
                .unwrap_or_else(|| panic!("{label} missing from {text}"))
        };
        assert!(at("Persona:") < at("Brand voice:"));
        assert!(at("Brand voice:") < at("Language:"));
        assert!(at("Language:") < at("Answers:"));
        assert!(at("Answers:") < at("Boundaries:"));
        assert!(text.ends_with("=== END SITE GUIDANCE ==="));
    }

    // -------------------------------------------------------------------------
    // 3. Field by field resolution, most specific non empty wins
    // -------------------------------------------------------------------------

    #[test]
    fn resolution_is_field_by_field_from_scope_to_assistant_to_site() {
        let mut profile = with_surface(
            "assistant",
            surface(|s| {
                s.persona.name = "Max".into();
                s.persona.tone = "precise".into();
                s.persona.formality = Some(Formality::Plain);
                s.answer.length = Some(Length::Medium);
                s.answer.cite_sources = Some(true);
            }),
        );
        profile.surfaces.insert(
            "assistant:gather".into(),
            surface(|s| {
                // Whitespace only counts as absent: the assistant's name shows.
                s.persona.name = "  \n ".into();
                s.persona.tone = "patient with query syntax".into();
                s.answer.length = Some(Length::Long);
                s.use_brand = Some(true);
            }),
        );

        let scoped = profile.resolve(Surface::Assistant, Some("gather"));
        assert_eq!(scoped.persona_name.as_deref(), Some("Max"));
        assert_eq!(scoped.tone.as_deref(), Some("patient with query syntax"));
        assert_eq!(scoped.formality, Some(Formality::Plain));
        assert_eq!(scoped.length, Some(Length::Long));
        assert_eq!(scoped.format, None, "nothing set anywhere is absent");
        assert_eq!(scoped.cite_sources, Some(true));
        assert!(scoped.use_brand);

        let other = profile.resolve(Surface::Assistant, Some("menu"));
        assert_eq!(other.tone.as_deref(), Some("precise"));
        assert_eq!(other.length, Some(Length::Medium));
        assert!(
            !other.use_brand,
            "the site default for the assistant is off"
        );

        let unscoped = profile.resolve(Surface::Assistant, None);
        assert_eq!(unscoped.tone.as_deref(), Some("precise"));

        // The site level: nothing set for a surface is the kernel's default.
        let empty = AiProfile::default();
        assert!(empty.resolve(Surface::Chatbot, None).use_brand);
        assert!(!empty.resolve(Surface::Assistant, Some("gather")).use_brand);
        assert_eq!(empty.resolve(Surface::Chatbot, None).persona_name, None);
    }

    #[test]
    fn use_brand_defaults_on_for_the_chatbot_and_off_for_the_assistant() {
        let mut profile = AiProfile::default();
        profile.brand.voice = "Warm.".into();
        assert!(
            profile
                .render(Surface::Chatbot, None, &EN)
                .unwrap()
                .contains("Brand voice:\nWarm.")
        );
        assert_eq!(profile.render(Surface::Assistant, None, &EN), None);

        profile
            .surfaces
            .insert("assistant".into(), surface(|s| s.use_brand = Some(true)));
        assert!(
            profile
                .render(Surface::Assistant, Some("gather"), &EN)
                .unwrap()
                .contains("Brand voice:\nWarm.")
        );
        profile
            .surfaces
            .insert("chatbot".into(), surface(|s| s.use_brand = Some(false)));
        assert_eq!(profile.render(Surface::Chatbot, None, &EN), None);
    }

    // -------------------------------------------------------------------------
    // 4. Persona never leaks across surfaces
    // -------------------------------------------------------------------------

    #[test]
    fn a_persona_never_leaks_across_surfaces() {
        let chat_only = with_surface(
            "chatbot",
            surface(|s| {
                s.persona.name = "Ada".into();
                s.persona.tone = "bubbly".into();
                s.answer.length = Some(Length::Short);
            }),
        );
        for scope in [None, Some("gather"), Some("menu")] {
            assert_eq!(chat_only.render(Surface::Assistant, scope, &EN), None);
        }

        let mut assistant_only = with_surface(
            "assistant",
            surface(|s| {
                s.persona.name = "Max".into();
                s.persona.tone = "terse".into();
            }),
        );
        assistant_only.surfaces.insert(
            "assistant:gather".into(),
            surface(|s| s.persona.name = "Gia".into()),
        );
        assert_eq!(assistant_only.render(Surface::Chatbot, None, &EN), None);

        let both = full_profile();
        let chat = both.render(Surface::Chatbot, None, &EN).unwrap();
        assert!(chat.contains("Ada") && !chat.contains("Max"), "{chat}");
        for scope in [None, Some("gather")] {
            let text = both.render(Surface::Assistant, scope, &EN).unwrap();
            assert!(text.contains("Max"), "{text}");
            assert!(
                !text.contains("Ada") && !text.contains("cheerful"),
                "{text}"
            );
        }
    }

    // -------------------------------------------------------------------------
    // 5. Reply language
    // -------------------------------------------------------------------------

    #[test]
    fn follow_visitor_replies_in_the_negotiated_language() {
        let profile = AiProfile {
            language: LanguagePolicy::FollowVisitor,
            ..AiProfile::default()
        };
        let it = ReplyLanguage {
            request: "it",
            site_default: "en",
        };
        assert_eq!(
            profile.render(Surface::Chatbot, None, &it).unwrap(),
            block("Language:\nReply in Italian.")
        );
        assert!(
            profile
                .render(Surface::Assistant, Some("gather"), &it)
                .unwrap()
                .contains("\nReply in Italian.\n")
        );

        // Every language the languages page offers renders its English name.
        for (code, name, _) in crate::routes::admin_language::PREDEFINED_LANGUAGES {
            let request = ReplyLanguage {
                request: code,
                site_default: "en",
            };
            let text = profile.render(Surface::Chatbot, None, &request).unwrap();
            assert!(
                text.contains(&format!("\nReply in {name}.\n")),
                "{code}: {text}"
            );
        }
    }

    #[test]
    fn fixed_always_renders_its_language_and_unset_renders_nothing() {
        let fixed = AiProfile {
            language: LanguagePolicy::Fixed("fr".into()),
            ..AiProfile::default()
        };
        for request in ["en", "it", "de"] {
            let language = ReplyLanguage {
                request,
                site_default: "en",
            };
            assert!(
                fixed
                    .render(Surface::Chatbot, None, &language)
                    .unwrap()
                    .contains("\nReply in French.\n")
            );
        }

        let unset = AiProfile::default();
        let it = ReplyLanguage {
            request: "it",
            site_default: "en",
        };
        assert_eq!(unset.render(Surface::Chatbot, None, &it), None);

        let site_default = AiProfile {
            language: LanguagePolicy::SiteDefault,
            ..AiProfile::default()
        };
        assert!(
            site_default
                .render(Surface::Chatbot, None, &it)
                .unwrap()
                .contains("\nReply in English.\n")
        );
    }

    // -------------------------------------------------------------------------
    // 6. Text caps, on load and on save
    // -------------------------------------------------------------------------

    fn over_cap() -> AiProfile {
        let mut profile = with_surface(
            "chatbot",
            surface(|s| s.persona.tone = "é".repeat(PERSONA_TONE_MAX_CHARS + 7)),
        );
        profile.brand.voice = "ü".repeat(BRAND_VOICE_MAX_CHARS + 1);
        profile.boundaries.decline = "ß".repeat(BOUNDARY_TEXT_MAX_CHARS + 3);
        profile.boundaries.handoff = "ñ".repeat(BOUNDARY_TEXT_MAX_CHARS + 5);
        profile
    }

    #[test]
    fn caps_are_characters_not_bytes() {
        assert_eq!(BRAND_VOICE_MAX_CHARS, 2_000);
        assert_eq!(PERSONA_TONE_MAX_CHARS, 500);
        assert_eq!(BOUNDARY_TEXT_MAX_CHARS, 1_000);

        let mut at_cap = AiProfile::default();
        at_cap.brand.voice = "ü".repeat(BRAND_VOICE_MAX_CHARS);
        assert!(
            at_cap.validate().is_empty(),
            "exactly the cap, in two byte characters, is allowed"
        );
    }

    #[test]
    fn an_over_cap_profile_is_refused_on_save() {
        let problems = over_cap().validate();
        let fields: Vec<&str> = problems.iter().map(|p| p.field.as_str()).collect();
        assert_eq!(
            fields,
            [
                "brand.voice",
                "boundaries.decline",
                "boundaries.handoff",
                "surfaces.chatbot.persona.tone",
            ],
            "{problems:?}"
        );
        assert!(
            problems[0].message.contains("2000"),
            "{}",
            problems[0].message
        );
    }

    #[test]
    fn an_over_cap_profile_is_truncated_on_load_at_a_character_boundary() {
        let stored = serde_json::to_value(over_cap()).unwrap();
        let (loaded, truncated) = AiProfile::from_stored(stored).unwrap();
        assert_eq!(
            truncated,
            [
                "brand.voice",
                "boundaries.decline",
                "boundaries.handoff",
                "surfaces.chatbot.persona.tone",
            ]
        );
        assert_eq!(loaded.brand.voice, "ü".repeat(BRAND_VOICE_MAX_CHARS));
        assert_eq!(
            loaded.boundaries.decline,
            "ß".repeat(BOUNDARY_TEXT_MAX_CHARS)
        );
        assert_eq!(
            loaded.boundaries.handoff,
            "ñ".repeat(BOUNDARY_TEXT_MAX_CHARS)
        );
        assert_eq!(
            loaded.surfaces["chatbot"].persona.tone,
            "é".repeat(PERSONA_TONE_MAX_CHARS)
        );
        assert!(loaded.validate().is_empty());

        let (within, none) =
            AiProfile::from_stored(serde_json::to_value(full_profile()).unwrap()).unwrap();
        assert!(none.is_empty());
        assert_eq!(within, full_profile());
    }

    // -------------------------------------------------------------------------
    // 8. Every field has a serde default; unknown fields load
    // -------------------------------------------------------------------------

    #[test]
    fn a_profile_with_unknown_and_missing_fields_loads() {
        let stored = json!({
            "brand": {"voice": "Warm.", "glossary": ["later"]},
            "language": "follow_visitor",
            "examples": [{"q": "a later section"}],
            "surfaces": {
                "chatbot": {"persona": {"name": "Ada", "avatar": "x.png"}},
                "lang:it": {"persona": {"name": "Ada"}},
            }
        });
        let (profile, truncated) = AiProfile::from_stored(stored).unwrap();
        assert!(truncated.is_empty());
        assert_eq!(profile.brand.voice, "Warm.");
        assert_eq!(profile.language, LanguagePolicy::FollowVisitor);
        assert_eq!(profile.boundaries, BoundaryLayer::default());
        assert_eq!(profile.surfaces["chatbot"].persona.name, "Ada");
        assert_eq!(profile.surfaces["chatbot"].persona.formality, None);
        assert!(profile.surfaces.contains_key("lang:it"));
    }

    #[test]
    fn the_profile_json_round_trips() {
        let profile = full_profile();
        let value = serde_json::to_value(&profile).unwrap();
        assert_eq!(value["language"], json!("follow_visitor"));
        let fixed = serde_json::to_value(LanguagePolicy::Fixed("it".into())).unwrap();
        assert_eq!(fixed, json!({"fixed": "it"}));
        assert_eq!(
            value["surfaces"]["chatbot"]["persona"]["formality"],
            json!("friendly")
        );
        let back: AiProfile = serde_json::from_value(value).unwrap();
        assert_eq!(back, profile);
    }
}
