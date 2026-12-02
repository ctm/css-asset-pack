//! The checks on a stylesheet's compiled CSS, the text the client is given,
//! which make the compiler a security boundary however its input was
//! walked (C16 of mb2's `doc/ui-skinning-plan-2233.md`). Printing can join
//! tokens the URL pass saw apart, as a dropped comment once did, so what
//! the pass rewrote is not trusted: every URL the compiled CSS could fetch
//! must be an object URL this build made of an entry, an allowed `data:`
//! URI or a `#fragment` ([`allowed`]). Two independent checks hold it to
//! that, each enough alone:
//! - [`reparsed`] parses the compiled CSS again with lightningcss and walks
//!   every URL its tree holds;
//! - [`scanned`] reads the text itself, as a browser's tokenizer would,
//!   with no parser between, and fails closed on what it cannot read.

use {
    super::{Error, fetches_nothing, is_image_function, is_url_function, parse_stylesheet},
    lightningcss::{
        properties::custom::{Function, Token, TokenOrValue},
        rules::CssRule,
        values::{image::Image, url::Url},
        visit_types,
        visitor::{Visit, VisitTypes, Visitor},
    },
    std::collections::HashSet,
};

/// Whether the compiled CSS may fetch `url`: an object URL this build made
/// of one of the pack's entries, or a URL that fetches nothing.
fn allowed(url: &str, made: &HashSet<String>) -> bool {
    made.contains(url) || fetches_nothing(url)
}

fn refuse(check: &'static str, value: &str) -> Error {
    Error::UnsafeOutput {
        check,
        value: value.to_string(),
    }
}

/// Whether a function named `name` fetches a string argument directly
/// within it: `image()` and `image-set()`, and `cross-fade()`, which
/// fetches none, so a string in it is refused unless allowed.
fn fetches_strings(name: &str) -> bool {
    is_image_function(name) || strip_vendor(&name.to_ascii_lowercase()) == "cross-fade"
}

/// `name` without a vendor prefix such as `-webkit-`.
fn strip_vendor(name: &str) -> &str {
    name.strip_prefix('-')
        .and_then(|prefixed| prefixed.split_once('-').map(|(_, name)| name))
        .unwrap_or(name)
}

const REPARSED: &str = "re-parse of the compiled CSS";
const SCANNED: &str = "scan of the compiled CSS's text";

/// Parses `css`, a stylesheet's compiled CSS, again and refuses any URL in
/// it that is not [`allowed`]: a `url()`, an `@import`, an `image-set()`
/// option, a `@property` rule's initial value, and in what lightningcss
/// keeps as tokens a function named `url` or `src` in any case, which must
/// hold one string, a string an `image()`, `image-set()` or `cross-fade()`
/// holds, a url token and a bad url token. A comment kept among tokens is
/// refused too, since the printer would drop it.
pub(super) fn reparsed(css: &str, filename: &str, made: &HashSet<String>) -> Result<(), Error> {
    let mut sheet =
        parse_stylesheet(css, filename, None).map_err(|e| Error::CantParse(e.to_string()))?;
    sheet.visit(&mut Verifier { made })
}

struct Verifier<'a> {
    made: &'a HashSet<String>,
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
        if fetches_strings(&function.name) {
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
            CssRule::Import(import) => self.check(&import.url)?,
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

/// What a function the scan meets does with what it holds.
#[derive(Clone, Copy, PartialEq)]
enum Holder {
    /// A bracket or a function that fetches nothing it holds.
    Other,
    /// `image()`, `image-set()` or `cross-fade()`: each string directly in
    /// it must be allowed ([`fetches_strings`]).
    Strings,
}

/// Reads `css`, a stylesheet's compiled CSS, as text and refuses a URL in
/// it that is not [`allowed`], with no parser between. Comments are
/// removed first, joining what was either side of each, which can only
/// make more of the text read as a URL. Escapes are decoded, and a name is
/// matched in any case. A URL is the argument of a function named `url` or
/// `src` (an unquoted one or one string, anything else refused), a string
/// directly within an `image()`, `image-set()` or `cross-fade()`, prefixed
/// or not, and the string of an `@import` (anything but a string or a
/// `url()` after it refused). A string elsewhere is text, as `content`
/// holds, and is skipped.
pub(super) fn scanned(css: &str, made: &HashSet<String>) -> Result<(), Error> {
    let text: Vec<char> = without_comments(css).chars().collect();
    let check = |url: &str| {
        if allowed(url, made) {
            Ok(())
        } else {
            Err(refuse(SCANNED, url))
        }
    };
    let mut holders = Vec::new();
    let mut i = 0;
    while let Some(&c) = text.get(i) {
        match c {
            '"' | '\'' => {
                let (string, next) = read_string(&text, i);
                if holders.last() == Some(&Holder::Strings) {
                    check(&string)?;
                }
                i = next;
            }
            '(' | '[' | '{' => {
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
                    match text.get(i) {
                        Some('"' | '\'') => {
                            let (string, next) = read_string(&text, i);
                            check(&string)?;
                            i = next;
                        }
                        // A `url()`, read as a function on the next turn.
                        Some(c) if is_name_char(*c) || *c == '\\' => {}
                        _ => return Err(refuse(SCANNED, "@import")),
                    }
                }
            }
            c if is_name_char(c) || c == '\\' => {
                let (name, next) = read_name(&text, i);
                i = next;
                if text.get(i) != Some(&'(') {
                    continue;
                }
                i += 1;
                if is_url_function(&name) {
                    let (url, next) = read_url_argument(&text, i)
                        .ok_or_else(|| Error::BadUrlFunction(name.clone()))?;
                    check(&url)?;
                    i = next;
                } else if fetches_strings(&name) {
                    holders.push(Holder::Strings);
                } else {
                    holders.push(Holder::Other);
                }
            }
            _ => i += 1,
        }
    }
    Ok(())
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
    while text.get(i).is_some_and(|c| c.is_whitespace()) {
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
        if text.get(j) == Some(&'\r') && text.get(j + 1) == Some(&'\n') {
            j += 2;
        } else if text.get(j).is_some_and(|c| c.is_whitespace()) {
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
                    c if c.is_whitespace() => break,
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
