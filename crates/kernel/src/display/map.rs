//! Maps (`docs/design/display.md`, "Maps"): the tile server an install
//! draws its maps on, and the `map` look's values.
//!
//! A map is a list of places, each with its name and its `open_in_maps`
//! menu, that the `map` behaviour (`static/js/behaviours/map.js`) turns into
//! a movable, zoomable map over Leaflet when it comes near the window.
//! Without script, or with maps switched off, the list is what the visitor
//! sees. The tiles come from one server the operator names, read once at
//! start ([`MapTiles::from_lookup`]); the visitor's browser asks it for them,
//! and only a page that has a map may (`middleware::security_headers`,
//! `MapPolicy`).

use serde_json::{Map, Value, json};

use super::maps::{Point, degrees, links, located, origin_label, start};
use super::plan::DisplayInput;
use super::prepare::sibling;
use super::route::{self, Drive};

/// OpenStreetMap's own tile server, the default.
pub const DEFAULT_TILE_URL: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";

/// The attribution OpenStreetMap asks for, the default with its tiles.
pub const DEFAULT_ATTRIBUTION: &str = "© OpenStreetMap contributors";

/// Where the default attribution links: OpenStreetMap's copyright page.
pub const DEFAULT_ATTRIBUTION_URL: &str = "https://www.openstreetmap.org/copyright";

/// The setting naming the tile address; empty turns maps off.
pub const TILE_URL_SETTING: &str = "MAP_TILE_URL";

/// The setting naming the tiles' attribution.
pub const ATTRIBUTION_SETTING: &str = "MAP_TILE_ATTRIBUTION";

/// The setting naming where the attribution links.
pub const ATTRIBUTION_URL_SETTING: &str = "MAP_TILE_ATTRIBUTION_URL";

/// The longest attribution a map shows.
const MAX_ATTRIBUTION: usize = 300;

/// The tile server an install's maps are drawn on, as the operator set it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MapTiles {
    /// The tile address, `{z}`, `{x}` and `{y}` in it.
    url: String,
    /// `https://host[:port]`, what a map page's `img-src` gains.
    #[serde(skip)]
    origin: String,
    /// The words every map shows in its corner, plain text.
    attribution: String,
    /// Where those words link, when anywhere.
    attribution_url: Option<String>,
    /// A short digest of the three settings, part of every page cache key
    /// ([`cache_version`]).
    #[serde(skip)]
    version: String,
}

impl MapTiles {
    /// The settings read once at start: `MAP_TILE_URL` (unset is
    /// OpenStreetMap's own server, empty turns maps off for the install),
    /// `MAP_TILE_ATTRIBUTION` and `MAP_TILE_ATTRIBUTION_URL`. A tile address
    /// that is not `https`, lacks `{z}`, `{x}` or `{y}`, or holds anything a
    /// browser could not ask for as written, is an error that stops startup,
    /// as is another server named without its attribution.
    pub fn from_lookup(lookup: crate::config::Lookup<'_>) -> Result<Option<Self>, String> {
        let url = match lookup(TILE_URL_SETTING) {
            None => DEFAULT_TILE_URL.to_string(),
            Some(raw) if raw.trim().is_empty() => return Ok(None),
            Some(raw) => raw.trim().to_string(),
        };
        let origin = tile_origin(&url)?;
        let own_server = url == DEFAULT_TILE_URL;
        let attribution = match lookup(ATTRIBUTION_SETTING).map(|a| a.trim().to_string()) {
            Some(a) if !a.is_empty() => a,
            _ if own_server => DEFAULT_ATTRIBUTION.to_string(),
            _ => {
                return Err(format!(
                    "{ATTRIBUTION_SETTING} must be set when {TILE_URL_SETTING} names another \
                     tile server: every map shows whose tiles it draws"
                ));
            }
        };
        if attribution.chars().count() > MAX_ATTRIBUTION
            || attribution.chars().any(char::is_control)
        {
            return Err(format!(
                "{ATTRIBUTION_SETTING} must be one line of at most {MAX_ATTRIBUTION} characters"
            ));
        }
        let attribution_url = match lookup(ATTRIBUTION_URL_SETTING).map(|a| a.trim().to_string()) {
            Some(a) if !a.is_empty() => Some(link(&a)?),
            Some(_) => None,
            None if own_server => Some(DEFAULT_ATTRIBUTION_URL.to_string()),
            None => None,
        };
        Ok(Some(Self::new(url, origin, attribution, attribution_url)))
    }

    /// The settings with their digest.
    fn new(
        url: String,
        origin: String,
        attribution: String,
        attribution_url: Option<String>,
    ) -> Self {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        for part in [
            url.as_str(),
            attribution.as_str(),
            attribution_url.as_deref().unwrap_or(""),
        ] {
            digest.update(part.as_bytes());
            digest.update([0]);
        }
        let version = hex::encode(&digest.finalize()[..6]);
        Self {
            url,
            origin,
            attribution,
            attribution_url,
            version,
        }
    }

    /// The tile address, `{z}`, `{x}` and `{y}` in it.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// `https://host[:port]`: the one source a map page's `img-src` gains.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The attribution, plain text.
    pub fn attribution(&self) -> &str {
        &self.attribution
    }

    /// Where the attribution links, when anywhere.
    pub fn attribution_url(&self) -> Option<&str> {
        self.attribution_url.as_deref()
    }
}

impl Default for MapTiles {
    /// OpenStreetMap's own tile server with its attribution.
    fn default() -> Self {
        Self::new(
            DEFAULT_TILE_URL.to_string(),
            "https://tile.openstreetmap.org".to_string(),
            DEFAULT_ATTRIBUTION.to_string(),
            Some(DEFAULT_ATTRIBUTION_URL.to_string()),
        )
    }
}

/// What a page cache key carries of the install's maps: the digest of the
/// tile settings, or `off`. A page stores the tile server, its attribution
/// and whether the map module is attached in its HTML, so a page cached
/// before the settings changed is never served after.
pub fn cache_version(tiles: Option<&MapTiles>) -> &str {
    tiles.map_or("off", |t| t.version.as_str())
}

/// The origin of a tile address, or why the address cannot be one. The
/// error never repeats the address: one may hold a key for the tile service.
fn tile_origin(url: &str) -> Result<String, String> {
    let bad = |why: &str| {
        format!(
            "{TILE_URL_SETTING} {why}; for example {DEFAULT_TILE_URL}, or empty to turn maps off"
        )
    };
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(bad("must start with https://"));
    };
    for part in ["{z}", "{x}", "{y}"] {
        if !url.contains(part) {
            return Err(bad(&format!("must hold {part}")));
        }
    }
    // One fixed server: a host of letters, digits, dots and hyphens, an
    // optional port of digits, then the path. No placeholder, wildcard or
    // account in it, so every tile comes from the one origin the policy
    // allows.
    let authority_end = rest
        .find('/')
        .ok_or_else(|| bad("must have a path after its host"))?;
    let authority = &rest[..authority_end];
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let host_ok = !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    let port_ok =
        port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()));
    if !host_ok || !port_ok {
        return Err(bad(
            "must name one host, and a port when it needs one, before its path, with no placeholder or wildcard in either",
        ));
    }
    // A fragment never reaches the server: the coordinates in it would be lost.
    if url.contains('#') {
        return Err(bad("must not hold a fragment (#)"));
    }
    // What is left once the three are filled must be a plain address: no
    // other placeholder (a `{s}` would need every subdomain allowed), no
    // space, quote or character a policy header could not carry.
    let filled = url
        .replace("{z}", "1")
        .replace("{x}", "2")
        .replace("{y}", "3");
    if filled.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || matches!(c, '{' | '}' | '"' | '\'' | '<' | '>' | ';' | ',' | '\\')
    }) {
        return Err(bad(
            "holds a character or placeholder other than {z}, {x} and {y}",
        ));
    }
    let parsed = url::Url::parse(&filled).map_err(|_| bad("is not an address"))?;
    let Some(parsed_host) = parsed.host_str().filter(|h| h.eq_ignore_ascii_case(host)) else {
        return Err(bad("must name its host plainly"));
    };
    Ok(match parsed.port() {
        Some(port) => format!("https://{parsed_host}:{port}"),
        None => format!("https://{parsed_host}"),
    })
}

/// An attribution link: an `https` or `http` address. The error never
/// repeats the address.
fn link(raw: &str) -> Result<String, String> {
    let parsed = url::Url::parse(raw)
        .ok()
        .filter(|u| matches!(u.scheme(), "https" | "http") && u.host_str().is_some())
        .filter(|_| !raw.chars().any(|c| c.is_whitespace() || c.is_control()));
    match parsed {
        Some(_) => Ok(raw.to_string()),
        None => Err(format!(
            "{ATTRIBUTION_URL_SETTING} must be an https:// or http:// address"
        )),
    }
}

/// The heights a map may be drawn at, each a class of `static/css/base.css`.
const HEIGHTS: [&str; 3] = ["small", "medium", "large"];

/// The `map` look's one value: `{places: [{label, lat, lon, number,
/// origin_label, links, drive}], origin, height, zoom, menu, numbered}`, or
/// nothing when no value holds a place in range. The places are read as
/// `open_in_maps` reads them (`display::maps`), and each place's links are
/// that look's. A map of one place carries the item's stored route
/// (`display::route`); of several, none, since the item has one route.
pub fn prepare(
    input: &DisplayInput<'_>,
    settings: &Map<String, Value>,
    values: &[Value],
) -> Vec<Value> {
    let places = located(input, settings, values);
    if places.is_empty() {
        return Vec::new();
    }
    let flag = |key: &str, fallback: bool| {
        settings
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(fallback)
    };
    let menu = flag("menu", true);
    let numbered = flag("numbered", false);
    let origin_label = menu.then(|| origin_label(settings)).flatten();
    let height = settings
        .get("height")
        .and_then(Value::as_str)
        .filter(|h| HEIGHTS.contains(h))
        .unwrap_or("medium");
    let zoom = settings
        .get("zoom")
        .and_then(Value::as_f64)
        .map_or(15, |z| z.clamp(1.0, 19.0) as u8);
    let item = input.item.id.map(|id| id.to_string()).unwrap_or_default();
    let mut drive = (places.len() == 1)
        .then(|| {
            route::drive(&item, settings, &|key| {
                sibling(input, settings, key).cloned()
            })
        })
        .flatten();
    let places: Vec<Value> = places
        .into_iter()
        .enumerate()
        .map(|(index, (point, label))| {
            place(
                point,
                &label,
                index,
                numbered,
                menu,
                settings,
                &origin_label,
                drive.take(),
            )
        })
        .collect();
    vec![json!({
        "places": places,
        "origin": start(settings),
        "height": height,
        "zoom": zoom,
        "menu": menu,
        "numbered": numbered,
    })]
}

/// One place of the map: its name, coordinates, number, menu links and the
/// drive to it.
#[allow(clippy::too_many_arguments)] // each is one value of the one JSON object below
fn place(
    point: Point,
    label: &str,
    index: usize,
    numbered: bool,
    menu: bool,
    settings: &Map<String, Value>,
    origin_label: &Option<String>,
    drive: Option<Drive>,
) -> Value {
    let number = numbered.then(|| (index + 1).to_string());
    json!({
        "label": label,
        // What the shared menu template reads: the name on its button.
        "button": label,
        "numbered": false,
        "lat": degrees(point.lat()),
        "lon": degrees(point.lon()),
        "number": number,
        "origin_label": origin_label,
        "links": if menu { links(point, settings) } else { Vec::new() },
        "drive": drive,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn tiles(pairs: &[(&str, &str)]) -> Result<Option<MapTiles>, String> {
        let settings: std::collections::HashMap<&str, &str> = pairs.iter().copied().collect();
        MapTiles::from_lookup(&|name| settings.get(name).map(|v| (*v).to_string()))
    }

    #[test]
    fn nothing_set_is_openstreetmap_with_its_attribution() {
        let t = tiles(&[]).unwrap().unwrap();
        assert_eq!(t, MapTiles::default());
        assert_eq!(t.origin(), "https://tile.openstreetmap.org");
        assert_eq!(t.attribution(), "© OpenStreetMap contributors");
        assert_eq!(
            t.attribution_url(),
            Some("https://www.openstreetmap.org/copyright")
        );
    }

    #[test]
    fn an_empty_address_turns_maps_off() {
        assert_eq!(tiles(&[(TILE_URL_SETTING, "")]).unwrap(), None);
        assert_eq!(tiles(&[(TILE_URL_SETTING, "  ")]).unwrap(), None);
    }

    #[test]
    fn another_server_needs_its_attribution_and_keeps_its_port() {
        let url = "https://tiles.example.org:8443/osm/{z}/{x}/{y}@2x.png?key=abc";
        let err = tiles(&[(TILE_URL_SETTING, url)]).unwrap_err();
        assert!(err.contains(ATTRIBUTION_SETTING), "{err}");
        let t = tiles(&[
            (TILE_URL_SETTING, url),
            (ATTRIBUTION_SETTING, "Example tiles"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(t.origin(), "https://tiles.example.org:8443");
        assert_eq!(t.url(), url);
        assert_eq!(t.attribution_url(), None);
    }

    /// Every bad address stops startup, naming the setting.
    #[test]
    fn a_bad_address_is_refused() {
        for bad in [
            "http://tile.openstreetmap.org/{z}/{x}/{y}.png",
            "https://tile.openstreetmap.org/{z}/{x}.png",
            "https://tile.openstreetmap.org/{x}/{y}.png",
            "https://tile.openstreetmap.org/{z}/{y}.png",
            "https://{s}.tile.openstreetmap.org/{z}/{x}/{y}.png",
            "https://{z}.example.org/{x}/{y}.png",
            "https://tile.example.org/{z}/{x}/{y}.png; script-src *",
            "https://tile.example.org/{z}/{x}/{y}.png 'unsafe-inline'",
            "https://user:pw@tile.example.org/{z}/{x}/{y}.png",
            "https://tile.example.org/{z}/\n{x}/{y}.png",
            "tile.openstreetmap.org/{z}/{x}/{y}.png",
            "javascript:{z}{x}{y}",
            // A wildcard host would let a map page load images from many.
            "https://*.example.org/{z}/{x}/{y}.png",
            "https://*/{z}/{x}/{y}.png",
            // A placeholder in the port names another origin per zoom.
            "https://tiles.example.org:{z}/{x}/{y}.png",
            // A fragment never reaches the server.
            "https://tiles.example.org/{z}/{x}#{y}",
            "https://tiles.example.org/{z}/{x}/{y}.png#top",
            "https://tiles.example.org",
            "https://tiles.example.org?{z}/{x}/{y}",
            "https://[::1]/{z}/{x}/{y}.png",
        ] {
            let err = tiles(&[(TILE_URL_SETTING, bad), (ATTRIBUTION_SETTING, "x")]);
            assert!(
                matches!(&err, Err(e) if e.contains(TILE_URL_SETTING)),
                "{bad:?}: {err:?}"
            );
        }
        let err = tiles(&[(ATTRIBUTION_URL_SETTING, "javascript:alert(1)")]).unwrap_err();
        assert!(err.contains(ATTRIBUTION_URL_SETTING), "{err}");
        let err = tiles(&[(ATTRIBUTION_SETTING, "two\nlines")]).unwrap_err();
        assert!(err.contains(ATTRIBUTION_SETTING), "{err}");
    }

    /// A refused address may hold an account or a key for the tile service:
    /// the error says what is wrong without repeating it.
    #[test]
    fn a_refused_address_is_not_repeated() {
        for (setting, secret) in [
            (
                TILE_URL_SETTING,
                "https://user:s3cret@tiles.example.org/{z}/{x}/{y}.png",
            ),
            (
                TILE_URL_SETTING,
                "http://tiles.example.org/{z}/{x}/{y}.png?key=s3cret",
            ),
            (
                TILE_URL_SETTING,
                "https://*.example.org/{z}/{x}/{y}.png?key=s3cret",
            ),
        ] {
            let err = tiles(&[(setting, secret), (ATTRIBUTION_SETTING, "x")]).unwrap_err();
            assert!(err.contains(setting), "{err}");
            assert!(!err.contains("s3cret"), "{err}");
        }
        let err =
            tiles(&[(ATTRIBUTION_URL_SETTING, "ftp://user:s3cret@example.org/")]).unwrap_err();
        assert!(err.contains(ATTRIBUTION_URL_SETTING), "{err}");
        assert!(!err.contains("s3cret"), "{err}");
    }

    /// Each change to the tile settings, and turning maps off, gives the
    /// page cache another version, so no page written under the old
    /// settings is served under the new.
    #[test]
    fn every_tile_setting_changes_the_cache_version() {
        let osm = tiles(&[]).unwrap();
        let osm_again = tiles(&[]).unwrap();
        assert_eq!(
            cache_version(osm.as_ref()),
            cache_version(osm_again.as_ref())
        );
        let other = |url: &str, words: &str, link: Option<&str>| {
            let mut set = vec![(TILE_URL_SETTING, url), (ATTRIBUTION_SETTING, words)];
            if let Some(link) = link {
                set.push((ATTRIBUTION_URL_SETTING, link));
            }
            tiles(&set).unwrap()
        };
        let versions = [
            cache_version(osm.as_ref()).to_string(),
            cache_version(None).to_string(),
            cache_version(other("https://a.example.org/{z}/{x}/{y}.png", "A", None).as_ref())
                .to_string(),
            cache_version(other("https://b.example.org/{z}/{x}/{y}.png", "A", None).as_ref())
                .to_string(),
            cache_version(other("https://a.example.org/{z}/{x}/{y}.png", "B", None).as_ref())
                .to_string(),
            cache_version(
                other(
                    "https://a.example.org/{z}/{x}/{y}.png",
                    "A",
                    Some("https://a.example.org/"),
                )
                .as_ref(),
            )
            .to_string(),
        ];
        let distinct: std::collections::BTreeSet<_> = versions.iter().collect();
        assert_eq!(distinct.len(), versions.len(), "{versions:?}");
    }

    /// Leaflet is served as published: each file's hash is the one its
    /// `SOURCE.md` records.
    #[test]
    fn leaflet_is_the_published_files() {
        use sha2::Digest;
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/vendor/leaflet");
        let source = std::fs::read_to_string(dir.join("SOURCE.md")).unwrap();
        let rows: Vec<(&str, &str)> = source
            .lines()
            .filter(|l| l.starts_with("| `"))
            .map(|l| {
                let cells: Vec<&str> = l.split('|').map(str::trim).collect();
                (cells[1].trim_matches('`'), cells[3].trim_matches('`'))
            })
            .collect();
        assert_eq!(rows.len(), 8, "{rows:?}");
        for (file, hash) in rows {
            let bytes = std::fs::read(dir.join(file)).unwrap();
            assert_eq!(hex::encode(sha2::Sha256::digest(&bytes)), hash, "{file}");
        }
        // Every image the stylesheet names is served beside it.
        let css = std::fs::read_to_string(dir.join("leaflet.css")).unwrap();
        for image in css.split("url(").skip(1) {
            let name = image.split(')').next().unwrap();
            if name.starts_with('#') {
                continue;
            }
            assert!(dir.join(name).is_file(), "{name}");
        }
    }
}
