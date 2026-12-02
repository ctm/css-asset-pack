//! The Sass importer of a pack's own entries ([`PackImporter`]), so that a
//! Sass stylesheet of a pack may `@use`, `@forward`, `@import` or
//! `meta.load-css()` another Sass or CSS entry of the same zip, and nothing
//! outside it.

use {
    super::{Builder, Error, has_suffix},
    sasso::{CanonicalUrl, CanonicalizeContext, Importer, ImporterError, ImporterResult, Syntax},
    std::{
        cell::RefCell,
        io::{Read, Seek},
    },
};

/// Resolves a Sass load to an entry of the pack `builder` reads, each entry
/// read as [`Builder::entry`] reads one, so under the same limits.
///
/// A URL is resolved against the directory of the stylesheet that loads it
/// and then against the root of the zip, as a load path is, its `.` and `..`
/// segments collapsed; one that climbs above the root from the directory
/// of the stylesheet that loads it is refused. A URL
/// with no extension names the first of `name.scss`, `_name.scss`,
/// `name.sass`, `_name.sass`, `name.css`, `_name.css` and then the same six
/// as `name/index` and `name/_index` that is an entry. A URL with a scheme,
/// such as `sass:math`, is not this importer's. The entry is matched
/// exactly, as every entry is.
pub(super) struct PackImporter<'a, R> {
    builder: RefCell<&'a mut Builder<R>>,
    /// The entry being compiled, against whose directory a load from it is
    /// resolved.
    entry: String,
    /// The first error reading an entry met, returned in place of the Sass
    /// error that reports it, so that a limit is reported as itself.
    failure: RefCell<Option<Error>>,
}

impl<'a, R: Read + Seek> PackImporter<'a, R> {
    pub(super) fn new(builder: &'a mut Builder<R>, entry: &str) -> Self {
        Self {
            builder: RefCell::new(builder),
            entry: entry.to_string(),
            failure: RefCell::new(None),
        }
    }

    /// The error reading an entry met, if any.
    pub(super) fn into_failure(self) -> Option<Error> {
        self.failure.into_inner()
    }

    /// The first entry of the pack the stylesheet at `path`, no extension
    /// given, names.
    fn found(&self, path: &str) -> Option<String> {
        let builder = self.builder.borrow();
        if [".scss", ".sass", ".css"]
            .iter()
            .any(|suffix| has_suffix(path, suffix))
        {
            return builder.has_entry(path).then(|| path.to_string());
        }
        let (directory, name) = match path.rsplit_once('/') {
            Some((directory, name)) => (format!("{directory}/"), name),
            None => (String::new(), path),
        };
        let bases = [
            (directory.clone(), name.to_string()),
            (format!("{path}/"), "index".to_string()),
        ];
        bases.iter().find_map(|(directory, name)| {
            ["scss", "sass", "css"].iter().find_map(|extension| {
                [
                    format!("{directory}{name}.{extension}"),
                    format!("{directory}_{name}.{extension}"),
                ]
                .into_iter()
                .find(|candidate| builder.has_entry(candidate))
            })
        })
    }
}

/// `url`, written in the stylesheet at `from`, as a path from the root of
/// the zip, its `.` and `..` segments collapsed, or `None` when it climbs
/// above the root.
fn joined(from: &str, url: &str) -> Option<String> {
    let mut segments: Vec<&str> = from.split('/').collect();
    segments.pop();
    for segment in url.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment),
        }
    }
    Some(segments.join("/"))
}

fn refused(message: String) -> ImporterError {
    ImporterError { message }
}

impl<R: Read + Seek> Importer for PackImporter<'_, R> {
    fn canonicalize(
        &self,
        url: &str,
        ctx: &CanonicalizeContext<'_>,
    ) -> Result<Option<CanonicalUrl>, ImporterError> {
        if url.contains(':') {
            return Ok(None);
        }
        // The entry, compiled from a string, is the containing stylesheet of
        // no URL, which sasso gives as an empty one.
        let from = ctx
            .containing_url
            .map(CanonicalUrl::as_str)
            .filter(|from| !from.is_empty())
            .unwrap_or(&self.entry);
        let relative = joined(from, url)
            .ok_or_else(|| refused(format!("{url} climbs above the root of the pack")))?;
        Ok(self
            .found(&relative)
            .or_else(|| joined("", url).and_then(|from_root| self.found(&from_root)))
            .map(CanonicalUrl::new))
    }

    fn load(&self, canonical: &CanonicalUrl) -> Result<Option<ImporterResult>, ImporterError> {
        let name = canonical.as_str();
        let read = self
            .builder
            .borrow_mut()
            .entry(name)
            .and_then(|bytes| String::from_utf8(bytes).map_err(Error::NotUtf8));
        let contents = match read {
            Ok(contents) => contents,
            Err(e) => {
                let message = format!("{name}: {e}");
                self.failure.borrow_mut().get_or_insert(e);
                return Err(refused(message));
            }
        };
        let syntax = if has_suffix(name, ".sass") {
            Syntax::Sass
        } else if has_suffix(name, ".css") {
            Syntax::Css
        } else {
            Syntax::Scss
        };
        Ok(Some(ImporterResult {
            contents,
            syntax,
            source_map_url: None,
        }))
    }
}
