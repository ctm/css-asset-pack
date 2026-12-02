//! The checks on a stylesheet's compiled CSS, the text the client is given,
//! which make the compiler a security boundary however its input was
//! walked (C16 of mb2's `doc/ui-skinning-plan-2233.md`). Printing can join
//! tokens the URL pass saw apart, as a dropped comment once did, so what
//! the pass rewrote is not trusted: every URL the compiled CSS could fetch
//! must be an object URL this build made of an entry, an allowed `data:`
//! URI or a `#fragment` ([`allowed`]), an `@import` must be an object URL
//! of a stylesheet this build compiled, and a function that takes images
//! may hold only what is listed there ([`super::unlisted_in_image`]),
//! since a browser could substitute anything else into a string it
//! fetches, which no check has read. Two independent checks hold it to that, so a
//! hole in one need not be a hole in the boundary, and the stylesheet is
//! refused if either refuses:
//! - [`reparsed`] parses the compiled CSS again with lightningcss and walks
//!   every URL its tree holds;
//! - [`scanned`] reads the text itself, preprocessed and tokenized as
//!   css-syntax-3 says a browser does, with no parser between, and fails
//!   closed on what it cannot read.

use {
    super::{
        Error, InImage, fetches_nothing, in_image, is_url_function, parse_stylesheet, takes_images,
        unlisted_in_image,
    },
    lightningcss::{
        properties::custom::{Function, Token, TokenOrValue},
        rules::CssRule,
        values::{image::Image, url::Url},
        visit_types,
        visitor::{Visit, VisitTypes, Visitor},
    },
    std::collections::HashSet,
};

/// The object URLs a build has made of the pack's entries.
#[derive(Default)]
pub(super) struct Made {
    /// Each object URL the build made.
    pub(super) urls: HashSet<String>,
    /// Those of stylesheets, which the build compiled, the only ones an
    /// `@import` may load.
    pub(super) stylesheets: HashSet<String>,
}

/// Whether the compiled CSS may fetch `url`: an object URL this build made
/// of one of the pack's entries, or a URL that fetches nothing.
fn allowed(url: &str, made: &Made) -> bool {
    made.urls.contains(url) || fetches_nothing(url)
}

fn refuse(check: &'static str, value: &str) -> Error {
    Error::UnsafeOutput {
        check,
        value: value.to_string(),
    }
}

/// The value an output check names when it refuses `found` within
/// `function`, a function that takes images.
fn unlisted(function: &str, found: &str) -> String {
    format!("{function}(… {found} …)")
}

const REPARSED: &str = "re-parse of the compiled CSS";
const SCANNED: &str = "scan of the compiled CSS's text";

/// Parses `css`, a stylesheet's compiled CSS, again and refuses any URL in
/// it that is not [`allowed`]: a `url()`, an `image-set()` option, a
/// `@property` rule's initial value, and in what lightningcss keeps as
/// tokens a function named `url` or `src` in any case, which must hold one
/// string, a string an `image()`, `image-set()` or `cross-fade()` holds, a
/// url token and a bad url token. An `@import` must be of a stylesheet the
/// build compiled. Anything within an `image()`, `image-set()` or
/// `cross-fade()` that [`unlisted_in_image`] does not list is refused, and
/// so is a comment kept among tokens, since the printer would drop it.
pub(super) fn reparsed(css: &str, filename: &str, made: &Made) -> Result<(), Error> {
    let mut sheet =
        parse_stylesheet(css, filename, None).map_err(|e| Error::CantParse(e.to_string()))?;
    sheet.visit(&mut Verifier { made })
}

struct Verifier<'a> {
    made: &'a Made,
}

impl Verifier<'_> {
    fn check(&self, url: &str) -> Result<(), Error> {
        if allowed(url, self.made) {
            Ok(())
        } else {
            Err(refuse(REPARSED, url))
        }
    }
}

impl<'i> Visitor<'i> for Verifier<'_> {
    type Error = Error;

    fn visit_types(&self) -> VisitTypes {
        visit_types!(RULES | URLS | IMAGES | FUNCTIONS | TOKENS)
    }

    fn visit_url(&mut self, url: &mut Url<'i>) -> Result<(), Self::Error> {
        self.check(&url.url)
    }

    fn visit_image(&mut self, image: &mut Image<'i>) -> Result<(), Self::Error> {
        match image {
            Image::Url(url) => self.visit_url(url),
            Image::ImageSet(set) => set
                .options
                .iter_mut()
                .try_for_each(|option| self.visit_image(&mut option.image)),
            Image::None | Image::Gradient(_) => Ok(()),
        }
    }

    fn visit_function(&mut self, function: &mut Function<'i>) -> Result<(), Self::Error> {
        if is_url_function(&function.name) {
            let mut arguments = function
                .arguments
                .0
                .iter()
                .filter(|token| !token.is_whitespace());
            return match (arguments.next(), arguments.next()) {
                (Some(TokenOrValue::Token(Token::String(url))), None) => self.check(url),
                _ => Err(Error::BadUrlFunction(function.name.to_string())),
            };
        }
        if takes_images(&function.name) {
            if let Some(found) = unlisted_in_image(&function.arguments, true) {
                return Err(refuse(REPARSED, &unlisted(&function.name, &found)));
            }
            for token in &function.arguments.0 {
                if let TokenOrValue::Token(Token::String(url)) = token {
                    self.check(url)?;
                }
            }
        }
        function.visit_children(self)
    }

    fn visit_token(&mut self, token: &mut TokenOrValue<'i>) -> Result<(), Self::Error> {
        match token {
            TokenOrValue::Token(Token::UnquotedUrl(url) | Token::BadUrl(url)) => self.check(url)?,
            TokenOrValue::Token(Token::Comment(comment)) => {
                return Err(Error::CommentInValue(comment.to_string()));
            }
            _ => {}
        }
        token.visit_children(self)
    }

    fn visit_rule(&mut self, rule: &mut CssRule<'i>) -> Result<(), Self::Error> {
        match rule {
            CssRule::Import(import) if !self.made.stylesheets.contains(&*import.url) => {
                return Err(refuse(REPARSED, &import.url));
            }
            CssRule::Property(property) => {
                if let Some(initial_value) = &mut property.initial_value {
                    super::visit_component(self, initial_value)?;
                }
            }
            _ => {}
        }
        rule.visit_children(self)
    }
}

/// What a function or bracket the scan meets does with what it holds.
/// Within an image function only [`Holder::Image`], [`Holder::Type`] and
/// [`Holder::Plain`] are pushed, so the last one says whether the scan is
/// within one.
#[derive(Clone, Copy, PartialEq)]
enum Holder {
    /// A bracket or a function outside any image function.
    Other,
    /// `image()`, `image-set()` or `cross-fade()` ([`takes_images`]): each
    /// string directly in it must be allowed.
    Image,
    /// `type()` within an image function: a string in it is a media type.
    Type,
    /// A function [`in_image`] lists as plain, or a parenthesis, within an
    /// image function: no string may be in it.
    Plain,
}

/// Reads `css`, a stylesheet's compiled CSS, as text and refuses a URL in
/// it that is not [`allowed`], with no parser between. The text is
/// preprocessed as a browser preprocesses it ([`preprocessed`]). Comments
/// are removed next, joining what was either side of each, which can only
/// make more of the text read as a URL. Escapes are decoded, and a name is
/// matched in any case. A URL is the argument of a function named `url` or
/// `src` (an unquoted one or one string, anything else refused), and a
/// string directly within an `image()`, `image-set()` or `cross-fade()`,
/// prefixed or not. Within one of those, as [`unlisted_in_image`] says, a
/// function [`in_image`] does not list, a dashed ident, a string in a
/// plain function or a parenthesis, a `[`, a `{`, a `:`, a `;` and an `@`
/// are refused. An `@import`'s string or `url()` must be of a
/// stylesheet the build compiled, and anything else after it is refused. A
/// string elsewhere is text, as `content` holds, and is skipped.
pub(super) fn scanned(css: &str, made: &Made) -> Result<(), Error> {
    let text: Vec<char> = without_comments(&preprocessed(css)).chars().collect();
    let check = |url: &str| {
        if allowed(url, made) {
            Ok(())
        } else {
            Err(refuse(SCANNED, url))
        }
    };
    let check_import = |url: &str| {
        if made.stylesheets.contains(url) {
            Ok(())
        } else {
            Err(refuse(SCANNED, url))
        }
    };
    let mut holders = Vec::new();
    let mut i = 0;
    while let Some(&c) = text.get(i) {
        let within_image = matches!(
            holders.last(),
            Some(Holder::Image | Holder::Type | Holder::Plain)
        );
        match c {
            '"' | '\'' => {
                let (string, next) = read_string(&text, i);
                match holders.last() {
                    Some(Holder::Image) => check(&string)?,
                    Some(Holder::Plain) => {
                        return Err(refuse(SCANNED, &unlisted("an image function", &string)));
                    }
                    _ => {}
                }
                i = next;
            }
            '[' | '{' | ':' | ';' | '@' if within_image => {
                return Err(refuse(
                    SCANNED,
                    &unlisted("an image function", &c.to_string()),
                ));
            }
            '(' => {
                holders.push(if within_image {
                    Holder::Plain
                } else {
                    Holder::Other
                });
                i += 1;
            }
            '[' | '{' => {
                holders.push(Holder::Other);
                i += 1;
            }
            ')' | ']' | '}' => {
                holders.pop();
                i += 1;
            }
            '@' => {
                let (name, next) = read_name(&text, i + 1);
                i = next;
                if name.eq_ignore_ascii_case("import") {
                    i = skip_whitespace(&text, i);
                    let (url, next) = match text.get(i) {
                        Some('"' | '\'') => read_string(&text, i),
                        Some(c) if is_name_char(*c) || *c == '\\' => {
                            let (name, next) = read_name(&text, i);
                            if !is_url_function(&name) || text.get(next) != Some(&'(') {
                                return Err(refuse(SCANNED, "@import"));
                            }
                            read_url_argument(&text, next + 1)
                                .ok_or_else(|| Error::BadUrlFunction(name.clone()))?
                        }
                        _ => return Err(refuse(SCANNED, "@import")),
                    };
                    check_import(&url)?;
                    i = next;
                }
            }
            c if is_name_char(c) || c == '\\' => {
                let (name, next) = read_name(&text, i);
                // A backslash that starts no escape, before an LF or at the
                // end, starts no name either: a delim to CSS.
                if next == i {
                    i += 1;
                    continue;
                }
                i = next;
                if text.get(i) != Some(&'(') {
                    if within_image && name.starts_with("--") {
                        return Err(refuse(SCANNED, &unlisted("an image function", &name)));
                    }
                    continue;
                }
                i += 1;
                let kind = within_image.then(|| in_image(&name));
                if is_url_function(&name) {
                    let (url, next) = read_url_argument(&text, i)
                        .ok_or_else(|| Error::BadUrlFunction(name.clone()))?;
                    check(&url)?;
                    i = next;
                } else if takes_images(&name) {
                    holders.push(Holder::Image);
                } else {
                    holders.push(match kind {
                        None => Holder::Other,
                        Some(InImage::Strings) => Holder::Type,
                        Some(InImage::Plain) => Holder::Plain,
                        Some(InImage::Url | InImage::Unlisted) => {
                            return Err(refuse(
                                SCANNED,
                                &unlisted("an image function", &format!("{name}()")),
                            ));
                        }
                    });
                }
            }
            _ => i += 1,
        }
    }
    Ok(())
}

/// `css` preprocessed as css-syntax-3 (section 3.3) says a browser does
/// before it tokenizes: each CR LF pair, CR and FF made one LF, and each
/// NUL a U+FFFD.
fn preprocessed(css: &str) -> String {
    css.replace("\r\n", "\n")
        .replace(['\r', '\u{c}'], "\n")
        .replace('\0', "\u{FFFD}")
}

/// Whether `c` is whitespace to CSS once preprocessed: a space, a tab or
/// an LF. Other Unicode spaces are name characters.
fn is_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n')
}

/// `css` with every comment outside a string removed, an unterminated one
/// to the end.
fn without_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut chars = css.chars().peekable();
    let mut quote = None;
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                out.push(c);
                if c == '\\' {
                    if let Some(escaped) = chars.next() {
                        out.push(escaped);
                    }
                } else if c == q {
                    quote = None;
                }
            }
            None if c == '/' && chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            None => {
                if c == '"' || c == '\'' {
                    quote = Some(c);
                }
                out.push(c);
            }
        }
    }
    out
}

/// Whether `c` may be part of a name: an ident or a function's.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii()
}

fn skip_whitespace(text: &[char], mut i: usize) -> usize {
    while text.get(i).is_some_and(|&c| is_whitespace(c)) {
        i += 1;
    }
    i
}

/// The character the escape at `text[i]`, a backslash, stands for, and
/// where what follows it starts: up to six hex digits and one whitespace
/// after them, or the one character after the backslash.
fn read_escape(text: &[char], i: usize) -> (Option<char>, usize) {
    let mut j = i + 1;
    let mut value = 0u32;
    while j < i + 7
        && let Some(digit) = text.get(j).and_then(|c| c.to_digit(16))
    {
        value = value * 16 + digit;
        j += 1;
    }
    if j > i + 1 {
        if text.get(j).is_some_and(|&c| is_whitespace(c)) {
            j += 1;
        }
        let c = char::from_u32(value)
            .filter(|&c| c != '\0')
            .unwrap_or('\u{FFFD}');
        return (Some(c), j);
    }
    match text.get(i + 1) {
        // An escaped newline, which a string continues across.
        Some('\n') => (None, i + 2),
        Some(&c) => (Some(c), i + 2),
        None => (None, i + 1),
    }
}

/// The name that starts at `text[i]`, escapes decoded, and where it ends.
fn read_name(text: &[char], mut i: usize) -> (String, usize) {
    let mut name = String::new();
    while let Some(&c) = text.get(i) {
        if c == '\\' && text.get(i + 1).is_some_and(|c| *c != '\n') {
            let (decoded, next) = read_escape(text, i);
            name.extend(decoded);
            i = next;
        } else if is_name_char(c) {
            name.push(c);
            i += 1;
        } else {
            break;
        }
    }
    (name, i)
}

/// The string that starts at `text[i]`, its opening quote, escapes decoded,
/// and where it ends, past its closing quote or at the end of the text.
fn read_string(text: &[char], i: usize) -> (String, usize) {
    let quote = text[i];
    let mut string = String::new();
    let mut j = i + 1;
    while let Some(&c) = text.get(j) {
        if c == quote {
            return (string, j + 1);
        }
        if c == '\\' {
            let (decoded, next) = read_escape(text, j);
            string.extend(decoded);
            j = next;
        } else {
            string.push(c);
            j += 1;
        }
    }
    (string, j)
}

/// The argument of a `url(` or `src(` whose argument starts at `text[i]`,
/// and where the function ends, past its `)`: one string, or an unquoted
/// URL, each with whitespace either side. `None` for anything else.
fn read_url_argument(text: &[char], i: usize) -> Option<(String, usize)> {
    let mut j = skip_whitespace(text, i);
    let url = match text.get(j) {
        Some('"' | '\'') => {
            let (string, next) = read_string(text, j);
            j = next;
            string
        }
        _ => {
            let mut url = String::new();
            while let Some(&c) = text.get(j) {
                match c {
                    ')' => break,
                    '\\' => {
                        let (decoded, next) = read_escape(text, j);
                        url.extend(decoded);
                        j = next;
                    }
                    '"' | '\'' | '(' => return None,
                    c if is_whitespace(c) => break,
                    c => {
                        url.push(c);
                        j += 1;
                    }
                }
            }
            url
        }
    };
    j = skip_whitespace(text, j);
    (text.get(j) == Some(&')')).then_some((url, j + 1))
}
