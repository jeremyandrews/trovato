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

use super::maps::{Point, links, located, origin_label, written};
use super::plan::DisplayInput;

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
        Ok(Some(Self {
            url,
            origin,
            attribution,
            attribution_url,
        }))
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
        Self {
            url: DEFAULT_TILE_URL.to_string(),
            origin: "https://tile.openstreetmap.org".to_string(),
            attribution: DEFAULT_ATTRIBUTION.to_string(),
            attribution_url: Some(DEFAULT_ATTRIBUTION_URL.to_string()),
        }
    }
}

/// The origin of a tile address, or why the address cannot be one.
fn tile_origin(url: &str) -> Result<String, String> {
    let bad = |why: &str| {
        format!(
            "{TILE_URL_SETTING} {why} (it is {url:?}); for example {DEFAULT_TILE_URL}, or empty to turn maps off"
        )
    };
    if !url.starts_with("https://") {
        return Err(bad("must start with https://"));
    }
    for part in ["{z}", "{x}", "{y}"] {
        if !url.contains(part) {
            return Err(bad(&format!("must hold {part}")));
        }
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
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(bad("must be a plain https address"));
    }
    let Some(host) = parsed.host_str().filter(|h| !h.is_empty()) else {
        return Err(bad("must name a host"));
    };
    if !url.starts_with(&format!("https://{host}")) {
        // The placeholders are in the path, never in the host.
        return Err(bad("must name its host before any placeholder"));
    }
    Ok(match parsed.port() {
        Some(port) => format!("https://{host}:{port}"),
        None => format!("https://{host}"),
    })
}

/// An attribution link: an `https` or `http` address.
fn link(raw: &str) -> Result<String, String> {
    let parsed = url::Url::parse(raw)
        .ok()
        .filter(|u| matches!(u.scheme(), "https" | "http") && u.host_str().is_some())
        .filter(|_| !raw.chars().any(|c| c.is_whitespace() || c.is_control()));
    match parsed {
        Some(_) => Ok(raw.to_string()),
        None => Err(format!(
            "{ATTRIBUTION_URL_SETTING} must be an https:// or http:// address (it is {raw:?})"
        )),
    }
}

/// The heights a map may be drawn at, each a class of `static/css/base.css`.
const HEIGHTS: [&str; 3] = ["small", "medium", "large"];

/// The `map` look's one value: `{places: [{label, lat, lon, number,
/// origin_label, links}], height, zoom, menu, numbered}`, or nothing when
/// no value holds a place in range. The places are read as `open_in_maps`
/// reads them (`display::maps`), and each place's links are that look's.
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
            )
        })
        .collect();
    vec![json!({
        "places": places,
        "height": height,
        "zoom": zoom,
        "menu": menu,
        "numbered": numbered,
    })]
}

/// One place of the map: its name, coordinates, number and menu links.
fn place(
    point: Point,
    label: &str,
    index: usize,
    numbered: bool,
    menu: bool,
    settings: &Map<String, Value>,
    origin_label: &Option<String>,
) -> Value {
    let number = numbered.then(|| (index + 1).to_string());
    json!({
        "label": label,
        // What the shared menu template reads: the name on its button.
        "button": label,
        "numbered": false,
        "lat": written(point.lat()),
        "lon": written(point.lon()),
        "number": number,
        "origin_label": origin_label,
        "links": if menu { links(point, settings) } else { Vec::new() },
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
