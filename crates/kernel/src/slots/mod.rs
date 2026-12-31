//! Provider slots (B315, `docs/design/slots.md`).
//!
//! A slot is a named place where the kernel lets plugins stand in for a
//! backend. The kernel fixes the list of slots and what each one's contract
//! is; the built in backend is a provider behind that same contract; a plugin
//! offers to fill a slot in its manifest (`[slots] provides`); and only the
//! operator chooses which providers take part, and in what order, with one
//! environment setting per slot. Nothing at runtime changes the choice.
//!
//! There is no dynamic registration: a new slot is a kernel change, by design.
//!
//! Three modes say how the chosen providers take part:
//!
//! - [`Mode::One`]: exactly one provider; a list is refused.
//! - [`Mode::Chain`]: providers are tried in order. The slot's own code decides
//!   which failures fall over to the next, through [`run_chain`].
//! - [`Mode::All`]: every listed provider is asked and the slot's own fold
//!   combines the answers ([`ask_all`] gathers them).

use std::collections::BTreeMap;
use std::future::Future;

/// How the chosen providers of a slot take part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Exactly one provider.
    One,
    /// Providers tried in order.
    Chain,
    /// Every provider asked, answers combined by the slot.
    All,
}

/// One slot the kernel offers. Compiled in.
#[derive(Debug, Clone, Copy)]
pub struct SlotDef {
    /// Dotted lowercase id, e.g. `mail.transport`.
    pub id: &'static str,
    /// The tap that fills the slot: `tap_slot_` plus the id with dots as
    /// underscores (`tap-slot-mail-transport` in the WIT).
    pub tap: &'static str,
    /// The name the built in provider goes by in a setting.
    pub builtin: &'static str,
    /// How the chosen providers take part.
    pub mode: Mode,
    /// Host interfaces a provider of this slot must not declare.
    pub forbidden_interfaces: &'static [&'static str],
    /// Where the slot's failure rule is written, as a path to the code that
    /// decides which failures fall over, stop or retry.
    pub failure_rule: &'static str,
    /// Another slot whose choice this slot follows when its own is unset.
    pub default_from: Option<&'static str>,
}

/// The main mail transport.
pub const MAIL_TRANSPORT: &str = "mail.transport";
/// The transport for bulk mail (a message with an unsubscribe address).
pub const MAIL_TRANSPORT_BULK: &str = "mail.transport.bulk";
/// Short text messages (SMS, or a chat gateway).
pub const MESSAGE_SEND: &str = "message.send";

/// The geocoding slot: address to coordinates.
pub const GEO_GEOCODE: &str = "geo.geocode";

/// Machine translation of an item's text for an editor.
pub const TEXT_TRANSLATE: &str = "text.translate";

/// The file scan slot: every stored file is checked before it is visible.
pub const FILE_SCAN: &str = "file.scan";

/// The human check a marked form shows an anonymous visitor and verifies.
pub const FORM_HUMAN_CHECK: &str = "form.human_check";

/// The mail slots' failure rule: fall over only when the provider is certain it
/// did not accept the message.
const MAIL_FAILURE_RULE: &str = "services::mail_slot::ChainMailTransport::deliver";

/// The message slot's failure rule, the same one: fall over only when the
/// provider is certain it did not accept the message.
const MESSAGE_FAILURE_RULE: &str = "services::message::ChainMessageTransport::deliver";

/// Every slot the kernel has.
pub const SLOTS: &[SlotDef] = &[
    SlotDef {
        id: MAIL_TRANSPORT,
        tap: "tap_slot_mail_transport",
        builtin: "builtin",
        mode: Mode::Chain,
        // A mail transport that could also send mail through the kernel would
        // send through itself.
        failure_rule: MAIL_FAILURE_RULE,
        forbidden_interfaces: &["mail"],
        default_from: None,
    },
    SlotDef {
        id: MAIL_TRANSPORT_BULK,
        tap: "tap_slot_mail_transport",
        builtin: "builtin",
        mode: Mode::Chain,
        failure_rule: MAIL_FAILURE_RULE,
        forbidden_interfaces: &["mail"],
        default_from: Some(MAIL_TRANSPORT),
    },
    SlotDef {
        id: TEXT_TRANSLATE,
        tap: "tap_slot_text_translate",
        builtin: "builtin",
        mode: Mode::One,
        // A translator that could read the database or send mail through the
        // kernel would reach past the texts it was handed. A failure is shown
        // to the editor and nothing is saved, so there is no fall over.
        failure_rule: "services::text_translate::translate",
        forbidden_interfaces: &["db", "mail"],
        default_from: None,
    },
    SlotDef {
        id: MESSAGE_SEND,
        tap: "tap_slot_message_send",
        builtin: "builtin",
        mode: Mode::Chain,
        failure_rule: MESSAGE_FAILURE_RULE,
        // A provider that could query the database directly, or send mail or
        // another message through the kernel, could loop or read what it
        // should not: it gets the message and the vendor's API, nothing else.
        forbidden_interfaces: &["db", "mail", "message"],
        default_from: None,
    },
    SlotDef {
        id: GEO_GEOCODE,
        tap: "tap_slot_geo_geocode",
        builtin: "builtin",
        mode: Mode::Chain,
        // Geocoding is idempotent, so any failure that is not permanent falls
        // over to the next provider.
        failure_rule: "services::geo::GeoService::lookup",
        // A provider reads no site data and sends no mail: it is handed an
        // address and answers a point.
        forbidden_interfaces: &["db", "mail"],
        default_from: None,
    },
    SlotDef {
        id: FILE_SCAN,
        tap: "tap_slot_file_scan",
        builtin: "builtin",
        mode: Mode::All,
        failure_rule: "services::file_scan::FileScanService::scan",
        // A scanner is handed a file and answers a verdict: it reads no site
        // data and sends no mail.
        forbidden_interfaces: &["db", "mail"],
        default_from: None,
    },
    SlotDef {
        id: FORM_HUMAN_CHECK,
        tap: "tap_slot_form_human_check",
        builtin: "builtin",
        mode: Mode::One,
        // Anything but `pass` refuses the submission; nothing falls over.
        failure_rule: "services::human_check::HumanCheck::verify",
        // A provider is handed a token and answers a verdict: it reads no
        // site data and sends no mail.
        forbidden_interfaces: &["db", "mail"],
        default_from: None,
    },
];

/// The slot with `id`.
pub fn slot(id: &str) -> Option<&'static SlotDef> {
    SLOTS.iter().find(|s| s.id == id)
}

impl SlotDef {
    /// The environment setting that chooses this slot's providers:
    /// `SLOT_` plus the id upper cased with dots as underscores.
    pub fn setting(&self) -> String {
        format!("SLOT_{}", self.id.replace('.', "_").to_uppercase())
    }
}

/// One provider in a slot's choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provider {
    /// The kernel's own backend.
    Builtin,
    /// A plugin, by machine name.
    Plugin(String),
}

impl Provider {
    /// The provider as it is written in a setting and recorded as a sender.
    pub fn label(&self) -> String {
        match self {
            Self::Builtin => "builtin".to_string(),
            Self::Plugin(name) => format!("plugin:{name}"),
        }
    }
}

/// Why a setting was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SlotError(pub String);

/// Parse the value of one slot's setting.
///
/// # Errors
///
/// An unknown slot, an empty or malformed entry, a provider named twice, or a
/// list for a slot whose mode is [`Mode::One`].
pub fn parse_selection(slot_id: &str, raw: &str) -> Result<Vec<Provider>, SlotError> {
    let def = slot(slot_id).ok_or_else(|| SlotError(format!("unknown slot '{slot_id}'")))?;
    parse_for(def, raw)
}

/// [`parse_selection`] for a definition already in hand.
fn parse_for(def: &SlotDef, raw: &str) -> Result<Vec<Provider>, SlotError> {
    let setting = def.setting();
    let fail = |why: String| SlotError(format!("{setting}: {why}"));
    let mut out: Vec<Provider> = Vec::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        let provider = if entry == def.builtin {
            Provider::Builtin
        } else if let Some(name) = entry.strip_prefix("plugin:") {
            let valid = !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !valid {
                return Err(fail(format!(
                    "'{entry}' is not a plugin machine name (lowercase letters, digits and underscores)"
                )));
            }
            Provider::Plugin(name.to_string())
        } else {
            return Err(fail(format!(
                "'{entry}' is not a provider; use '{}' or 'plugin:<machine name>'",
                def.builtin
            )));
        };
        if out.contains(&provider) {
            return Err(fail(format!("'{}' is named twice", provider.label())));
        }
        out.push(provider);
    }
    if def.mode == Mode::One && out.len() > 1 {
        return Err(fail(format!(
            "slot {} takes exactly one provider, not a list",
            def.id
        )));
    }
    Ok(out)
}

/// The operator's choice for every slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotChoices {
    choices: BTreeMap<&'static str, Vec<Provider>>,
}

impl Default for SlotChoices {
    /// Every slot on its built in provider: today's behaviour.
    fn default() -> Self {
        Self {
            choices: SLOTS
                .iter()
                .map(|s| (s.id, vec![Provider::Builtin]))
                .collect(),
        }
    }
}

impl SlotChoices {
    /// Read every slot's setting through `get` (the environment, normally).
    /// An unset or empty setting is the slot's default.
    ///
    /// # Errors
    ///
    /// A setting that does not parse; startup refuses it.
    pub fn from_settings(get: impl Fn(&str) -> Option<String>) -> Result<Self, SlotError> {
        let mut choices: BTreeMap<&'static str, Vec<Provider>> = BTreeMap::new();
        // Definitions are ordered so a slot follows one defined before it.
        for def in SLOTS {
            let own = get(&def.setting()).filter(|v| !v.trim().is_empty());
            let chosen = match own {
                Some(raw) => parse_selection(def.id, &raw)?,
                None => match def.default_from.and_then(|from| choices.get(from)) {
                    Some(followed) => followed.clone(),
                    None => vec![Provider::Builtin],
                },
            };
            choices.insert(def.id, chosen);
        }
        Ok(Self { choices })
    }

    /// The providers of `slot_id`, in order.
    pub fn providers(&self, slot_id: &str) -> &[Provider] {
        self.choices.get(slot_id).map_or(&[], Vec::as_slice)
    }

    /// Every `(slot, plugin)` pair a plugin was chosen for.
    pub fn plugin_choices(&self) -> Vec<(&'static SlotDef, String)> {
        let mut out = Vec::new();
        for def in SLOTS {
            for p in self.providers(def.id) {
                if let Provider::Plugin(name) = p {
                    out.push((def, name.clone()));
                }
            }
        }
        out
    }

    /// The slots a plugin fills, with the setting that chose it, for the
    /// refusal to disable or uninstall it.
    pub fn filled_by(&self, plugin: &str) -> Vec<&'static SlotDef> {
        self.plugin_choices()
            .into_iter()
            .filter(|(_, name)| name == plugin)
            .map(|(def, _)| def)
            .collect()
    }

    /// The refusal to disable or uninstall `plugin` while it fills a slot, or
    /// `None` when it fills none. Names each slot with the setting to change
    /// first.
    pub fn disable_refusal(&self, plugin: &str) -> Option<String> {
        let held = self.filled_by(plugin);
        if held.is_empty() {
            return None;
        }
        let parts: Vec<String> = held
            .iter()
            .map(|def| format!("slot {} ({})", def.id, def.setting()))
            .collect();
        Some(format!(
            "Cannot disable or uninstall {plugin}: it fills {}. Change the setting first, restart the server, then disable the plugin.",
            parts.join(" and ")
        ))
    }
}

/// What the startup check needs to know about a plugin.
#[derive(Debug, Clone, Default)]
pub struct ProviderFacts {
    /// Enabled in this site's plugin status.
    pub enabled: bool,
    /// Slots the manifest offers (`[slots] provides`).
    pub provides: Vec<String>,
    /// Taps the manifest implements.
    pub implements: Vec<String>,
    /// Host interfaces the manifest declares.
    pub host_interfaces: Vec<String>,
}

/// Check every plugin named in `choices` can fill the slot it was chosen for.
///
/// `facts` looks a plugin up by machine name; `None` means it is not installed.
///
/// # Errors
///
/// The first plugin that cannot, naming the slot, the plugin and the reason.
pub fn check_providers(
    choices: &SlotChoices,
    facts: impl Fn(&str) -> Option<ProviderFacts>,
) -> Result<(), SlotError> {
    choices
        .plugin_choices()
        .into_iter()
        .try_for_each(|(def, name)| check_provider(def, &name, facts(&name)))
}

/// Check the plugin `name` can fill the slot `def`; `facts` is `None` when it
/// is not installed.
///
/// # Errors
///
/// When it cannot, naming the slot, the plugin and the reason.
pub fn check_provider(
    def: &SlotDef,
    name: &str,
    facts: Option<ProviderFacts>,
) -> Result<(), SlotError> {
    let refuse = |why: &str| {
        SlotError(format!(
            "slot {} ({}): plugin '{name}' {why}",
            def.id,
            def.setting(),
        ))
    };
    let Some(f) = facts else {
        return Err(refuse("is not installed"));
    };
    if !f.enabled {
        return Err(refuse("is not enabled"));
    }
    // A slot that follows another shares its contract, so a plugin that
    // offers the one it follows fills this one too.
    if !f
        .provides
        .iter()
        .any(|s| s == def.id || Some(s.as_str()) == def.default_from)
    {
        return Err(refuse(&format!(
            "does not declare the slot (`[slots] provides = [\"{}\"]`)",
            def.id
        )));
    }
    if !f.implements.iter().any(|t| t == def.tap) {
        return Err(refuse(&format!("does not implement {}", def.tap)));
    }
    if let Some(bad) = f
        .host_interfaces
        .iter()
        .find(|i| def.forbidden_interfaces.contains(&i.as_str()))
    {
        return Err(refuse(&format!(
            "declares the '{bad}' host interface, which a provider of this slot must not"
        )));
    }
    Ok(())
}

/// What one provider's attempt means for a chain.
#[derive(Debug)]
pub enum Step<T, E> {
    /// The provider did the work; the chain is done.
    Done(T),
    /// The provider certainly did not do the work: try the next.
    FallOver(E),
    /// The provider failed in a way that ends the chain (a permanent failure,
    /// or one where it is not certain the work did not happen).
    Stop(E),
}

/// Run `attempt` on each provider in order until one is [`Step::Done`] or
/// [`Step::Stop`]; a [`Step::FallOver`] moves to the next. When every provider
/// fell over the last error is returned; an empty list is `None`.
///
/// Which failures fall over is the slot's decision, made in `attempt`.
pub async fn run_chain<P, T, E, F, Fut>(providers: &[P], mut attempt: F) -> Option<Result<T, E>>
where
    P: Clone,
    F: FnMut(P) -> Fut,
    Fut: Future<Output = Step<T, E>>,
{
    let mut last = None;
    for p in providers {
        match attempt(p.clone()).await {
            Step::Done(v) => return Some(Ok(v)),
            Step::Stop(e) => return Some(Err(e)),
            Step::FallOver(e) => last = Some(Err(e)),
        }
    }
    last
}

/// Ask every provider and return each answer with its provider, in order. The
/// slot's own code folds them.
pub async fn ask_all<P, A, F, Fut>(providers: &[P], mut ask: F) -> Vec<(P, A)>
where
    P: Clone,
    F: FnMut(P) -> Fut,
    Fut: Future<Output = A>,
{
    let mut out = Vec::with_capacity(providers.len());
    for p in providers {
        out.push((p.clone(), ask(p.clone()).await));
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn plugin(name: &str) -> Provider {
        Provider::Plugin(name.to_string())
    }

    #[test]
    fn builtin_and_a_plugin_parse() {
        assert_eq!(
            parse_selection(MAIL_TRANSPORT, "builtin").unwrap(),
            vec![Provider::Builtin]
        );
        assert_eq!(
            parse_selection(MAIL_TRANSPORT, "plugin:trovato_mail_postmark").unwrap(),
            vec![plugin("trovato_mail_postmark")]
        );
    }

    #[test]
    fn a_chain_slot_takes_an_ordered_list() {
        assert_eq!(
            parse_selection(MAIL_TRANSPORT, " plugin:a_b , builtin ").unwrap(),
            vec![plugin("a_b"), Provider::Builtin]
        );
    }

    /// Stand in slots for the modes no real slot uses yet.
    const STAND_IN_ONE: SlotDef = SlotDef {
        id: "test.one",
        tap: "tap_slot_test_one",
        builtin: "builtin",
        mode: Mode::One,
        forbidden_interfaces: &[],
        failure_rule: "test",
        default_from: None,
    };
    const STAND_IN_ALL: SlotDef = SlotDef {
        mode: Mode::All,
        id: "test.all",
        tap: "tap_slot_test_all",
        ..STAND_IN_ONE
    };

    #[test]
    fn a_list_is_refused_for_a_one_slot_and_taken_for_an_all_slot() {
        assert_eq!(
            parse_for(&STAND_IN_ONE, "plugin:a").unwrap(),
            vec![plugin("a")]
        );
        let e = parse_for(&STAND_IN_ONE, "plugin:a,builtin").unwrap_err();
        assert!(e.0.contains("exactly one provider"), "{e}");
        assert_eq!(
            parse_for(&STAND_IN_ALL, "plugin:a,plugin:b,builtin")
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn a_provider_named_twice_is_refused() {
        let e = parse_selection(MAIL_TRANSPORT, "builtin,builtin").unwrap_err();
        assert!(e.0.contains("named twice"), "{e}");
        assert!(parse_selection(MAIL_TRANSPORT, "plugin:a,plugin:a").is_err());
    }

    #[test]
    fn human_check_is_a_one_slot_that_may_not_reach_the_database_or_mail() {
        let def = slot(FORM_HUMAN_CHECK).unwrap();
        assert_eq!(def.mode, Mode::One);
        assert_eq!(def.tap, "tap_slot_form_human_check");
        assert_eq!(def.setting(), "SLOT_FORM_HUMAN_CHECK");
        assert_eq!(def.forbidden_interfaces, &["db", "mail"]);
        let e = parse_selection(FORM_HUMAN_CHECK, "plugin:a,builtin").unwrap_err();
        assert!(e.0.contains("exactly one provider"), "{e}");
    }

    #[test]
    fn text_translate_is_a_one_slot_that_may_not_reach_the_database_or_mail() {
        let def = slot(TEXT_TRANSLATE).unwrap();
        assert_eq!(def.mode, Mode::One);
        assert_eq!(def.setting(), "SLOT_TEXT_TRANSLATE");
        assert_eq!(def.tap, "tap_slot_text_translate");
        assert_eq!(def.forbidden_interfaces, &["db", "mail"]);
        assert_eq!(
            parse_selection(TEXT_TRANSLATE, "plugin:a_b").unwrap(),
            vec![plugin("a_b")]
        );
        assert!(parse_selection(TEXT_TRANSLATE, "plugin:a,builtin").is_err());
        assert_eq!(
            SlotChoices::default().providers(TEXT_TRANSLATE),
            &[Provider::Builtin]
        );
    }

    #[test]
    fn an_unknown_slot_is_refused() {
        let e = parse_selection("mail.nothing", "builtin").unwrap_err();
        assert!(e.0.contains("unknown slot"), "{e}");
    }

    #[test]
    fn malformed_values_are_refused() {
        for bad in [
            "",
            ",",
            "smtp",
            "plugin:",
            "plugin:Bad-Name",
            "builtin,",
            "plugin:a b",
        ] {
            let e = parse_selection(MAIL_TRANSPORT, bad);
            assert!(e.is_err(), "'{bad}' parsed: {e:?}");
        }
        let e = parse_selection(MAIL_TRANSPORT, "smtp").unwrap_err();
        assert!(e.0.starts_with("SLOT_MAIL_TRANSPORT:"), "{e}");
    }

    #[test]
    fn the_setting_name_follows_the_id() {
        assert_eq!(
            slot(MAIL_TRANSPORT).unwrap().setting(),
            "SLOT_MAIL_TRANSPORT"
        );
        assert_eq!(
            slot(MAIL_TRANSPORT_BULK).unwrap().setting(),
            "SLOT_MAIL_TRANSPORT_BULK"
        );
    }

    #[test]
    fn every_slot_id_is_dotted_lowercase_and_its_tap_follows_the_rule() {
        for def in SLOTS {
            assert!(
                def.id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_'),
                "{}",
                def.id
            );
        }
        assert_eq!(slot(MAIL_TRANSPORT).unwrap().tap, "tap_slot_mail_transport");
    }

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_string())
        }
    }

    #[test]
    fn unset_means_builtin_everywhere() {
        let c = SlotChoices::from_settings(env(&[])).unwrap();
        assert_eq!(c, SlotChoices::default());
        assert_eq!(c.providers(MAIL_TRANSPORT), [Provider::Builtin]);
        assert!(c.plugin_choices().is_empty());
    }

    #[test]
    fn bulk_follows_main_until_it_is_set() {
        let c = SlotChoices::from_settings(env(&[("SLOT_MAIL_TRANSPORT", "plugin:x")])).unwrap();
        assert_eq!(c.providers(MAIL_TRANSPORT_BULK), [plugin("x")]);
        let c = SlotChoices::from_settings(env(&[
            ("SLOT_MAIL_TRANSPORT", "plugin:x"),
            ("SLOT_MAIL_TRANSPORT_BULK", "builtin"),
        ]))
        .unwrap();
        assert_eq!(c.providers(MAIL_TRANSPORT_BULK), [Provider::Builtin]);
    }

    #[test]
    fn a_bad_setting_fails_the_whole_read() {
        assert!(SlotChoices::from_settings(env(&[("SLOT_MAIL_TRANSPORT", "bogus")])).is_err());
    }

    fn facts(enabled: bool, provides: &[&str], taps: &[&str], ifaces: &[&str]) -> ProviderFacts {
        ProviderFacts {
            enabled,
            provides: provides.iter().map(|s| (*s).to_string()).collect(),
            implements: taps.iter().map(|s| (*s).to_string()).collect(),
            host_interfaces: ifaces.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn chosen() -> SlotChoices {
        SlotChoices::from_settings(env(&[("SLOT_MAIL_TRANSPORT", "plugin:pm")])).unwrap()
    }

    #[test]
    fn a_good_provider_passes_the_startup_check() {
        let f = facts(
            true,
            &["mail.transport"],
            &["tap_slot_mail_transport"],
            &["http"],
        );
        check_providers(&SlotChoices::default(), |_| None).unwrap();
        // Offering the main slot also fills bulk, which shares its contract.
        check_providers(&chosen(), |_| Some(f.clone())).unwrap();
    }

    #[test]
    fn startup_refuses_each_unfit_provider_naming_slot_plugin_and_reason() {
        let both = ["mail.transport"];
        let tap = ["tap_slot_mail_transport"];
        let cases: Vec<(Option<ProviderFacts>, &str)> = vec![
            (None, "not installed"),
            (Some(facts(false, &both, &tap, &[])), "not enabled"),
            (
                Some(facts(true, &[], &tap, &[])),
                "does not declare the slot",
            ),
            (Some(facts(true, &both, &[], &[])), "does not implement"),
            (
                Some(facts(true, &both, &tap, &["mail"])),
                "'mail' host interface",
            ),
        ];
        for (f, reason) in cases {
            let e = check_providers(&chosen(), |_| f.clone()).unwrap_err();
            assert!(e.0.contains("mail.transport"), "{e}");
            assert!(e.0.contains("'pm'"), "{e}");
            assert!(e.0.contains(reason), "{reason}: {e}");
        }
    }

    #[test]
    fn the_geocode_slot_is_a_chain_with_its_own_setting_and_tap() {
        let def = slot(GEO_GEOCODE).unwrap();
        assert_eq!(def.setting(), "SLOT_GEO_GEOCODE");
        assert_eq!(def.tap, "tap_slot_geo_geocode");
        assert_eq!(def.mode, Mode::Chain);
        assert_eq!(def.default_from, None);
        assert_eq!(
            parse_selection(GEO_GEOCODE, "plugin:a,plugin:b,builtin")
                .unwrap()
                .len(),
            3
        );
        let c = SlotChoices::from_settings(env(&[])).unwrap();
        assert_eq!(c.providers(GEO_GEOCODE), [Provider::Builtin]);
        // Choosing the mail transport does not choose the geocoder.
        let c = SlotChoices::from_settings(env(&[("SLOT_MAIL_TRANSPORT", "plugin:x")])).unwrap();
        assert_eq!(c.providers(GEO_GEOCODE), [Provider::Builtin]);
    }

    #[test]
    fn a_geocoder_declaring_db_or_mail_is_refused_at_startup() {
        let chosen =
            SlotChoices::from_settings(env(&[("SLOT_GEO_GEOCODE", "plugin:geo")])).unwrap();
        let ok = facts(true, &["geo.geocode"], &["tap_slot_geo_geocode"], &["http"]);
        check_providers(&chosen, |_| Some(ok.clone())).unwrap();
        for bad in ["db", "mail"] {
            let f = facts(
                true,
                &["geo.geocode"],
                &["tap_slot_geo_geocode"],
                &["http", bad],
            );
            let e = check_providers(&chosen, |_| Some(f.clone())).unwrap_err();
            assert!(e.0.contains("geo.geocode"), "{e}");
            assert!(e.0.contains(&format!("'{bad}' host interface")), "{e}");
        }
        // A mail transport offering does not fill the geocoding slot.
        let wrong = facts(true, &["mail.transport"], &["tap_slot_geo_geocode"], &[]);
        let e = check_providers(&chosen, |_| Some(wrong.clone())).unwrap_err();
        assert!(e.0.contains("does not declare the slot"), "{e}");
    }
    #[test]
    fn filled_by_names_the_slots_a_plugin_holds() {
        let c = chosen();
        assert_eq!(c.filled_by("pm").len(), 2);
        assert!(c.filled_by("other").is_empty());
    }

    #[test]
    fn disabling_a_filling_plugin_is_refused_naming_the_slot_and_setting() {
        let msg = chosen().disable_refusal("pm").unwrap();
        assert!(msg.contains("mail.transport"), "{msg}");
        assert!(msg.contains("SLOT_MAIL_TRANSPORT"), "{msg}");
        assert!(chosen().disable_refusal("other").is_none());
    }

    #[tokio::test]
    async fn a_chain_stops_at_done_or_stop_and_falls_over_otherwise() {
        let r = run_chain(&[1, 2, 3], |p| async move {
            {
                match p {
                    1 => Step::FallOver("one"),
                    2 => Step::Done(p),
                    _ => Step::Stop("three"),
                }
            }
        })
        .await;
        assert_eq!(r, Some(Ok(2)));
        let r = run_chain(&[1, 3, 2], |p| async move {
            {
                match p {
                    1 => Step::FallOver("one"),
                    2 => Step::Done(p),
                    _ => Step::Stop("three"),
                }
            }
        })
        .await;
        assert_eq!(r, Some(Err("three")));
        let r: Option<Result<i32, &str>> =
            run_chain(&[1, 1], |_| async { Step::FallOver("down") }).await;
        assert_eq!(r, Some(Err("down")));
        let r: Option<Result<i32, &str>> =
            run_chain::<i32, i32, &str, _, _>(&[], |_| async { Step::Done(0) }).await;
        assert_eq!(r, None);
    }

    /// A stand in `all` slot: any provider answering "infected" refuses.
    #[tokio::test]
    async fn an_all_slot_asks_every_provider_and_the_slot_folds() {
        let providers = ["clean", "infected", "clean"];
        let answers = ask_all(&providers, |p| async move { p }).await;
        assert_eq!(answers.len(), 3, "every provider is asked");
        assert_eq!(answers[1].0, "infected");
        let refused = answers.iter().any(|(_, a)| *a == "infected");
        assert!(refused);
    }
}
