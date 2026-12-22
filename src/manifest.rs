//! A pack's manifest, `pack.json` at the root of its zip (C13 to C15 of
//! mb2's `doc/ui-skinning-plan-2233.md`), and what the application a pack
//! is for tells the compiler about it ([`PackHost`]).

use {
    crate::Error,
    serde_json::{Map, Value},
    std::collections::BTreeMap,
};

/// The name of a pack's manifest, an entry at the root of its zip, matched
/// exactly, as every entry is.
pub const MANIFEST: &str = "pack.json";

/// The keys a manifest may hold. Any other is kept by name
/// ([`Manifest::unknown_keys`]) and otherwise ignored.
const KEYS: [&str; 7] = [
    "name",
    "contract",
    "entry",
    "builds_on",
    "surfaces",
    "content",
    "thumbnail",
];

/// What the application a pack is for tells [`crate::AssetPack::open`].
#[derive(Clone, Copy, Debug)]
pub struct PackHost<'a> {
    /// The stylesheet entry of a pack with no manifest, and of a manifest
    /// that names no `entry`.
    pub default_entry: &'a str,
    /// The first-party views a manifest's `builds_on` may name, beside
    /// `"none"`.
    pub views: &'a [&'a str],
}

/// What a pack's styling is laid over (C15).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildsOn {
    /// A first-party view, one of [`PackHost::views`].
    View(String),
    /// `"none"`: no first-party view, so the pack styles the structural
    /// base alone.
    NoView,
}

/// A pack's `pack.json`, parsed and checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    name: String,
    contract: u32,
    entry: String,
    builds_on: BuildsOn,
    surfaces: BTreeMap<String, String>,
    content: Vec<Value>,
    thumbnail: Option<String>,
    unknown_keys: Vec<String>,
}

impl Manifest {
    /// The manifest `json` holds, for a pack meant for `host`.
    ///
    /// It must be one JSON object holding `name`, a non-empty string;
    /// `contract`, an integer from 0 to 2^32 - 1; and `builds_on`, `"none"`
    /// or one of `host`'s views. It may hold `entry`, a string, by default
    /// `host`'s default entry; `surfaces`, an object whose values are
    /// strings; `content`, an array; and `thumbnail`, a string. A key of
    /// another name is kept in [`Manifest::unknown_keys`] and does not
    /// refuse the manifest, so a pack written for a later manifest still
    /// applies. Whether `entry` is a stylesheet the pack holds is checked as
    /// the pack is compiled, and whether `thumbnail` is a picture it holds
    /// as the pack is opened ([`crate::AssetPack::open`]).
    pub fn parse(json: &str, host: &PackHost) -> Result<Self, Error> {
        let value: Value =
            serde_json::from_str(json).map_err(|e| Error::ManifestSyntax(e.to_string()))?;
        let Value::Object(object) = value else {
            return Err(Error::ManifestNotObject);
        };
        let name = string(&object, "name")?.ok_or(Error::ManifestMissing("name"))?;
        if name.is_empty() {
            return Err(field("name", "a non-empty string"));
        }
        let contract = match object.get("contract") {
            None => return Err(Error::ManifestMissing("contract")),
            Some(value) => value
                .as_u64()
                .and_then(|contract| u32::try_from(contract).ok())
                .ok_or_else(|| field("contract", "an integer from 0 to 4294967295"))?,
        };
        let entry = string(&object, "entry")?.unwrap_or(host.default_entry);
        let builds_on =
            match string(&object, "builds_on")?.ok_or(Error::ManifestMissing("builds_on"))? {
                "none" => BuildsOn::NoView,
                view if host.views.contains(&view) => BuildsOn::View(view.to_string()),
                view => {
                    return Err(Error::UnknownView {
                        view: view.to_string(),
                        views: host.views.join(", "),
                    });
                }
            };
        let surfaces = match object.get("surfaces") {
            None => BTreeMap::new(),
            Some(Value::Object(surfaces)) => surfaces
                .iter()
                .map(|(surface, presentation)| match presentation {
                    Value::String(presentation) => Ok((surface.clone(), presentation.clone())),
                    _ => Err(field(&format!("surfaces.{surface}"), "a string")),
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(field("surfaces", "an object")),
        };
        let content = match object.get("content") {
            None => Vec::new(),
            Some(Value::Array(content)) => content.clone(),
            Some(_) => return Err(field("content", "an array")),
        };
        let thumbnail = string(&object, "thumbnail")?.map(str::to_string);
        let mut unknown_keys: Vec<String> = object
            .keys()
            .filter(|key| !KEYS.contains(&key.as_str()))
            .cloned()
            .collect();
        unknown_keys.sort();
        Ok(Self {
            name: name.to_string(),
            contract,
            entry: entry.to_string(),
            builds_on,
            surfaces,
            content,
            thumbnail,
            unknown_keys,
        })
    }

    /// The pack's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The contract integer the pack was written against (C14).
    pub fn contract(&self) -> u32 {
        self.contract
    }

    /// The pack's stylesheet entry.
    pub fn entry(&self) -> &str {
        &self.entry
    }

    /// What the pack's styling is laid over.
    pub fn builds_on(&self) -> &BuildsOn {
        &self.builds_on
    }

    /// Each surface the pack declares, with the presentation it asks for
    /// (C18), as the manifest spells them.
    pub fn surfaces(&self) -> &BTreeMap<String, String> {
        &self.surfaces
    }

    /// The pack's declared content (C20), each item as the manifest holds
    /// it.
    pub fn content(&self) -> &[Value] {
        &self.content
    }

    /// The entry that is the pack's picture, which stands for the pack where
    /// packs are listed. [`crate::AssetPack::thumbnail`] is the picture.
    pub fn thumbnail(&self) -> Option<&str> {
        self.thumbnail.as_deref()
    }

    /// The keys of the manifest that are none of those it may hold, sorted.
    pub fn unknown_keys(&self) -> &[String] {
        &self.unknown_keys
    }
}

/// The string at `key` of `object`, `None` when there is no `key`.
fn string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, Error> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(field(key, "a string")),
    }
}

fn field(field: &str, expected: &'static str) -> Error {
    Error::ManifestField {
        field: field.to_string(),
        expected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: PackHost = PackHost {
        default_entry: "table.scss",
        views: &["graphical", "experimental"],
    };

    const FULL: &str = r#"{
        "name": "Example",
        "contract": 3,
        "entry": "felt.css",
        "builds_on": "experimental",
        "surfaces": { "missed-blinds": "felt" },
        "content": [{ "id": "intro" }],
        "thumbnail": "art/felt.webp"
    }"#;

    fn parse(json: &str) -> Result<Manifest, Error> {
        Manifest::parse(json, &HOST)
    }

    /// The error naming `field` and `expected` of a manifest of `json`.
    fn field_error(json: &str) -> Option<(String, &'static str)> {
        match parse(json) {
            Err(Error::ManifestField { field, expected }) => Some((field, expected)),
            _ => None,
        }
    }

    #[test]
    fn reads_every_field() -> Result<(), Box<dyn std::error::Error>> {
        let manifest = parse(FULL)?;
        assert_eq!(manifest.name(), "Example");
        assert_eq!(manifest.contract(), 3);
        assert_eq!(manifest.entry(), "felt.css");
        assert_eq!(
            manifest.builds_on(),
            &BuildsOn::View("experimental".to_string())
        );
        assert_eq!(
            manifest.surfaces().get("missed-blinds").map(String::as_str),
            Some("felt")
        );
        assert_eq!(manifest.content().len(), 1);
        assert_eq!(manifest.thumbnail(), Some("art/felt.webp"));
        assert!(manifest.unknown_keys().is_empty());
        Ok(())
    }

    #[test]
    fn defaults_the_optional_fields() -> Result<(), Box<dyn std::error::Error>> {
        let manifest = parse(r#"{"name": "N", "contract": 1, "builds_on": "none"}"#)?;
        assert_eq!(manifest.entry(), "table.scss");
        assert_eq!(manifest.builds_on(), &BuildsOn::NoView);
        assert!(manifest.surfaces().is_empty());
        assert!(manifest.content().is_empty());
        assert_eq!(manifest.thumbnail(), None);
        Ok(())
    }

    #[test]
    fn keeps_unknown_keys_without_refusing() -> Result<(), Box<dyn std::error::Error>> {
        let manifest = parse(
            r#"{"name": "N", "contract": 1, "builds_on": "none", "lobby": "l.css", "Name": 2}"#,
        )?;
        assert_eq!(manifest.unknown_keys(), ["Name", "lobby"]);
        Ok(())
    }

    #[test]
    fn refuses_a_missing_required_field() {
        for (json, missing) in [
            (r#"{"contract": 1, "builds_on": "none"}"#, "name"),
            (r#"{"name": "N", "builds_on": "none"}"#, "contract"),
            (r#"{"name": "N", "contract": 1}"#, "builds_on"),
        ] {
            assert!(
                matches!(parse(json), Err(Error::ManifestMissing(name)) if name == missing),
                "{json}"
            );
        }
    }

    #[test]
    fn refuses_a_field_of_the_wrong_type() {
        for (json, field, expected) in [
            (
                r#"{"name": 1, "contract": 1, "builds_on": "none"}"#,
                "name",
                "a string",
            ),
            (
                r#"{"name": "", "contract": 1, "builds_on": "none"}"#,
                "name",
                "a non-empty string",
            ),
            (
                r#"{"name": "N", "contract": "1", "builds_on": "none"}"#,
                "contract",
                "an integer from 0 to 4294967295",
            ),
            (
                r#"{"name": "N", "contract": 1.0, "builds_on": "none"}"#,
                "contract",
                "an integer from 0 to 4294967295",
            ),
            (
                r#"{"name": "N", "contract": -1, "builds_on": "none"}"#,
                "contract",
                "an integer from 0 to 4294967295",
            ),
            (
                r#"{"name": "N", "contract": 4294967296, "builds_on": "none"}"#,
                "contract",
                "an integer from 0 to 4294967295",
            ),
            (
                r#"{"name": "N", "contract": 1, "builds_on": "none", "entry": ["a.css"]}"#,
                "entry",
                "a string",
            ),
            (
                r#"{"name": "N", "contract": 1, "builds_on": null}"#,
                "builds_on",
                "a string",
            ),
            (
                r#"{"name": "N", "contract": 1, "builds_on": "none", "surfaces": []}"#,
                "surfaces",
                "an object",
            ),
            (
                r#"{"name": "N", "contract": 1, "builds_on": "none", "surfaces": {"s": true}}"#,
                "surfaces.s",
                "a string",
            ),
            (
                r#"{"name": "N", "contract": 1, "builds_on": "none", "content": {}}"#,
                "content",
                "an array",
            ),
            (
                r#"{"name": "N", "contract": 1, "builds_on": "none", "thumbnail": null}"#,
                "thumbnail",
                "a string",
            ),
        ] {
            assert_eq!(
                field_error(json),
                Some((field.to_string(), expected)),
                "{json}"
            );
        }
    }

    #[test]
    fn names_the_field_in_its_error() {
        let error = parse(r#"{"name": "N", "contract": "1", "builds_on": "none"}"#)
            .err()
            .map(|e| e.to_string());
        assert_eq!(
            error.as_deref(),
            Some("pack.json's `contract` must be an integer from 0 to 4294967295")
        );
    }

    #[test]
    fn refuses_a_view_the_host_does_not_offer() {
        let error = parse(r#"{"name": "N", "contract": 1, "builds_on": "Graphical"}"#);
        assert!(
            matches!(
                &error,
                Err(Error::UnknownView { view, views })
                    if view == "Graphical" && views == "graphical, experimental"
            ),
            "{error:?}"
        );
    }

    #[test]
    fn refuses_what_is_not_one_json_object() {
        assert!(matches!(parse("{"), Err(Error::ManifestSyntax(_))));
        assert!(matches!(parse(""), Err(Error::ManifestSyntax(_))));
        assert!(matches!(
            parse("\u{feff}{\"name\": \"N\"}"),
            Err(Error::ManifestSyntax(_))
        ));
        assert!(matches!(parse("[]"), Err(Error::ManifestNotObject)));
        assert!(matches!(parse("\"pack\""), Err(Error::ManifestNotObject)));
    }
}
