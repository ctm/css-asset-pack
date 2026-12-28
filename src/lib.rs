#[cfg(not(target_arch = "wasm32"))]
use base64::{Engine as _, engine::general_purpose::STANDARD};
#[cfg(target_arch = "wasm32")]
use {
    js_sys::{Array, Uint8Array},
    web_sys::{Blob, BlobPropertyBag, Url as WebSysUrl, wasm_bindgen::JsValue},
};
use {
    lightningcss::{
        declaration::DeclarationBlock,
        error::{Error as LightningCssError, ParserError, PrinterErrorKind},
        properties::{
            Property,
            custom::{
                CustomProperty, CustomPropertyName, Function, Token, TokenList, TokenOrValue,
                UnresolvedColor,
            },
        },
        rules::{
            CssRule, CssRuleList, Location,
            font_face::{FontFaceProperty, FontFaceRule},
            font_palette_values::FontPaletteValuesProperty,
            import::ImportRule,
            layer::{LayerBlockRule, LayerName},
            supports::SupportsCondition,
            view_transition::ViewTransitionProperty,
        },
        stylesheet::{ParserOptions, PrinterOptions, StyleSheet},
        traits::ToCss,
        values::{image::Image, syntax::ParsedComponent, url::Url},
        visit_types,
        visitor::{Visit, VisitTypes, Visitor},
    },
    std::{
        collections::HashMap,
        io::{self, Read, Seek, SeekFrom},
        string::FromUtf8Error,
        sync::{Arc, RwLock},
    },
    thiserror::Error as ThisError,
    zip::{ZipArchive, result::ZipError},
};

mod manifest;
mod output_check;
mod picture;
#[cfg(feature = "sasso")]
mod sass_import;

pub use {
    manifest::{BuildsOn, MANIFEST, Manifest, PackHost},
    picture::Picture,
};

// This is needed because a `@property` rule's initial value isn't visited
// during a url visit, but if we try to visit Urls and Rules at the same
// time, then Urls within rules aren't visited.
#[derive(Clone, Copy)]
enum VisitPass {
    Urls,
    Rules,
}

#[derive(ThisError, Debug)]
pub enum Error {
    #[error("can't read zip file: {0}")]
    CantReadZipFile(ZipError),

    #[error("can't find: {0}")]
    CantFind(ZipError),

    #[error("can't read: {0}")]
    CantRead(io::Error),

    #[error("can't parse: {0}")]
    CantParse(String),

    #[error("can't serialize: {0}")]
    CantSerialize(LightningCssError<PrinterErrorKind>),

    #[error("loop detected looking up {0}")]
    LoopDetected(String),

    #[error(
        "the stylesheets include each other in a cycle, by `@import` or \
         `url()`: {0}"
    )]
    StylesheetCycle(String),

    #[error(
        "the stylesheets nest more than {limit} deep, each `@import` or \
         `url()` of a stylesheet one more"
    )]
    StylesheetsTooDeep { limit: usize },

    #[error(
        "an `@import` inside a block, which a browser ignores; an `@import` \
         may stand only at the top of a stylesheet, before every rule but \
         `@charset` and `@layer` statements"
    )]
    MisplacedImport,

    #[error(
        "`{0}` declares a `@namespace` and imports or is imported; an \
         imported stylesheet is inlined, and a namespace inlined would hold \
         beyond the stylesheet that declares it"
    )]
    NamespaceWithImport(String),

    #[error("can't convert to utf-8: #{0}")]
    NotUtf8(FromUtf8Error),

    #[cfg(target_arch = "wasm32")]
    #[error("can't create blob: #{0:?}")]
    BlobConstruction(JsValue),

    #[cfg(target_arch = "wasm32")]
    #[error("can't create object_url: #{0:?}")]
    ObjectUrlCreation(JsValue),

    #[cfg(not(feature = "sasso"))]
    #[error("needs sasso feature enabled: #{0}")]
    NeedsSasso(String),

    #[cfg(feature = "sasso")]
    #[error("can't parse sass: #{0:?}")]
    CantParseSass(sasso::Error),

    #[error(
        "can't put `@import {0} layer` in a layer: an anonymous layer has no \
         name to nest; give it one, as `layer(name)`"
    )]
    AnonymousLayerImport(String),

    #[error(
        "`url({0})` names no entry in the pack; a url() may name only an \
         entry of the pack, a `#fragment`, or a `data:` URI of an image or \
         font type with no fragment"
    )]
    UnresolvedUrl(String),

    #[error(
        "`@import {0}` names no stylesheet in the pack; an @import may name \
         only an entry of the pack whose name ends in .css, .scss or .sass, \
         in any case, which the compiler compiles"
    )]
    UnresolvedImport(String),

    #[error(
        "`{0}` is not a stylesheet: a pack's stylesheet is an entry whose \
         name ends in .css, .scss or .sass, in any case"
    )]
    NotAStylesheet(String),

    #[error(
        "`{found}` inside `{function}()`; within an image function only \
         strings outside parentheses, url()s, image functions, gradients, \
         type(), calc(), min(), max(), clamp(), colors and plain values are \
         accepted, since a browser could substitute anything else into a \
         string it fetches, and does not fetch a string within parentheses"
    )]
    UnlistedInImage { function: String, found: String },

    #[error(
        "`{0}(…)` holds something other than one string, so it names no \
         entry of the pack"
    )]
    BadUrlFunction(String),

    #[error(
        "a comment, `/*{0}*/`, inside a value lightningcss keeps as written; \
         the compiled CSS drops it and can join the tokens either side of it"
    )]
    CommentInValue(String),

    #[error(
        "the compiled CSS would fetch `{value}` (found by the {check}), which \
         is neither an object URL of the pack's own entries nor an allowed \
         `data:` URI"
    )]
    UnsafeOutput { check: &'static str, value: String },

    #[error("the pack is {size} bytes, more than the {limit} a pack may be")]
    PackTooLarge { size: u64, limit: u64 },

    #[error("{name} is more than the {limit} bytes an entry may be, unpacked")]
    EntryTooLarge { name: String, limit: u64 },

    #[error(
        "the pack's entries are more than the {limit} bytes they may be, \
         unpacked, a stylesheet counted once for each `@import` the \
         compiler inlines and a Sass stylesheet counted as the CSS it \
         compiles to"
    )]
    UnpackedTooLarge { limit: u64 },

    #[error("pack.json is not JSON: {0}")]
    ManifestSyntax(String),

    #[error("pack.json must hold one JSON object")]
    ManifestNotObject,

    #[error("pack.json has no `{0}`, which a manifest must have")]
    ManifestMissing(&'static str),

    #[error("pack.json's `{field}` must be {expected}")]
    ManifestField {
        field: String,
        expected: &'static str,
    },

    #[error(
        "pack.json's `builds_on` is `{view}`, which is neither \"none\" nor a \
         first-party view ({views})"
    )]
    UnknownView { view: String, views: String },

    #[error("pack.json's `thumbnail` is `{0}`, which names no entry in the pack")]
    ThumbnailNotFound(String),

    #[error(
        "pack.json's `thumbnail` is `{0}`, whose contents are not a PNG, JPEG \
         or WebP picture, the kinds a thumbnail may be"
    )]
    ThumbnailNotAPicture(String),

    #[error(
        "pack.json's `thumbnail` is `{name}`, which begins as a picture of \
         type {media_type} does but is cut short or damaged"
    )]
    ThumbnailDamaged {
        name: String,
        media_type: &'static str,
    },
}

/// The most bytes a pack's zip may be (C16 of mb2's
/// `doc/ui-skinning-plan-2233.md`): 8 MiB.
pub const MAX_PACK_BYTES: u64 = 8 * 1024 * 1024;

/// The most bytes one entry of a pack may be once unpacked, and the most a
/// bare stylesheet ([`AssetPack::from_css`]) may be: 4 MiB.
pub const MAX_ENTRY_BYTES: u64 = 4 * 1024 * 1024;

/// The most bytes the entries a pack uses may be once unpacked, all told:
/// [`MAX_PACK_BYTES`], so a zip whose entries compress far better than any
/// real asset (a zip bomb) is refused however small the zip is. A stylesheet
/// is counted once for each `@import` the compiler inlines, and a Sass
/// stylesheet as its CSS, once compiled, in place of its source, since Sass
/// reads a partial once however often it is loaded and a loop makes more CSS
/// than it reads. So neither repeated imports nor Sass can amplify the
/// compiled CSS past it. Sass is compiled whole before its CSS is counted, so
/// the time a Sass compile takes is not bounded by this.
pub const MAX_UNPACKED_BYTES: u64 = MAX_PACK_BYTES;

/// The most stylesheets a pack may be compiling at once: its stylesheet,
/// and one more for each `@import` or `url()` of a stylesheet within the
/// one before.
pub const MAX_STYLESHEET_DEPTH: usize = 16;

/// A CSS syntax error, located within the CSS that was checked.
///
/// `line` and `column` are both 1-based, and are 0 when the underlying error
/// carries no location. lightningcss numbers lines from 0 and columns from 1,
/// so the line it reports is incremented here.
#[derive(ThisError, Debug, Clone, PartialEq, Eq)]
#[error("{filename}:{line}:{column}: {message}")]
pub struct CssSyntaxError {
    pub filename: String,
    pub line: u32,
    pub column: u32,
    pub message: String,
}

/// Collects the errors the parser recovers from rather than failing on.
type Warnings<'i> = Arc<RwLock<Vec<LightningCssError<ParserError<'i>>>>>;

fn parse_stylesheet<'i>(
    css: &'i str,
    filename: &str,
    warnings: Option<Warnings<'i>>,
) -> Result<StyleSheet<'i>, LightningCssError<ParserError<'i>>> {
    StyleSheet::parse(
        css,
        ParserOptions {
            filename: filename.to_string(),
            warnings,
            ..Default::default()
        },
    )
}

fn syntax_error(error: LightningCssError<ParserError>, filename: &str) -> CssSyntaxError {
    let message = error.kind.to_string();

    match error.loc {
        Some(loc) => CssSyntaxError {
            filename: loc.filename,
            line: loc.line + 1,
            column: loc.column,
            message,
        },
        None => CssSyntaxError {
            filename: filename.to_string(),
            line: 0,
            column: 0,
            message,
        },
    }
}

/// Real CSS properties this lightningcss has no parser for.
///
/// It keeps a declaration whose name it does not know as a custom property, so
/// [`check_css`] reports every unlisted one as a typo. A property browsers
/// support but lightningcss does not know belongs here — the one-line fix when
/// a newly adopted property is reported. A vendor prefix earns no exemption of
/// its own, since a typo can be prefixed too, so `-ms-overflow-style` is
/// listed like any other name. `-webkit-mask-composite` has a parser no name
/// reaches: lightningcss takes the prefix off first and looks up a
/// `mask-composite` that allows none. Keep this sorted.
pub const KNOWN_UNLISTED_PROPERTIES: &[&str] = &[
    "-ms-overflow-style",
    "-webkit-line-clamp",
    "-webkit-mask-composite",
    "anchor-name",
    "border-collapse",
    "content",
    "float",
    "font-variant-numeric",
    "object-fit",
    "object-position",
    "outline-offset",
    "overflow-anchor",
    "pointer-events",
    "position-anchor",
    "position-area",
    "scrollbar-width",
    "touch-action",
    "will-change",
];

/// The `@counter-style` descriptors, which this lightningcss keeps in a plain
/// declaration block because it has no parser for any of them. An unknown name
/// in that block is measured against these instead of the property list. Keep
/// this sorted.
const COUNTER_STYLE_DESCRIPTORS: [&str; 10] = [
    "additive-symbols",
    "fallback",
    "negative",
    "pad",
    "prefix",
    "range",
    "speak-as",
    "suffix",
    "symbols",
    "system",
];

/// The `@page` descriptors, which its block holds alongside real properties.
/// Keep this sorted.
const PAGE_DESCRIPTORS: [&str; 4] = ["bleed", "marks", "page-orientation", "size"];

/// Real `@font-face` descriptors this lightningcss has no parser for.
///
/// It keeps a descriptor it cannot parse — an unknown name and a bad value
/// alike — as a custom property, so [`check_css`] reports every unlisted name
/// as a typo. A descriptor browsers support but lightningcss does not know
/// belongs here; its value is then beyond reach, so `font-display: swapp`
/// reads exactly like `font-display: swap`. Keep this sorted.
pub const KNOWN_UNLISTED_FONT_FACE_DESCRIPTORS: &[&str] = &[
    "ascent-override",
    "descent-override",
    "font-display",
    "font-feature-settings",
    "font-language-override",
    "font-named-instance",
    "font-variant",
    "font-variation-settings",
    "line-gap-override",
    "size-adjust",
];

/// Real `@font-palette-values` descriptors this lightningcss has no parser
/// for. It parses all three the spec defines, so this is empty until the spec
/// grows a fourth. Keep this sorted.
pub const KNOWN_UNLISTED_FONT_PALETTE_VALUES_DESCRIPTORS: &[&str] = &[];

/// Real `@view-transition` descriptors this lightningcss has no parser for. It
/// parses both the spec defines, so this is empty until the spec grows a
/// third. Keep this sorted.
pub const KNOWN_UNLISTED_VIEW_TRANSITION_DESCRIPTORS: &[&str] = &[];

/// A rule whose body lightningcss parses into a typed list of its own rather
/// than a declaration block, keeping what it cannot parse in a `Custom`
/// variant. An unknown descriptor name and a bad value for a known one land
/// there alike, so the name decides which of the two a report describes.
struct DescriptorRule {
    /// How a report names the rule.
    at_rule: &'static str,
    /// The descriptors lightningcss has a parser for, so an unparsed value
    /// under one of these names is a typo.
    parsed: &'static [&'static str],
    /// The descriptors it has no parser for, whose values it never examines.
    known_unlisted: &'static [&'static str],
    /// What `known_unlisted` is called, for the report that asks for an
    /// unknown descriptor to be added to it.
    known_unlisted_const: &'static str,
}

const FONT_FACE_RULE: DescriptorRule = DescriptorRule {
    at_rule: "@font-face",
    parsed: &[
        "font-family",
        "font-stretch",
        "font-style",
        "font-weight",
        "src",
        "unicode-range",
    ],
    known_unlisted: KNOWN_UNLISTED_FONT_FACE_DESCRIPTORS,
    known_unlisted_const: "KNOWN_UNLISTED_FONT_FACE_DESCRIPTORS",
};

const FONT_PALETTE_VALUES_RULE: DescriptorRule = DescriptorRule {
    at_rule: "@font-palette-values",
    parsed: &["base-palette", "font-family", "override-colors"],
    known_unlisted: KNOWN_UNLISTED_FONT_PALETTE_VALUES_DESCRIPTORS,
    known_unlisted_const: "KNOWN_UNLISTED_FONT_PALETTE_VALUES_DESCRIPTORS",
};

const VIEW_TRANSITION_RULE: DescriptorRule = DescriptorRule {
    at_rule: "@view-transition",
    parsed: &["navigation", "types"],
    known_unlisted: KNOWN_UNLISTED_VIEW_TRANSITION_DESCRIPTORS,
    known_unlisted_const: "KNOWN_UNLISTED_VIEW_TRANSITION_DESCRIPTORS",
};

/// A descriptor of a [`DescriptorRule`], which prints as `name: value` and
/// holds whatever lightningcss could not parse in its `Custom` variant.
trait Descriptor: ToCss {
    fn custom(&self) -> Option<&CustomProperty<'_>>;
}

impl Descriptor for FontFaceProperty<'_> {
    fn custom(&self) -> Option<&CustomProperty<'_>> {
        match self {
            Self::Custom(custom) => Some(custom),
            _ => None,
        }
    }
}

impl Descriptor for FontPaletteValuesProperty<'_> {
    fn custom(&self) -> Option<&CustomProperty<'_>> {
        match self {
            Self::Custom(custom) => Some(custom),
            _ => None,
        }
    }
}

impl Descriptor for ViewTransitionProperty<'_> {
    fn custom(&self) -> Option<&CustomProperty<'_>> {
        match self {
            Self::Custom(custom) => Some(custom),
            _ => None,
        }
    }
}

/// The value within a descriptor's `name: value` printout, which is all the
/// report quotes. `TokenList`'s own printer is private to lightningcss, so an
/// unparsed value can only be read back off the whole descriptor.
fn descriptor_value<'a>(printed: &'a str, name: &str) -> &'a str {
    printed
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix(':'))
        .map_or(printed, str::trim_start)
}

/// The CSS-wide keywords. Every typed property parser but `all`'s rejects
/// them, leaving a perfectly valid declaration unparsed.
const CSS_WIDE_KEYWORDS: [&str; 5] = ["inherit", "initial", "revert", "revert-layer", "unset"];

/// Whether `tokens` reference a `var()` or an `env()` anywhere within, which
/// lightningcss cannot parse however well formed the value is. A reference
/// nested in a function's arguments or in an `rgb()`/`hsl()` alpha or a
/// `light-dark()` component counts; a `var()`/`env()` fallback needs no walk of
/// its own, being inside a token that already matches.
fn contains_var_or_env(tokens: &TokenList) -> bool {
    tokens.0.iter().any(|token| match token {
        TokenOrValue::Var(_) | TokenOrValue::Env(_) => true,
        TokenOrValue::Function(function) => contains_var_or_env(&function.arguments),
        TokenOrValue::UnresolvedColor(color) => match color {
            UnresolvedColor::RGB { alpha, .. } | UnresolvedColor::HSL { alpha, .. } => {
                contains_var_or_env(alpha)
            }
            UnresolvedColor::LightDark { light, dark } => {
                contains_var_or_env(light) || contains_var_or_env(dark)
            }
        },
        _ => false,
    })
}

/// The inset properties, the only ones an `anchor()` value is valid on. Keep
/// this sorted.
const INSET_PROPERTIES: [&str; 11] = [
    "bottom",
    "inset",
    "inset-block",
    "inset-block-end",
    "inset-block-start",
    "inset-inline",
    "inset-inline-end",
    "inset-inline-start",
    "left",
    "right",
    "top",
];

/// Whether `tokens` are the value of inset property `name` and call `anchor()`
/// anywhere within, which this lightningcss cannot parse however well formed
/// the value is. A call nested in another function's arguments, e.g. a
/// `calc()`, counts.
fn is_inset_with_anchor(name: &str, tokens: &TokenList) -> bool {
    INSET_PROPERTIES.contains(&name) && contains_anchor(tokens)
}

fn contains_anchor(tokens: &TokenList) -> bool {
    tokens.0.iter().any(|token| match token {
        TokenOrValue::Function(function) => {
            function.name.eq_ignore_ascii_case("anchor") || contains_anchor(&function.arguments)
        }
        _ => false,
    })
}

/// The one identifier `tokens` amount to, ignoring surrounding whitespace.
fn lone_ident<'a>(tokens: &'a TokenList) -> Option<&'a str> {
    let mut idents = tokens.0.iter().filter(|token| !token.is_whitespace());

    match (idents.next(), idents.next()) {
        (Some(TokenOrValue::Token(Token::Ident(ident))), None) => Some(ident.as_ref()),
        _ => None,
    }
}

/// Whether `tokens` are a lone CSS-wide keyword, valid on every property.
fn is_css_wide_keyword(tokens: &TokenList) -> bool {
    lone_ident(tokens).is_some_and(|ident| {
        CSS_WIDE_KEYWORDS
            .iter()
            .any(|keyword| ident.eq_ignore_ascii_case(keyword))
    })
}

/// Whether `tokens` are the `none` that the shadow properties' list parsers
/// leave unparsed although it is valid on both.
fn is_shadow_none(name: &str, tokens: &TokenList) -> bool {
    matches!(name, "text-shadow" | "box-shadow")
        && lone_ident(tokens).is_some_and(|ident| ident.eq_ignore_ascii_case("none"))
}

/// The keywords of `image-rendering` (CSS Images 3), of which this
/// lightningcss parses only `auto`. Keep this sorted.
const IMAGE_RENDERING_KEYWORDS: [&str; 5] =
    ["auto", "crisp-edges", "high-quality", "pixelated", "smooth"];

/// Whether `tokens` are one of `image-rendering`'s keywords and nothing else.
fn is_image_rendering_keyword(name: &str, tokens: &TokenList) -> bool {
    name == "image-rendering"
        && lone_ident(tokens).is_some_and(|ident| is_one_of(ident, &IMAGE_RENDERING_KEYWORDS))
}

/// The fill rules a `path()` may open with. Keep this sorted.
const FILL_RULES: [&str; 2] = ["evenodd", "nonzero"];

/// The geometry boxes (CSS Masking 1) a `clip-path` may give beside its
/// shape. Keep this sorted.
const GEOMETRY_BOXES: [&str; 7] = [
    "border-box",
    "content-box",
    "fill-box",
    "margin-box",
    "padding-box",
    "stroke-box",
    "view-box",
];

/// Whether `ident` is one of `keywords`, in any case.
fn is_one_of(ident: &str, keywords: &[&str]) -> bool {
    keywords
        .iter()
        .any(|keyword| ident.eq_ignore_ascii_case(keyword))
}

/// The tokens of `tokens` that are not whitespace. A comment is kept, so it
/// matches no shape.
fn significant<'a, 'i>(tokens: &'a TokenList<'i>) -> Vec<&'a TokenOrValue<'i>> {
    tokens
        .0
        .iter()
        .filter(|token| !token.is_whitespace())
        .collect()
}

/// Whether `tokens` are the value of `clip-path` and are the `path()` this
/// lightningcss has no parser for, whole: one [`is_path`] function, with one
/// geometry box before or after it or with none, and nothing else. The value
/// is matched token by token, so no `url()`, `var()`, other function or
/// further token is anywhere in what this accepts.
fn is_clip_path_path(name: &str, tokens: &TokenList) -> bool {
    let is_box = |ident: &str| is_one_of(ident, &GEOMETRY_BOXES);

    name == "clip-path"
        && match significant(tokens).as_slice() {
            [TokenOrValue::Function(path)] => is_path(path),
            [
                TokenOrValue::Function(path),
                TokenOrValue::Token(Token::Ident(ident)),
            ]
            | [
                TokenOrValue::Token(Token::Ident(ident)),
                TokenOrValue::Function(path),
            ] => is_path(path) && is_box(ident),
            _ => false,
        }
}

/// Whether `function` is a `path()` as CSS Shapes writes it: a string,
/// which is the SVG path data, alone or after a fill rule and a comma. The
/// path data itself is not read.
fn is_path(function: &Function) -> bool {
    function.name.eq_ignore_ascii_case("path")
        && match significant(&function.arguments).as_slice() {
            [TokenOrValue::Token(Token::String(_))] => true,
            [
                TokenOrValue::Token(Token::Ident(rule)),
                TokenOrValue::Token(Token::Comma),
                TokenOrValue::Token(Token::String(_)),
            ] => is_one_of(rule, &FILL_RULES),
            _ => false,
        }
}

/// Where `rule` starts, for the rule kinds that carry a location. The kinds
/// that do not are reported at the last location seen, which for a nested rule
/// is the rule enclosing it.
fn rule_location(rule: &CssRule) -> Option<Location> {
    match rule {
        CssRule::Media(rule) => Some(rule.loc),
        CssRule::Import(rule) => Some(rule.loc),
        CssRule::Style(rule) => Some(rule.loc),
        CssRule::Keyframes(rule) => Some(rule.loc),
        CssRule::FontFace(rule) => Some(rule.loc),
        CssRule::FontPaletteValues(rule) => Some(rule.loc),
        CssRule::FontFeatureValues(rule) => Some(rule.loc),
        CssRule::Page(rule) => Some(rule.loc),
        CssRule::Supports(rule) => Some(rule.loc),
        CssRule::CounterStyle(rule) => Some(rule.loc),
        CssRule::Namespace(rule) => Some(rule.loc),
        CssRule::MozDocument(rule) => Some(rule.loc),
        CssRule::Nesting(rule) => Some(rule.loc),
        CssRule::NestedDeclarations(rule) => Some(rule.loc),
        CssRule::Viewport(rule) => Some(rule.loc),
        CssRule::CustomMedia(rule) => Some(rule.loc),
        CssRule::LayerStatement(rule) => Some(rule.loc),
        CssRule::LayerBlock(rule) => Some(rule.loc),
        CssRule::Property(rule) => Some(rule.loc),
        CssRule::Container(rule) => Some(rule.loc),
        CssRule::Scope(rule) => Some(rule.loc),
        CssRule::StartingStyle(rule) => Some(rule.loc),
        CssRule::ViewTransition(rule) => Some(rule.loc),
        CssRule::PositionTry(rule) => Some(rule.loc),
        CssRule::Unknown(rule) => Some(rule.loc),
        _ => None,
    }
}

/// What the declarations of the rule being visited are. `@counter-style`,
/// `@page` and `@viewport` store descriptors in the same declaration block a
/// style rule stores properties in, so the check has to tell them apart.
#[derive(Clone, Copy)]
enum DeclarationContext {
    /// Ordinary properties, `@position-try`'s declarations included.
    Properties,
    CounterStyle,
    Page,
    /// A deprecated `@viewport`, whose block is not checked at all.
    Viewport,
}

impl DeclarationContext {
    fn of(rule: &CssRule) -> Self {
        match rule {
            CssRule::CounterStyle(_) => Self::CounterStyle,
            CssRule::Page(_) => Self::Page,
            CssRule::Viewport(_) => Self::Viewport,
            _ => Self::Properties,
        }
    }
}

/// Fails on the first declaration [`check_css`] considers a typo. A
/// declaration carries no location of its own, so rules are visited to track
/// the enclosing one's location and the kind of declarations it holds.
struct DeclarationCheck<'a> {
    filename: &'a str,
    loc: Option<Location>,
    context: DeclarationContext,
}

impl DeclarationCheck<'_> {
    fn error(&self, message: String) -> CssSyntaxError {
        let (line, column) = self.loc.map_or((0, 0), |loc| (loc.line + 1, loc.column));

        CssSyntaxError {
            filename: self.filename.to_string(),
            line,
            column,
            message,
        }
    }

    fn check(&self, property: &Property) -> Result<(), CssSyntaxError> {
        match property {
            Property::Unparsed(unparsed) => {
                let name = unparsed.property_id.name();
                if contains_var_or_env(&unparsed.value)
                    || is_css_wide_keyword(&unparsed.value)
                    || is_shadow_none(name, &unparsed.value)
                    || is_image_rendering_keyword(name, &unparsed.value)
                    || is_clip_path_path(name, &unparsed.value)
                    || is_inset_with_anchor(name, &unparsed.value)
                {
                    return Ok(());
                }
                let value = property
                    .value_to_css_string(PrinterOptions::default())
                    .unwrap_or_default();
                Err(self.error(format!("unparseable value for `{name}`: `{value}`")))
            }
            Property::Custom(custom) => {
                let CustomPropertyName::Unknown(ident) = &custom.name else {
                    return Ok(());
                };
                self.check_unknown_name(ident.as_ref())
            }
            _ => Ok(()),
        }
    }

    /// Reports the first descriptor of `rule` that lightningcss kept unparsed
    /// without a reason valid CSS explains. A CSS-wide keyword is no such
    /// reason: `font-weight: inherit` is invalid in a descriptor, unlike in a
    /// declaration.
    fn check_descriptors<D: Descriptor>(
        &self,
        rule: &DescriptorRule,
        descriptors: &[D],
    ) -> Result<(), CssSyntaxError> {
        for descriptor in descriptors {
            let Some(custom) = descriptor.custom() else {
                continue;
            };
            let CustomPropertyName::Unknown(name) = &custom.name else {
                continue;
            };
            let name = name.as_ref();

            if contains_var_or_env(&custom.value) {
                continue;
            }
            if rule.parsed.contains(&name) {
                let printed = descriptor
                    .to_css_string(PrinterOptions::default())
                    .unwrap_or_default();
                let value = descriptor_value(&printed, name);
                return Err(self.error(format!("unparseable value for `{name}`: `{value}`")));
            }
            if rule.known_unlisted.contains(&name) {
                continue;
            }
            return Err(self.error(format!(
                "unknown {} descriptor `{name}` (a real descriptor lightningcss \
                 does not know? add it to {})",
                rule.at_rule, rule.known_unlisted_const
            )));
        }
        Ok(())
    }

    /// Reports a `@font-face` missing either descriptor the spec requires, the
    /// only sign of a `src` the parser dropped, e.g. for an `!important`.
    fn check_font_face(&self, rule: &FontFaceRule) -> Result<(), CssSyntaxError> {
        self.check_descriptors(&FONT_FACE_RULE, &rule.properties)?;

        for (name, present) in [
            (
                "src",
                rule.properties
                    .iter()
                    .any(|property| matches!(property, FontFaceProperty::Source(_))),
            ),
            (
                "font-family",
                rule.properties
                    .iter()
                    .any(|property| matches!(property, FontFaceProperty::FontFamily(_))),
            ),
        ] {
            if !present {
                return Err(self.error(format!("@font-face is missing `{name}`")));
            }
        }
        Ok(())
    }

    /// Whether `name`, which no property parser claimed, is valid where it
    /// appears: a descriptor of the enclosing rule, or a real property
    /// lightningcss does not know.
    fn check_unknown_name(&self, name: &str) -> Result<(), CssSyntaxError> {
        match self.context {
            DeclarationContext::CounterStyle if COUNTER_STYLE_DESCRIPTORS.contains(&name) => Ok(()),
            DeclarationContext::CounterStyle => {
                Err(self.error(format!("unknown @counter-style descriptor `{name}`")))
            }
            DeclarationContext::Page if PAGE_DESCRIPTORS.contains(&name) => Ok(()),
            _ if KNOWN_UNLISTED_PROPERTIES.contains(&name) => Ok(()),
            _ => Err(self.error(format!(
                "unknown property `{name}` (a real property lightningcss \
                 does not know? add it to KNOWN_UNLISTED_PROPERTIES)"
            ))),
        }
    }
}

impl<'i> Visitor<'i> for DeclarationCheck<'_> {
    type Error = CssSyntaxError;

    fn visit_types(&self) -> VisitTypes {
        visit_types!(RULES | PROPERTIES)
    }

    fn visit_rule(&mut self, rule: &mut CssRule<'i>) -> Result<(), Self::Error> {
        if let Some(loc) = rule_location(rule) {
            self.loc = Some(loc);
        }
        match &*rule {
            CssRule::FontFace(font_face) => self.check_font_face(font_face)?,
            CssRule::FontPaletteValues(palette) => {
                self.check_descriptors(&FONT_PALETTE_VALUES_RULE, &palette.properties)?;
            }
            CssRule::ViewTransition(view_transition) => {
                self.check_descriptors(&VIEW_TRANSITION_RULE, &view_transition.properties)?;
            }
            _ => {}
        }
        let enclosing = std::mem::replace(&mut self.context, DeclarationContext::of(rule));
        let result = rule.visit_children(self);
        self.context = enclosing;
        result
    }

    fn visit_declaration_block(
        &mut self,
        block: &mut DeclarationBlock<'i>,
    ) -> Result<(), Self::Error> {
        if matches!(self.context, DeclarationContext::Viewport) {
            return Ok(());
        }
        for property in block
            .declarations
            .iter()
            .chain(block.important_declarations.iter())
        {
            self.check(property)?;
        }
        Ok(())
    }
}

/// Reports the first syntax error in `css`, if any, using the parser asset
/// packs are built with. `filename` only names the CSS in the returned error.
///
/// Unlike a pack build, the check also reports what the parser keeps rather
/// than fails on: the errors it recovers from, e.g. an unknown at-rule, and
/// the declarations it stores verbatim instead of rejecting — a value the
/// property's own parser cannot parse (`width: 10pxx`, `color: redd`,
/// `color: ;`) and an unknown property name (`colr: red`). A declaration
/// carries no location, so it is reported at its enclosing rule's.
///
/// Values referencing `var()`/`env()`, a lone CSS-wide keyword, `none` on
/// `text-shadow`/`box-shadow`, and an inset property's value calling
/// `anchor()` are valid CSS lightningcss nonetheless leaves unparsed, so they
/// are exempt; the real properties it does not know are listed in
/// [`KNOWN_UNLISTED_PROPERTIES`]. Two values its parsers lack are exempt
/// too, each matched whole, token by token, so that a typo in one is still
/// reported: `image-rendering`'s keywords, and a `clip-path` that is one
/// `path()` of a string, after a fill rule or not, with a geometry box
/// beside it or not. The path data in that string is not read.
///
/// The blocks of `@counter-style`, `@page` and `@viewport` hold descriptors
/// rather than properties, and lightningcss parses none of them, so an unknown
/// name there is measured against the enclosing rule's own descriptors instead
/// — a `@page` block holds real properties too, and a deprecated `@viewport`
/// block is not checked at all.
///
/// `@font-face`, `@font-palette-values` and `@view-transition` hold their
/// descriptors in typed lists of their own, which are checked descriptor by
/// descriptor: an unparseable value for one lightningcss parses, and an
/// unknown name unless [`KNOWN_UNLISTED_FONT_FACE_DESCRIPTORS`] and its two
/// counterparts list it — the values of those it never examines. A CSS-wide
/// keyword is invalid in a descriptor, so it is no exemption there. A
/// `@font-face` missing `src` or `font-family` is reported as well, the only
/// sign of a descriptor the parser dropped outright, as it does for an
/// `!important` one and for an unknown name in the two rules whose declaration
/// parser rejects rather than keeps it.
pub fn check_css(css: &str, filename: &str) -> Result<(), CssSyntaxError> {
    let warnings: Warnings = Default::default();

    let mut parsed_css = parse_stylesheet(css, filename, Some(warnings.clone()))
        .map_err(|e| syntax_error(e, filename))?;

    if let Some(warning) = warnings.read().ok().and_then(|w| w.first().cloned()) {
        return Err(syntax_error(warning, filename));
    }

    parsed_css.visit(&mut DeclarationCheck {
        filename,
        loc: None,
        context: DeclarationContext::Properties,
    })
}

/// `css` with every rule in the cascade layer `layer`, printed minified.
///
/// The CSS is parsed as a browser parses it, a rule the parser cannot read
/// dropped and the rest kept, and its top-level rules are rewritten:
/// - The `@layer` statements, `@import`s and `@namespace`s that open it stay
///   first, in their order, since an `@import` or `@namespace` cannot stand
///   in a layer block. A statement's names and an `@import`'s layer gain
///   `layer` as their first part, so `@layer a, b` becomes `@layer
///   layer.a, layer.b` and `@import url(x) layer(a)` becomes
///   `@import url(x) layer(layer.a)`; an `@import` in no layer goes in
///   `layer(layer)`, and its `supports()` and media queries stay as written.
///   An `@import` in an anonymous layer (`@import url(x) layer`) is refused
///   ([`Error::AnonymousLayerImport`]): a layer of no name cannot be nested
///   in an `@import`.
/// - Every other rule goes, in its order, into one `@layer layer { … }`
///   block, so a `@layer` rule among them names a layer inside `layer`.
/// - `@charset` is dropped, as the parser drops it.
///
/// So no rule of the result is in a layer outside `layer`, nor in none.
/// CSS with no rules gives the empty string.
pub fn wrap_in_layer(css: &str, layer: &str) -> Result<String, Error> {
    let mut sheet = StyleSheet::parse(
        css,
        ParserOptions {
            error_recovery: true,
            ..Default::default()
        },
    )
    .map_err(|e| Error::CantParse(e.to_string()))?;
    let rules = std::mem::take(&mut sheet.rules.0);
    if rules.is_empty() {
        return Ok(String::new());
    }
    let in_layer = |name: &mut LayerName| name.0.insert(0, layer.to_owned().into());
    let mut top = Vec::new();
    let mut body = rules.into_iter().peekable();
    while let Some(mut rule) = body.next_if(|rule| {
        matches!(
            rule,
            CssRule::LayerStatement(_) | CssRule::Import(_) | CssRule::Namespace(_)
        )
    }) {
        match &mut rule {
            CssRule::LayerStatement(statement) => statement.names.iter_mut().for_each(in_layer),
            CssRule::Import(import) => match &mut import.layer {
                None => import.layer = Some(Some(LayerName(vec![layer.to_owned().into()].into()))),
                Some(Some(name)) => in_layer(name),
                Some(None) => return Err(Error::AnonymousLayerImport(import.url.to_string())),
            },
            _ => {}
        }
        top.push(rule);
    }
    let body: Vec<_> = body.collect();
    if !body.is_empty() {
        top.push(CssRule::LayerBlock(LayerBlockRule {
            name: Some(LayerName(vec![layer.to_owned().into()].into())),
            rules: CssRuleList(body),
            loc: Location {
                source_index: 0,
                line: 0,
                column: 1,
            },
        }));
    }
    sheet.rules = CssRuleList(top);
    Ok(sheet
        .to_css(PrinterOptions {
            minify: true,
            ..Default::default()
        })
        .map_err(Error::CantSerialize)?
        .code)
}

#[derive(Clone)]
enum ObjUrlHolder {
    Computing,
    Computed(String),
}

#[cfg(target_arch = "wasm32")]
impl From<ObjUrlHolder> for Option<String> {
    fn from(v: ObjUrlHolder) -> Option<String> {
        match v {
            ObjUrlHolder::Computing => None,
            ObjUrlHolder::Computed(s) => Some(s),
        }
    }
}

struct Builder<R> {
    /// The pack's zip, `None` for a bare stylesheet, which has no entries.
    archive: Option<ZipArchive<R>>,
    object_urls: HashMap<String, ObjUrlHolder>,
    visit_pass: Option<VisitPass>,
    /// The bytes of the entries read so far, unpacked.
    unpacked: u64,
    /// The stylesheet entries being compiled, outermost first.
    compiling: Vec<String>,
}

// On the web the asset bytes become a revocable blob Object URL. Off the web
// (e.g. the native render harness) there is no `URL` object, so the bytes are
// embedded directly as a base64-encoded `data:` URI instead.
#[cfg(target_arch = "wasm32")]
fn object_url_for(data: &[u8], mime_type: Option<&str>) -> Result<String, Error> {
    let uint8_array = Uint8Array::new_with_length(data.len() as u32);
    uint8_array.copy_from(data);
    let parts = Array::new();
    parts.push(&uint8_array);
    let properties = BlobPropertyBag::new();
    if let Some(t) = mime_type {
        properties.set_type(t);
    }
    let blob = Blob::new_with_u8_array_sequence_and_options(&parts, &properties)
        .map_err(Error::BlobConstruction)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(Error::ObjectUrlCreation)?;
    Ok(url)
}

#[cfg(not(target_arch = "wasm32"))]
fn object_url_for(data: &[u8], mime_type: Option<&str>) -> Result<String, Error> {
    let mime = mime_type.unwrap_or("");
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(data)))
}

fn type_for(url: &str) -> Option<&'static str> {
    #[cfg(feature = "mime_guess")]
    {
        mime_guess::from_path(url).first_raw()
    }

    #[cfg(not(feature = "mime_guess"))]
    if url.ends_with(".svg") {
        Some("image/svg+xml")
    } else {
        None
    }
}

impl<R: Read + Seek> Builder<R> {
    fn new(archive: Option<ZipArchive<R>>) -> Self {
        Self {
            archive,
            object_urls: Default::default(),
            visit_pass: Default::default(),
            unpacked: 0,
            compiling: Vec::new(),
        }
    }

    /// A builder of the pack in the zip `reader` reads, refused when the zip
    /// is more than [`MAX_PACK_BYTES`].
    fn of_zip(mut reader: R) -> Result<Self, Error> {
        use Error::*;

        let size = reader.seek(SeekFrom::End(0)).map_err(CantRead)?;
        if size > MAX_PACK_BYTES {
            return Err(PackTooLarge {
                size,
                limit: MAX_PACK_BYTES,
            });
        }
        reader.rewind().map_err(CantRead)?;
        Ok(Self::new(Some(
            ZipArchive::new(reader).map_err(CantReadZipFile)?,
        )))
    }

    /// Whether the pack's zip holds an entry named exactly `name`.
    fn has_entry(&self, name: &str) -> bool {
        self.archive
            .as_ref()
            .is_some_and(|archive| archive.index_for_name(name).is_some())
    }

    /// The bytes of entry `name`, unpacked, refused when they are more than
    /// [`MAX_ENTRY_BYTES`] or bring the entries read to more than
    /// [`MAX_UNPACKED_BYTES`]. The size a zip declares for an entry is
    /// checked first, but not trusted: no more than one byte past the limit
    /// is ever read.
    fn entry(&mut self, name: &str) -> Result<Vec<u8>, Error> {
        use Error::*;

        let archive = self
            .archive
            .as_mut()
            .ok_or(CantFind(ZipError::FileNotFound))?;
        let file = archive.by_name(name).map_err(CantFind)?;
        let too_large = || EntryTooLarge {
            name: name.to_string(),
            limit: MAX_ENTRY_BYTES,
        };
        if file.size() > MAX_ENTRY_BYTES {
            return Err(too_large());
        }
        let mut bytes = Vec::new();
        file.take(MAX_ENTRY_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(CantRead)?;
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if size > MAX_ENTRY_BYTES {
            return Err(too_large());
        }
        self.count_unpacked(size)?;
        Ok(bytes)
    }

    /// Counts `size` more bytes against [`MAX_UNPACKED_BYTES`], refused
    /// ([`Error::UnpackedTooLarge`]) when that brings the count past it.
    fn count_unpacked(&mut self, size: u64) -> Result<(), Error> {
        self.unpacked = self.unpacked.saturating_add(size);
        if self.unpacked > MAX_UNPACKED_BYTES {
            return Err(Error::UnpackedTooLarge {
                limit: MAX_UNPACKED_BYTES,
            });
        }
        Ok(())
    }

    /// The picture in entry `name`, which the manifest names as its
    /// `thumbnail`.
    fn thumbnail(&mut self, name: &str) -> Result<Picture, Error> {
        if !self.has_entry(name) {
            return Err(Error::ThumbnailNotFound(name.to_string()));
        }
        Picture::read(name, self.entry(name)?)
    }

    fn data(&mut self, filename: &str) -> Result<Vec<u8>, Error> {
        if is_stylesheet(filename) {
            Ok(self.compiled_entry(filename, false)?.into())
        } else {
            self.entry(filename)
        }
    }

    /// The stylesheet entry `filename` compiled ([`Builder::compile_css`]),
    /// Sass compiled to CSS first, `imported` when an `@import` inlines it.
    /// One the stylesheets being compiled already include is refused
    /// ([`Error::StylesheetCycle`]), and so is one past
    /// [`MAX_STYLESHEET_DEPTH`] ([`Error::StylesheetsTooDeep`]).
    fn compiled_entry(&mut self, filename: &str, imported: bool) -> Result<String, Error> {
        if self.compiling.iter().any(|name| name == filename) {
            let mut cycle = self.compiling.clone();
            cycle.push(filename.to_string());
            return Err(Error::StylesheetCycle(cycle.join(" → ")));
        }
        if self.compiling.len() >= MAX_STYLESHEET_DEPTH {
            return Err(Error::StylesheetsTooDeep {
                limit: MAX_STYLESHEET_DEPTH,
            });
        }
        self.compiling.push(filename.to_string());
        let compiled = self
            .stylesheet_source(filename)
            .and_then(|css_source| self.compile_css(&css_source, filename, imported));
        self.compiling.pop();
        compiled
    }

    /// The CSS of the stylesheet entry `filename`, its Sass compiled when
    /// it is a Sass entry, read as the indented syntax when its name ends
    /// in `.sass` and as SCSS when it ends in `.scss`. That Sass may load
    /// the pack's other Sass and CSS entries and nothing else
    /// ([`sass_import::PackImporter`]). The CSS a Sass compile makes is
    /// counted against [`MAX_UNPACKED_BYTES`] as the entries read are, in
    /// place of the Sass entry's own source, which it holds, since it can
    /// be far more than they are: sasso reads a partial once however often
    /// it is loaded, and a loop makes as much CSS as it repeats. sasso has
    /// no way to stop a compile early, so this refuses such CSS only once
    /// it is made.
    fn stylesheet_source(&mut self, filename: &str) -> Result<String, Error> {
        let bytes = self.entry(filename)?;
        #[cfg(feature = "sasso")]
        let source_size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let is_sass = is_sass(filename);
        #[cfg(not(feature = "sasso"))]
        if is_sass {
            return Err(Error::NeedsSasso(filename.to_string()));
        }
        let css_source = String::from_utf8(bytes).map_err(Error::NotUtf8)?;
        #[cfg(feature = "sasso")]
        let css_source = if is_sass {
            let importer = sass_import::PackImporter::new(self, filename);
            let syntax = if has_suffix(filename, ".sass") {
                sasso::Syntax::Sass
            } else {
                sasso::Syntax::Scss
            };
            let compiled = sasso::compile(
                &css_source,
                &sasso::Options::default()
                    .with_syntax(syntax)
                    .with_importer(&importer),
            );
            if let Some(failure) = importer.into_failure() {
                return Err(failure);
            }
            let compiled = compiled.map_err(Error::CantParseSass)?;
            self.unpacked = self.unpacked.saturating_sub(source_size);
            self.count_unpacked(u64::try_from(compiled.len()).unwrap_or(u64::MAX))?;
            compiled
        } else {
            css_source
        };
        Ok(css_source)
    }

    /// `css_source` with each `url()` that names an entry of the pack
    /// pointing at that entry's object URL, and each `@import` replaced by
    /// the stylesheet it names, inlined ([`Builder::inlined`]), printed
    /// minified. A `url()` that names no entry is refused
    /// ([`Error::UnresolvedUrl`]), but for one of a `data:` URI or of a
    /// `#fragment`, which fetch nothing, and so is an `@import` that names
    /// no stylesheet entry ([`Error::UnresolvedImport`]). A `@namespace`
    /// in a stylesheet that imports, or that is `imported`, is refused
    /// ([`Error::NamespaceWithImport`]). So the result holds no `@import`.
    fn compile_css(
        &mut self,
        css_source: &str,
        filename: &str,
        imported: bool,
    ) -> Result<String, Error> {
        use Error::*;

        let mut parsed_css =
            parse_stylesheet(css_source, filename, None).map_err(|e| CantParse(e.to_string()))?;

        // The parser keeps an `@import` only where one may be, among the
        // `@layer` statements that open the stylesheet, so those are set
        // aside and the rest compiled as it was.
        let mut rules = std::mem::take(&mut parsed_css.rules.0)
            .into_iter()
            .peekable();
        let mut opening = Vec::new();
        while let Some(rule) =
            rules.next_if(|rule| matches!(rule, CssRule::LayerStatement(_) | CssRule::Import(_)))
        {
            opening.push(rule);
        }
        parsed_css.rules.0 = rules.collect();
        let imports = opening
            .iter()
            .any(|rule| matches!(rule, CssRule::Import(_)));
        if (imports || imported)
            && parsed_css
                .rules
                .0
                .iter()
                .any(|rule| matches!(rule, CssRule::Namespace(_)))
        {
            return Err(NamespaceWithImport(filename.to_string()));
        }

        let incoming_visit_pass = self.visit_pass;

        self.visit_pass = Some(VisitPass::Urls);
        parsed_css.visit(self)?;

        self.visit_pass = Some(VisitPass::Rules);
        parsed_css.visit(self)?;

        self.visit_pass = incoming_visit_pass;

        // Printed alone, the stylesheet prints its license comments, which
        // go first, once.
        let rest = std::mem::replace(&mut parsed_css.rules, CssRuleList(Vec::new()));
        let mut css = minified(&parsed_css)?;
        parsed_css.license_comments.clear();
        for rule in opening {
            match rule {
                CssRule::Import(import) => css.push_str(&self.inlined(&import)?),
                statement => {
                    parsed_css.rules = CssRuleList(vec![statement]);
                    css.push_str(&minified(&parsed_css)?);
                }
            }
        }
        parsed_css.rules = rest;
        css.push_str(&minified(&parsed_css)?);
        let made = self.made_urls();
        output_check::reparsed(&css, filename, &made)?;
        output_check::scanned(&css, &made)?;
        Ok(css)
    }

    /// The stylesheet `import` names, compiled with its own imports
    /// inlined, in place of the `@import`, as a browser applies it: within
    /// an `@media` rule of its media queries, an `@supports` rule of its
    /// `supports()` condition and an `@layer` block of its layer, named or
    /// anonymous, each only when it has one. Cascade Layers 5 says an
    /// `@import`'s layer is declared as by an `@layer` rule within those
    /// conditional rules, as here. A stylesheet imported more than once is
    /// inlined once for each `@import`, as a browser applies it once for
    /// each, and read once for each, against [`MAX_UNPACKED_BYTES`].
    fn inlined(&mut self, import: &ImportRule) -> Result<String, Error> {
        let url = import.url.to_string();
        if !is_stylesheet(&url) || !self.has_entry(&url) {
            return Err(Error::UnresolvedImport(url));
        }
        let compiled = self.compiled_entry(&url, true)?;
        let mut css = String::new();
        let mut blocks = 0;
        if !import.media.media_queries.is_empty() {
            css.push_str(&format!("@media {}{{", printed(&import.media)?));
            blocks += 1;
        }
        if let Some(supports) = &import.supports {
            // As lightningcss prints an @import's `supports()`, a
            // declaration in its own parentheses and anything else in
            // added ones.
            let condition = printed(supports)?;
            if matches!(supports, SupportsCondition::Declaration { .. }) {
                css.push_str(&format!("@supports {condition}{{"));
            } else {
                css.push_str(&format!("@supports ({condition}){{"));
            }
            blocks += 1;
        }
        match &import.layer {
            None => {}
            Some(None) => {
                css.push_str("@layer{");
                blocks += 1;
            }
            Some(Some(name)) => {
                css.push_str(&format!("@layer {}{{", printed(name)?));
                blocks += 1;
            }
        }
        css.push_str(&compiled);
        css.push_str(&"}".repeat(blocks));
        Ok(css)
    }

    /// The object URLs this build has made so far.
    fn made_urls(&self) -> output_check::Made {
        let mut made = output_check::Made::default();
        for v in self.object_urls.values() {
            if let ObjUrlHolder::Computed(object_url) = v {
                made.urls.insert(object_url.clone());
            }
        }
        made
    }

    #[cfg(target_arch = "wasm32")]
    fn into_object_urls(self) -> Vec<String> {
        self.object_urls
            .into_values()
            .filter_map(Into::into)
            .collect()
    }

    fn object_url(&mut self, url: &str) -> Result<String, Error> {
        use ObjUrlHolder::*;

        if let Some(v) = self.object_urls.get(url) {
            return match v {
                Computing => Err(Error::LoopDetected(url.to_string())),
                Computed(v) => Ok(v.to_string()),
            };
        }
        self.object_urls.insert(url.to_string(), Computing);
        let object_url = object_url_for(&self.data(url)?, type_for(url))?;
        *(self.object_urls.get_mut(url).unwrap()) = Computed(object_url.clone());
        Ok(object_url)
    }

    /// Whether `url` is an object URL this build made, so is resolved
    /// already.
    fn made(&self, url: &str) -> bool {
        self.object_urls
            .values()
            .any(|v| matches!(v, ObjUrlHolder::Computed(object_url) if object_url == url))
    }

    /// Resolves the URLs of a `@property` rule's initial value, which
    /// lightningcss's visitor does not visit, as the URL pass would.
    fn visit_component<'i>(&mut self, component: &mut ParsedComponent<'i>) -> Result<(), Error> {
        let incoming_visit_pass = self.visit_pass.replace(VisitPass::Urls);
        let result = visit_component(self, component);
        self.visit_pass = incoming_visit_pass;
        result
    }
}

/// Visits the URLs of a `@property` rule's initial value with `visitor`,
/// which lightningcss's visitor does not reach.
fn visit_component<'i, V: Visitor<'i, Error = Error>>(
    visitor: &mut V,
    component: &mut ParsedComponent<'i>,
) -> Result<(), Error> {
    match component {
        ParsedComponent::Url(url) => visitor.visit_url(url),
        ParsedComponent::Image(image) => visitor.visit_image(image),
        ParsedComponent::Repeated { components, .. } => components
            .iter_mut()
            .try_for_each(|component| visit_component(visitor, component)),
        ParsedComponent::TokenList(tokens) => tokens.visit(visitor),
        _ => Ok(()),
    }
}

/// The media types a `data:` URI may carry (`fetches_nothing`): raster
/// images and fonts, none of which can fetch anything or hold a document.
/// An SVG can, as a resource document a `filter` or `mask` names, so
/// `image/svg+xml` is not here; nor are the legacy `application/font-*`
/// and `application/x-font-*` spellings of the font types.
pub const DATA_MEDIA_TYPES: [&str; 9] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/avif",
    "font/woff2",
    "font/woff",
    "font/ttf",
    "font/otf",
];

/// Whether a URL of `url` fetches nothing, so needs no entry: a `#fragment`,
/// which names an element of the document, or a `data:` URI of a media type
/// in [`DATA_MEDIA_TYPES`], whose bytes are in the CSS already, and with no
/// `#`, so no fragment of it is named. Any other `data:` URI is refused, as
/// a URL that names no entry is.
fn fetches_nothing(url: &str) -> bool {
    if url.starts_with('#') {
        return true;
    }
    let Some(rest) = url
        .get(..5)
        .filter(|scheme| scheme.eq_ignore_ascii_case("data:"))
        .and_then(|_| url.get(5..))
    else {
        return false;
    };
    let media_type = rest.split([';', ',']).next().unwrap_or_default().trim();
    !url.contains('#')
        && DATA_MEDIA_TYPES
            .iter()
            .any(|allowed| media_type.eq_ignore_ascii_case(allowed))
}

/// The object URL of the entry `url` names, `unresolved(url)` when it names
/// none.
fn resolved<R: Read + Seek>(
    builder: &mut Builder<R>,
    url: &str,
    unresolved: fn(String) -> Error,
) -> Result<String, Error> {
    builder.object_url(url).map_err(|e| match e {
        Error::CantFind(ZipError::FileNotFound) => unresolved(url.to_string()),
        e => e,
    })
}

/// `sheet` printed minified.
fn minified(sheet: &StyleSheet) -> Result<String, Error> {
    Ok(sheet
        .to_css(PrinterOptions {
            minify: true,
            ..Default::default()
        })
        .map_err(Error::CantSerialize)?
        .code)
}

/// `value` printed minified.
fn printed<T: ToCss>(value: &T) -> Result<String, Error> {
    value
        .to_css_string(PrinterOptions {
            minify: true,
            ..Default::default()
        })
        .map_err(Error::CantSerialize)
}

impl<'i, R: Read + Seek> Visitor<'i> for Builder<R> {
    type Error = Error;

    // The URL pass visits images and functions too, for the URLs lightningcss
    // keeps where `visit_url` cannot reach them (`visit_image`,
    // `visit_function`), and tokens, for the comments among them
    // (`visit_token`).
    fn visit_types(&self) -> VisitTypes {
        match &self.visit_pass {
            None => unreachable!(),
            Some(VisitPass::Urls) => visit_types!(URLS | IMAGES | FUNCTIONS | TOKENS),
            Some(VisitPass::Rules) => visit_types!(RULES),
        }
    }

    fn visit_url(&mut self, url: &mut Url<'i>) -> Result<(), Self::Error> {
        if !fetches_nothing(&url.url) && !self.made(&url.url) {
            url.url = resolved(self, &url.url, Error::UnresolvedUrl)?.into();
        }
        Ok(())
    }

    // A comment in a token list prints as nothing when minified, not even a
    // space, so `ur/**/l("…")`, an ident and a function to lightningcss,
    // would print as one `url("…")`. Such a comment is refused.
    fn visit_token(&mut self, token: &mut TokenOrValue<'i>) -> Result<(), Self::Error> {
        if let TokenOrValue::Token(Token::Comment(comment)) = token {
            return Err(Error::CommentInValue(comment.to_string()));
        }
        token.visit_children(self)
    }

    // lightningcss's visitor does not descend into an `image-set()`'s
    // options, so they are walked here.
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

    // A function lightningcss keeps unparsed, as in a custom property, is
    // a name and its arguments, so the string an `image()` or `image-set()`
    // fetches is no `Url` to it; each such string is resolved here.
    //
    // lightningcss makes a `Url` of a kept function only when its name is
    // `url` in lowercase, but a browser matches a function's name in any
    // case, so a `URL("…")`, a `Url('…')` or a `u\52L("…")` is a function
    // with a string to it, as is a `src("…")` (CSS Values 4). Such a
    // function must hold one string, which is resolved; one that holds
    // anything else is refused.
    //
    // A browser substitutes a `var()`, an `env()`, an `if()`, a custom
    // `--f()` and more before it reads the value around it, so one within
    // an `image()`, `image-set()` or `cross-fade()` could yield a string
    // that is fetched and was never resolved. Since that family grows,
    // what may be within those functions is listed instead
    // ([`unlisted_in_image`]), and anything else is refused.
    fn visit_function(&mut self, function: &mut Function<'i>) -> Result<(), Self::Error> {
        if is_url_function(&function.name) {
            let mut arguments = function
                .arguments
                .0
                .iter_mut()
                .filter(|token| !token.is_whitespace());
            match (arguments.next(), arguments.next()) {
                (Some(TokenOrValue::Token(Token::String(url))), None) => {
                    if !fetches_nothing(url) && !self.made(url) {
                        *url = resolved(self, url, Error::UnresolvedUrl)?.into();
                    }
                }
                _ => {
                    return Err(Error::BadUrlFunction(function.name.to_string()));
                }
            }
            return Ok(());
        }
        if takes_images(&function.name)
            && let Some(found) = unlisted_in_image(&function.arguments, true)
        {
            return Err(Error::UnlistedInImage {
                function: function.name.to_string(),
                found,
            });
        }
        if is_image_function(&function.name) {
            for token in &mut function.arguments.0 {
                if let TokenOrValue::Token(Token::String(url)) = token
                    && !fetches_nothing(url)
                    && !self.made(url)
                {
                    *url = resolved(self, url, Error::UnresolvedUrl)?.into();
                }
            }
        }
        function.visit_children(self)
    }

    // Need visit_rule because a `@property` rule's initial value, which a
    // `var()` can fetch, isn't visited by visit_url. An @import at the top
    // is inlined instead ([`Builder::inlined`]), so never visited; one
    // within a block, which lightningcss keeps as an unknown rule, is
    // refused.
    fn visit_rule(&mut self, rule: &mut CssRule<'i>) -> Result<(), Self::Error> {
        match rule {
            CssRule::Property(property) => {
                if let Some(initial_value) = &mut property.initial_value {
                    self.visit_component(initial_value)?;
                }
            }
            CssRule::Unknown(unknown) if unknown.name.eq_ignore_ascii_case("import") => {
                return Err(Error::MisplacedImport);
            }
            _ => {}
        }
        rule.visit_children(self)
    }
}

/// Whether a function named `name` is a URL, whatever its case: `url()`,
/// as lightningcss leaves it when not in lowercase, or `src()`.
fn is_url_function(name: &str) -> bool {
    name.eq_ignore_ascii_case("url") || name.eq_ignore_ascii_case("src")
}

/// Whether a function named `name` fetches a string argument as a URL:
/// `image()` and `image-set()`, prefixed or not.
fn is_image_function(name: &str) -> bool {
    matches!(
        strip_vendor(&name.to_ascii_lowercase()),
        "image" | "image-set"
    )
}

/// Whether a function named `name` takes images: `image()`, `image-set()`
/// and `cross-fade()`, prefixed or not. A string directly within one may
/// be fetched, so only what [`unlisted_in_image`] lists may be within it.
fn takes_images(name: &str) -> bool {
    is_image_function(name) || strip_vendor(&name.to_ascii_lowercase()) == "cross-fade"
}

/// `name` without a vendor prefix such as `-webkit-`. A dashed name such
/// as `--image-set`, an author's, has no vendor prefix.
fn strip_vendor(name: &str) -> &str {
    if name.starts_with("--") {
        return name;
    }
    name.strip_prefix('-')
        .and_then(|prefixed| prefixed.split_once('-').map(|(_, name)| name))
        .unwrap_or(name)
}

/// What a function within an image function is ([`in_image`]).
#[derive(Clone, Copy, PartialEq)]
enum InImage {
    /// `url()` or `src()`, which must hold one string or URL, checked as
    /// any such function is.
    Url,
    /// An image function or `type()`: a string directly within it is
    /// accepted, an image function's being checked as a URL.
    Strings,
    /// A gradient, `calc()`, `min()`, `max()`, `clamp()` or a color
    /// function: no string may be within it.
    Plain,
    /// Anything else, refused.
    Unlisted,
}

/// What a function named `name`, within an image function, is, its name
/// matched in any case and with a vendor prefix or not.
fn in_image(name: &str) -> InImage {
    if is_url_function(name) {
        return InImage::Url;
    }
    if takes_images(name) {
        return InImage::Strings;
    }
    match strip_vendor(&name.to_ascii_lowercase()) {
        "type" => InImage::Strings,
        "linear-gradient"
        | "radial-gradient"
        | "conic-gradient"
        | "repeating-linear-gradient"
        | "repeating-radial-gradient"
        | "repeating-conic-gradient"
        | "calc"
        | "min"
        | "max"
        | "clamp"
        | "rgb"
        | "rgba"
        | "hsl"
        | "hsla"
        | "hwb"
        | "lab"
        | "lch"
        | "oklab"
        | "oklch"
        | "color"
        | "color-mix"
        | "light-dark" => InImage::Plain,
        _ => InImage::Unlisted,
    }
}

/// The first thing within `tokens`, the arguments of an image function or
/// of a function within one, that may not be there, nested ones included:
/// a string where `strings` is false or within parentheses, a function
/// [`in_image`] does not list, such as a `var()`, an `if()` or an author's
/// `--f()`, a dashed ident, or a token other than an ident, a number, a
/// dimension, a hash, a delim, a comma, whitespace or a parenthesis.
/// Colors, lengths, angles, times, resolutions and URLs are accepted. A
/// browser could substitute what is not listed into a string it fetches,
/// so it is refused, however harmless it may be. A browser reads
/// parentheses as a simple block, not a URL, so a string within them is
/// never resolved and is refused too. A function within parentheses has
/// its arguments checked as its own, from depth 0, so the string in
/// `image-set((image("a.png")) 1x)` passes here: it is image()'s own
/// string, resolved as an image's URL, and `output_check::scanned` checks
/// it again in the compiled CSS.
fn unlisted_in_image(tokens: &TokenList, strings: bool) -> Option<String> {
    let mut depth = 0_usize;
    tokens.0.iter().find_map(|token| match token {
        TokenOrValue::Token(Token::String(string)) => {
            (!strings || depth > 0).then(|| format!("\"{string}\""))
        }
        TokenOrValue::Token(Token::ParenthesisBlock) => {
            depth += 1;
            None
        }
        TokenOrValue::Token(Token::CloseParenthesis) => {
            depth = depth.saturating_sub(1);
            None
        }
        TokenOrValue::Token(Token::Ident(name)) if name.starts_with("--") => Some(name.to_string()),
        TokenOrValue::Token(
            Token::UnquotedUrl(_)
            | Token::Ident(_)
            | Token::Number { .. }
            | Token::Percentage { .. }
            | Token::Dimension { .. }
            | Token::WhiteSpace(_)
            | Token::Comma
            | Token::Delim(_)
            | Token::Hash(_)
            | Token::IDHash(_),
        )
        | TokenOrValue::Color(_)
        | TokenOrValue::Url(_)
        | TokenOrValue::Length(_)
        | TokenOrValue::Angle(_)
        | TokenOrValue::Time(_)
        | TokenOrValue::Resolution(_) => None,
        TokenOrValue::Token(token) => Some(
            token
                .to_css_string(PrinterOptions::default())
                .unwrap_or_else(|_| format!("{token:?}")),
        ),
        TokenOrValue::UnresolvedColor(color) => match color {
            UnresolvedColor::RGB { alpha, .. } | UnresolvedColor::HSL { alpha, .. } => {
                unlisted_in_image(alpha, false)
            }
            UnresolvedColor::LightDark { light, dark } => {
                unlisted_in_image(light, false).or_else(|| unlisted_in_image(dark, false))
            }
        },
        TokenOrValue::Function(function) => match in_image(&function.name) {
            InImage::Url => None,
            InImage::Strings => unlisted_in_image(&function.arguments, true),
            InImage::Plain => unlisted_in_image(&function.arguments, false),
            InImage::Unlisted => Some(format!("{}()", function.name)),
        },
        TokenOrValue::Var(_) => Some("var()".to_string()),
        TokenOrValue::Env(_) => Some("env()".to_string()),
        TokenOrValue::DashedIdent(name) => Some(name.to_string()),
        TokenOrValue::AnimationName(name) => Some(format!("{name:?}")),
    })
}

/// Whether an entry named `name` is a stylesheet, which the compiler
/// compiles: its name ends in `.css`, `.scss` or `.sass`, in any case. Only
/// such an entry may be imported or be the pack's stylesheet.
fn is_stylesheet(name: &str) -> bool {
    is_css(name) || is_sass(name)
}

fn is_css(name: &str) -> bool {
    has_suffix(name, ".css")
}

fn is_sass(name: &str) -> bool {
    has_suffix(name, ".scss") || has_suffix(name, ".sass")
}

/// Whether `name` ends in `suffix`, in any ASCII case.
fn has_suffix(name: &str, suffix: &str) -> bool {
    name.len() >= suffix.len()
        && name
            .get(name.len() - suffix.len()..)
            .is_some_and(|end| end.eq_ignore_ascii_case(suffix))
}

/*
// TODO: get rid of named top levels and require new to pass in a name.
// If I want to bless certain names for Mb2, I should do it outside this crate.
const PRIMARY_TOP_LEVEL: &str = "style.css";
const ALTERNATE_TOP_LEVEL: &str = "main.css";

fn top_level<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    stem: &Option<&str>,
) -> Result<String, Error> {
    let (mut file, name): (ZipFile<R>, Cow<str>) = if let Some(stem) = stem
        && let desired = format!("{stem}.css")
        && let Ok(f) = archive.by_name(&desired)
    {
        (f, desired.into())
    } else if let Ok(f) = archive.by_name(PRIMARY_TOP_LEVEL) {
        (f, PRIMARY_TOP_LEVEL.into())
    } else if let Ok(f) = archive.by_name(ALTERNATE_TOP_LEVEL) {
        (f, ALTERNATE_TOP_LEVEL.into())
    } else {
        return Err(Error::NoTopLevel);
    };

    let mut css = String::new();
    file.read_to_string(&mut css)
        .map_err(|e| Error::CantReadTopLevel(name.into_owned(), e))?;
    Ok(css)
}
*/

pub struct AssetPack {
    data: String,
    /// The pack's `pack.json`, `None` for a pack that has none or was
    /// built by [`AssetPack::new`] or [`AssetPack::from_css`].
    manifest: Option<Manifest>,
    /// The picture the manifest names.
    thumbnail: Option<Picture>,
    // Blob Object URLs must be revoked on drop; the native `data:` URIs are
    // self-contained and need no cleanup, so this field only exists on the web.
    #[cfg(target_arch = "wasm32")]
    object_urls: Vec<String>,
}

impl AssetPack {
    /// The pack in the zip `reader` reads, its stylesheet the entry
    /// `top_level`, compiled.
    ///
    /// The compiler is the security boundary of a pack (C16 of mb2's
    /// `doc/ui-skinning-plan-2233.md`): what it refuses no pack can load.
    /// - A `url()`, in any case, and a `src()` must name an entry of the
    ///   zip, or be a `#fragment` or a `data:` URI of a type in
    ///   [`DATA_MEDIA_TYPES`] with no `#`, which fetch nothing; any other is
    ///   refused, an `http:`, `https:`, `blob:` or root-relative one
    ///   included ([`Error::UnresolvedUrl`]).
    /// - `top_level` and each `@import` must name a stylesheet entry of the
    ///   zip, one whose name ends in `.css`, `.scss` or `.sass` in any case,
    ///   and each is compiled ([`Error::NotAStylesheet`],
    ///   [`Error::UnresolvedImport`]); a `data:` @import is refused too,
    ///   since its CSS would escape the compiler.
    /// - Each `@import` is replaced by the stylesheet it names, compiled and
    ///   inlined within `@media`, `@supports` and `@layer` rules of its
    ///   conditions and layer, once for each `@import` of it. So the
    ///   compiled CSS holds no `@import`: one of an object URL, `blob:` or
    ///   `data:`, loads only where `style-src` lists that scheme. An
    ///   `@import` within a block is refused
    ///   ([`Error::MisplacedImport`]), and so are stylesheets that include
    ///   each other ([`Error::StylesheetCycle`]) or nest more than
    ///   [`MAX_STYLESHEET_DEPTH`] deep ([`Error::StylesheetsTooDeep`]), and
    ///   a `@namespace` in a stylesheet that imports or is imported
    ///   ([`Error::NamespaceWithImport`]).
    /// - A Sass stylesheet's `@use`, `@forward`, `@import` and
    ///   `meta.load-css()` may load the zip's other Sass and CSS entries,
    ///   resolved from the loading stylesheet's directory and then from the
    ///   root of the zip, and nothing outside it; each is read under the
    ///   limits below, and the CSS they make is checked as the rest is.
    /// - Within an `image()`, `image-set()` or `cross-fade()`, prefixed or
    ///   not, only strings, `url()`s, image functions, gradients, `type()`,
    ///   `calc()`, `min()`, `max()`, `clamp()`, colors and plain values are
    ///   accepted ([`Error::UnlistedInImage`]); a browser could substitute
    ///   anything else, a `var()` or an `if()`, into a string it fetches.
    ///   A string within bare parentheses there is refused too, since a
    ///   browser reads them as a simple block and the string is not
    ///   resolved.
    /// - A comment inside a value lightningcss keeps as written is refused
    ///   ([`Error::CommentInValue`]), since the minified output drops it.
    /// - Each stylesheet's compiled CSS is checked twice more, by a re-parse
    ///   and by a scan of its text, and refused if anything in it could
    ///   fetch a URL that is not an object URL of an entry, an allowed
    ///   `data:` URI or a `#fragment`, if an `@import` remains in it, or if
    ///   a function that takes images holds anything not listed there
    ///   ([`Error::UnsafeOutput`]).
    /// - An entry is named exactly, from the root of the zip, whichever
    ///   stylesheet names it: no query, no fragment, no `./` or `../`.
    /// - The zip may be at most [`MAX_PACK_BYTES`] ([`Error::PackTooLarge`]),
    ///   each entry it uses at most [`MAX_ENTRY_BYTES`] unpacked
    ///   ([`Error::EntryTooLarge`]), and those entries at most
    ///   [`MAX_UNPACKED_BYTES`] unpacked all told, a stylesheet counted once
    ///   for each `@import` the compiler inlines and a Sass stylesheet as
    ///   the CSS it compiles to ([`Error::UnpackedTooLarge`]).
    ///   Sass is compiled whole before its CSS is counted, so a short Sass
    ///   loop that makes too much CSS is refused only once it has run.
    pub fn new<R: Read + Seek>(reader: R, top_level: &str) -> Result<Self, Error> {
        if !is_stylesheet(top_level) {
            return Err(Error::NotAStylesheet(top_level.to_string()));
        }
        Self::compiled(Builder::of_zip(reader)?, top_level, None, None)
    }

    /// The pack in the zip `reader` reads, for `host`, compiled as
    /// [`AssetPack::new`] compiles a pack, its stylesheet the `entry` its
    /// [`MANIFEST`] names ([`Manifest::parse`]). A zip with no manifest is a
    /// legacy pack, whose stylesheet is `host`'s default entry. The
    /// manifest is read as an entry the pack uses, under the same limits,
    /// and the pack is refused if [`Manifest::parse`] refuses its manifest.
    /// The `thumbnail` a manifest names is read under those limits too,
    /// counted once more when a stylesheet names the same entry, and the
    /// pack is refused if it names no entry ([`Error::ThumbnailNotFound`])
    /// or one that is not a whole PNG, JPEG or WebP by its bytes
    /// ([`Error::ThumbnailNotAPicture`], [`Error::ThumbnailDamaged`]).
    pub fn open<R: Read + Seek>(reader: R, host: &PackHost) -> Result<Self, Error> {
        let mut builder = Builder::of_zip(reader)?;
        let manifest = if builder.has_entry(MANIFEST) {
            let json = String::from_utf8(builder.entry(MANIFEST)?).map_err(Error::NotUtf8)?;
            Some(Manifest::parse(&json, host)?)
        } else {
            None
        };
        let entry = manifest
            .as_ref()
            .map_or(host.default_entry, Manifest::entry)
            .to_string();
        if !is_stylesheet(&entry) {
            return Err(Error::NotAStylesheet(entry));
        }
        let thumbnail = manifest
            .as_ref()
            .and_then(Manifest::thumbnail)
            .map(|name| builder.thumbnail(name))
            .transpose()?;
        Self::compiled(builder, &entry, manifest, thumbnail)
    }

    /// The pack `builder` reads, its stylesheet `top_level`, compiled.
    fn compiled<R: Read + Seek>(
        mut builder: Builder<R>,
        top_level: &str,
        manifest: Option<Manifest>,
        thumbnail: Option<Picture>,
    ) -> Result<Self, Error> {
        let data = builder
            .data(top_level)?
            .try_into()
            .map_err(Error::NotUtf8)?;
        Ok(Self {
            data,
            manifest,
            thumbnail,
            #[cfg(target_arch = "wasm32")]
            object_urls: builder.into_object_urls(),
        })
    }

    /// A bare stylesheet, `css`, compiled as [`AssetPack::new`] compiles a
    /// pack's, in a pack of no other entries: so a `url()` must be a `data:`
    /// URI of a listed type or a `#fragment`, and no `@import` is accepted.
    /// `css` may be at most [`MAX_ENTRY_BYTES`]. `filename` names it in an
    /// error.
    pub fn from_css(css: &str, filename: &str) -> Result<Self, Error> {
        if u64::try_from(css.len()).unwrap_or(u64::MAX) > MAX_ENTRY_BYTES {
            return Err(Error::EntryTooLarge {
                name: filename.to_string(),
                limit: MAX_ENTRY_BYTES,
            });
        }
        let mut builder = Builder::<io::Empty>::new(None);
        let data = builder.compile_css(css, filename, false)?;
        Ok(Self {
            data,
            manifest: None,
            thumbnail: None,
            #[cfg(target_arch = "wasm32")]
            object_urls: builder.into_object_urls(),
        })
    }

    pub fn data(&self) -> &str {
        &self.data
    }

    /// The pack's manifest, if [`AssetPack::open`] found one.
    pub fn manifest(&self) -> Option<&Manifest> {
        self.manifest.as_ref()
    }

    /// The picture the pack's manifest names as its `thumbnail`, `None` for
    /// a manifest that names none and for a pack without a manifest.
    pub fn thumbnail(&self) -> Option<&Picture> {
        self.thumbnail.as_ref()
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for AssetPack {
    fn drop(&mut self) {
        for url in &self.object_urls {
            let _ = WebSysUrl::revoke_object_url(url);
        }
    }
}

#[cfg(test)]
mod tests {
    use {regex::Regex, std::sync::LazyLock};
    const NODE_BLOB_PATTERN: &str =
        "blob:nodedata:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";

    // In theory wasm-pack test --node
    // or wasm-pack test --headless --firefox
    // work, although wasm-pack test --headless --chrome doesn't,
    // although wasm-pack --chrome does, although it requires manually
    // visiting http://127.0.0.1:8000

    use {super::*, std::io::Cursor, wasm_bindgen_test::*};
    // I don't yet know if we want the following line, seeing how we
    // don't yet have tests.
    // wasm_bindgen_test::wasm_bindgen_test_configure! {run_in_browser}

    #[wasm_bindgen_test]
    fn it_works() {
        // This is fragile and foolhardy, because if the match fails,
        // we won't know why.  Additionally, what I've currently baked
        // into the test data is a single @import, which is inlined, of a
        // sheet with a background, but it makes sense to have a
        // @font-family too and perhaps for us to look at
        // object_urls.len().  OTOH, I wanted at least one successful
        // test just so I wouldn't totally forget about tests, so it
        // serves that purpose.

        static REGEX: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(&format!(
                "^body\\{{background:url\\({}\\)\\}}$",
                NODE_BLOB_PATTERN
            ))
            .unwrap()
        });

        let zip = Cursor::new(include_bytes!("../test-data/alternate.zip"));
        let pack = AssetPack::new(zip, "alternate.css").unwrap();
        assert!(REGEX.is_match(pack.data()));
    }

    // The `.scss` entry path only exists with the `sasso` feature: the compiled
    // top level must have its SASS variable resolved and its nesting flattened.
    // A broken SCSS compile would leave `$brand` unresolved (or error outright),
    // so these assertions fail if `sasso::compile` stops being invoked.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    #[test]
    fn compiles_scss_entry() -> Result<(), Box<dyn std::error::Error>> {
        let zip = Cursor::new(include_bytes!("../test-data/sass.zip"));
        let pack = AssetPack::new(zip, "sass.scss")?;
        let data = pack.data();
        assert!(
            data.contains("#123456"),
            "expected the SASS variable resolved to its value, got: {data}"
        );
        assert!(
            !data.contains("$brand"),
            "expected no unresolved SASS variable, got: {data}"
        );
        assert!(
            data.contains("body a"),
            "expected SASS nesting flattened to a descendant selector, got: {data}"
        );
        Ok(())
    }

    #[test]
    fn accepts_valid_css() -> Result<(), Box<dyn std::error::Error>> {
        check_css(
            "@import \"other.css\";\nbody a { color: #123456; background: url(bg.png); }\n",
            "style.css",
        )?;
        Ok(())
    }

    #[test]
    fn reports_located_syntax_errors() {
        for css in [
            "@media (min-width: ) {}",
            "a:: { color: red }",
            "@import url(x.css) foo bar;",
            "a[ { color: red }",
            "a { color: red !impotant }",
        ] {
            let error = check_css(css, "table.css").unwrap_err();

            assert_eq!("table.css", error.filename, "for {css}");
            assert!(error.line >= 1, "expected a 1-based line, got {error:?}");
            assert!(
                error.column >= 1,
                "expected a 1-based column, got {error:?}"
            );
            assert!(!error.message.is_empty(), "for {css}");
        }
    }

    #[test]
    fn reports_one_based_lines() {
        let error =
            check_css("a { color: red }\n\n@media (min-width: ) {}\n", "table.css").unwrap_err();

        assert_eq!(3, error.line);
        assert_eq!(18, error.column);
    }

    // An unknown at-rule does not stop the parse; the check collects it anyway.
    #[test]
    fn reports_errors_the_parser_recovers_from() {
        let error = check_css("a { color: red }\n@tailwind base;\n", "table.css").unwrap_err();

        assert_eq!("table.css", error.filename);
        assert_eq!(2, error.line);
        assert!(!error.message.is_empty());
    }

    const UNKNOWN_COLR: &str = "unknown property `colr` (a real property \
        lightningcss does not know? add it to KNOWN_UNLISTED_PROPERTIES)";

    // What the declaration check does and does not report, declaration by
    // declaration: `None` expects the CSS to pass, `Some` the exact message.
    // A value lightningcss cannot parse is a typo unless a `var()`/`env()`
    // reference, a CSS-wide keyword, a shadow `none`, an inset property's
    // `anchor()`, or one of the two shapes a picture's value is exempt by
    // (`checks_the_properties_a_picture_is_styled_with`) explains it, and an
    // unknown property name is a typo unless
    // KNOWN_UNLISTED_PROPERTIES lists it — `touch-action` and `anchor-name` are
    // listed, while `text-wrap` is real CSS this lightningcss lacks, and is
    // reported until someone adds it there. An unterminated block is closed at
    // end of input, and a stray `;` is no declaration at all.
    #[test]
    fn reports_declaration_typos() -> Result<(), Box<dyn std::error::Error>> {
        for (css, expected) in [
            ("a { colr: red }", Some(UNKNOWN_COLR.to_string())),
            (
                "a { text-wrap: balance }",
                Some(UNKNOWN_COLR.replace("colr", "text-wrap")),
            ),
            (
                "a { width: 10pxx }",
                Some("unparseable value for `width`: `10pxx`".to_string()),
            ),
            (
                "a { color: redd }",
                Some("unparseable value for `color`: `redd`".to_string()),
            ),
            (
                "a { color: }",
                Some("unparseable value for `color`: ` `".to_string()),
            ),
            (
                "a { margin: 1px 2px 3px 4px 5px }",
                Some("unparseable value for `margin`: `1px 2px 3px 4px 5px`".to_string()),
            ),
            (
                "a { transition: color .2s eas }",
                Some("unparseable value for `transition`: `color .2s eas`".to_string()),
            ),
            (
                "a { display: flexx }",
                Some("unparseable value for `display`: `flexx`".to_string()),
            ),
            ("a { --x: 1px; width: var(--x) }", None),
            ("a { width: calc(100% - var(--x)) }", None),
            ("a { padding-top: env(safe-area-inset-top) }", None),
            ("a { color: rgb(0 0 0 / var(--alpha)) }", None),
            ("a { container-type: inline-size }", None),
            ("a { touch-action: none }", None),
            ("a { anchor-name: --x }", None),
            ("a { top: calc(anchor(--x bottom, 0px) + 10px) }", None),
            (
                "a { width: anchor(--x bottom) }",
                Some("unparseable value for `width`: `anchor(--x bottom)`".to_string()),
            ),
            (
                "@supports (anchor-name: --x) { a { anchor-name: --x } }",
                None,
            ),
            ("@supports not (anchor-name: --x) { a { top: 0 } }", None),
            ("a { color: red; ; }", None),
            ("a { background: url( }", None),
            ("a { color: red", None),
            ("a { text-shadow: none }", None),
            ("a { box-shadow: none }", None),
            ("a { transition: none }", None),
            ("a { color: inherit !important }", None),
        ] {
            match (check_css(css, "table.css"), expected) {
                (Ok(()), None) => {}
                (Err(error), Some(message)) if error.message == message => {}
                (got, expected) => {
                    return Err(format!("{css}: expected {expected:?}, got {got:?}").into());
                }
            }
        }
        Ok(())
    }

    // What the declaration check makes of the properties a pack styling a
    // picture, or the slot that holds it, would plainly use: `None` expects
    // the declaration to pass, `Some` the exact message. A name this
    // lightningcss does not know is refused as unknown unless
    // KNOWN_UNLISTED_PROPERTIES lists it. A name it knows, with a value its
    // parser lacks, is refused as unparseable, which the list cannot change,
    // so the two such values here are exempt by their shape: of
    // `image-rendering`'s keywords it parses only `auto`, and `clip-path`
    // has no `path()`. A `var()`, an `env()` or a lone CSS-wide keyword
    // explains any value, those two properties' included. lightningcss has a
    // parser for `-webkit-mask-composite` that no name reaches, so the name
    // is listed.
    #[test]
    fn checks_the_properties_a_picture_is_styled_with() -> Result<(), Box<dyn std::error::Error>> {
        let unknown = |name: &str| Some(UNKNOWN_COLR.replace("colr", name));
        for (declaration, expected) in [
            ("object-fit: cover", None),
            ("object-fit: scale-down", None),
            ("object-fitt: cover", unknown("object-fitt")),
            ("object-position: right 10px bottom 20%", None),
            ("aspect-ratio: auto 4 / 3", None),
            ("clip-path: circle(50% at center) border-box", None),
            ("clip-path: inset(0 round 8px)", None),
            ("clip-path: polygon(0 0, 100% 0, 50% 100%)", None),
            ("clip-path: url(#c)", None),
            ("clip-path: path('M0 0 L10 10 Z')", None),
            ("clip-path: path(evenodd, 'M0 0 L10 10 Z')", None),
            ("clip-path: path(nonzero,\"M0 0\")", None),
            ("clip-path: path('M0 0') border-box", None),
            ("clip-path: view-box path('M0 0')", None),
            ("clip-path: PATH(EvenOdd, 'M0 0')Fill-Box", None),
            ("clip-path: path('M0 0') !important", None),
            ("-webkit-clip-path: path('M0 0')", None),
            ("clip-path: revert", None),
            ("clip-path: path(var(--d))", None),
            ("clip-path: path(env(d))", None),
            (
                "mask: radial-gradient(circle, black 60%, transparent 61%) center / cover no-repeat",
                None,
            ),
            (
                "mask-image: url(#m), linear-gradient(black, transparent)",
                None,
            ),
            ("mask-mode: alpha", None),
            ("mask-repeat: no-repeat", None),
            ("mask-position: center", None),
            ("mask-clip: border-box", None),
            ("mask-origin: content-box", None),
            ("mask-size: cover", None),
            ("mask-composite: intersect", None),
            ("-webkit-mask-composite: source-over", None),
            ("-webkit-mask-composite: source-over, xor", None),
            (
                "-webkit-mask-compsite: source-over",
                unknown("-webkit-mask-compsite"),
            ),
            ("mask-type: luminance", None),
            (
                "-webkit-mask-image: linear-gradient(black, transparent)",
                None,
            ),
            ("border-radius: 50%", None),
            ("border-radius: 8px / 4px", None),
            ("border-top-left-radius: 50%", None),
            (
                "filter: drop-shadow(0 0 2px black) grayscale(1) url(#f)",
                None,
            ),
            ("image-rendering: auto", None),
            ("image-rendering: pixelated", None),
            ("image-rendering: crisp-edges", None),
            ("image-rendering: smooth", None),
            ("image-rendering: high-quality", None),
            ("image-rendering: PIXELATED", None),
            ("image-rendering: pixelated !important", None),
            ("image-rendering: inherit", None),
            ("image-rendering: var(--r)", None),
            (
                "box-shadow: inset 0 0 0 2px gold, 0 2px 6px rgb(0 0 0 / 50%)",
                None,
            ),
        ] {
            let css = format!("a {{ {declaration} }}");
            match (check_css(&css, "table.css"), expected) {
                (Ok(()), None) => {}
                (Err(error), Some(message)) if error.message == message => {}
                (got, expected) => {
                    return Err(format!("{css}: expected {expected:?}, got {got:?}").into());
                }
            }
        }
        Ok(())
    }

    // What the declaration check makes of the three declarations that cut a
    // text off after a number of lines, and of a near miss of each: `None`
    // expects the declaration to pass, `Some` the exact message. Of the three
    // names lightningcss lacks only `-webkit-line-clamp`, which
    // KNOWN_UNLISTED_PROPERTIES lists.
    #[test]
    fn checks_the_declarations_of_a_line_clamp() -> Result<(), Box<dyn std::error::Error>> {
        let unknown = |name: &str| Some(UNKNOWN_COLR.replace("colr", name));
        for (declaration, expected) in [
            ("display: -webkit-box", None),
            (
                "display: -webkit-boxx",
                Some("unparseable value for `display`: `-webkit-boxx`".to_string()),
            ),
            ("-webkit-box-orient: vertical", None),
            (
                "-webkit-box-orientt: vertical",
                unknown("-webkit-box-orientt"),
            ),
            ("-webkit-line-clamp: 2", None),
            ("-webkit-line-clmap: 2", unknown("-webkit-line-clmap")),
        ] {
            let css = format!("a {{ {declaration} }}");
            match (check_css(&css, "table.css"), expected) {
                (Ok(()), None) => {}
                (Err(error), Some(message)) if error.message == message => {}
                (got, expected) => {
                    return Err(format!("{css}: expected {expected:?}, got {got:?}").into());
                }
            }
        }
        Ok(())
    }

    // What the declaration check refuses of `image-rendering` and of a
    // `clip-path` holding a `path()`, each with its exact message: a value
    // that is nearly one CSS defines, and a name those values are not for.
    #[test]
    fn refuses_what_is_nearly_a_pictures_value() -> Result<(), Box<dyn std::error::Error>> {
        let unknown = |name: &str| UNKNOWN_COLR.replace("colr", name);
        let unparseable =
            |name: &str, value: &str| format!("unparseable value for `{name}`: `{value}`");
        for (declaration, expected) in [
            (
                "image-rendering: pixellated",
                unparseable("image-rendering", "pixellated"),
            ),
            (
                "image-rendering: pixelated url(x)",
                unparseable("image-rendering", "pixelated url(\"x\")"),
            ),
            (
                "image-rendering: pixelated smooth",
                unparseable("image-rendering", "pixelated smooth"),
            ),
            (
                "image-rendering: pixelated, smooth",
                unparseable("image-rendering", "pixelated, smooth"),
            ),
            (
                "image-rendering: 'pixelated'",
                unparseable("image-rendering", "\"pixelated\""),
            ),
            (
                "image-rendering: pixelated()",
                unparseable("image-rendering", "pixelated()"),
            ),
            (
                "image-rendering: optimizeSpeed",
                unparseable("image-rendering", "optimizeSpeed"),
            ),
            (
                "image-rendering: crisp-edges 1",
                unparseable("image-rendering", "crisp-edges 1"),
            ),
            (
                "image-rendering: /* c */ pixelated",
                unparseable("image-rendering", "/* c */ pixelated"),
            ),
            (
                "image-rendering: border-box",
                unparseable("image-rendering", "border-box"),
            ),
            (
                "image-rendering: attr(r)",
                unparseable("image-rendering", "attr(r)"),
            ),
            (
                "-webkit-image-rendering: pixelated",
                unknown("-webkit-image-rendering"),
            ),
            ("width: pixelated", unparseable("width", "pixelated")),
            (
                "width: path('M0 0')",
                unparseable("width", "path(\"M0 0\")"),
            ),
            ("clip-path: path()", unparseable("clip-path", "path()")),
            (
                "clip-path: path(url(x))",
                unparseable("clip-path", "path(url(\"x\"))"),
            ),
            (
                "clip-path: path(url('x'))",
                unparseable("clip-path", "path(url(\"x\"))"),
            ),
            (
                "clip-path: path(evenodd, url(x))",
                unparseable("clip-path", "path(evenodd, url(\"x\"))"),
            ),
            (
                "clip-path: path('M0 0', 'M1 1')",
                unparseable("clip-path", "path(\"M0 0\", \"M1 1\")"),
            ),
            (
                "clip-path: path('M0 0' 'M1 1')",
                unparseable("clip-path", "path(\"M0 0\" \"M1 1\")"),
            ),
            (
                "clip-path: path(evenodd 'M0 0')",
                unparseable("clip-path", "path(evenodd \"M0 0\")"),
            ),
            (
                "clip-path: path(evenod, 'M0 0')",
                unparseable("clip-path", "path(evenod, \"M0 0\")"),
            ),
            (
                "clip-path: path('M0 0', evenodd)",
                unparseable("clip-path", "path(\"M0 0\", evenodd)"),
            ),
            (
                "clip-path: path(evenodd, nonzero, 'M0 0')",
                unparseable("clip-path", "path(evenodd, nonzero, \"M0 0\")"),
            ),
            (
                "clip-path: path(evenodd,, 'M0 0')",
                unparseable("clip-path", "path(evenodd,, \"M0 0\")"),
            ),
            (
                "clip-path: path(M0 0)",
                unparseable("clip-path", "path(M0 0)"),
            ),
            (
                "clip-path: path(attr(d))",
                unparseable("clip-path", "path(attr(d))"),
            ),
            (
                "clip-path: path(calc(1))",
                unparseable("clip-path", "path(calc(1))"),
            ),
            (
                "clip-path: path(('M0 0'))",
                unparseable("clip-path", "path((\"M0 0\"))"),
            ),
            (
                "clip-path: path(/* c */ 'M0 0')",
                unparseable("clip-path", "path(/* c */ \"M0 0\")"),
            ),
            (
                "clip-path: path(evenodd, 'M0 0' border-box)",
                unparseable("clip-path", "path(evenodd, \"M0 0\" border-box)"),
            ),
            (
                "clip-path: path('M0 0') url(#c)",
                unparseable("clip-path", "path(\"M0 0\") url(\"#c\")"),
            ),
            (
                "clip-path: url(#c) path('M0 0')",
                unparseable("clip-path", "url(\"#c\") path(\"M0 0\")"),
            ),
            (
                "clip-path: path('M0 0') border-box content-box",
                unparseable("clip-path", "path(\"M0 0\") border-box content-box"),
            ),
            (
                "clip-path: border-box path('M0 0') border-box",
                unparseable("clip-path", "border-box path(\"M0 0\") border-box"),
            ),
            (
                "clip-path: path('M0 0') border",
                unparseable("clip-path", "path(\"M0 0\") border"),
            ),
            (
                "clip-path: path('M0 0') path('M1 1')",
                unparseable("clip-path", "path(\"M0 0\") path(\"M1 1\")"),
            ),
            (
                "clip-path: path('M0 0'), path('M1 1')",
                unparseable("clip-path", "path(\"M0 0\"), path(\"M1 1\")"),
            ),
            (
                "clip-path: path('M0 0') / border-box",
                unparseable("clip-path", "path(\"M0 0\") / border-box"),
            ),
            (
                "clip-path: path('M0 0') inherit",
                unparseable("clip-path", "path(\"M0 0\") inherit"),
            ),
            (
                "clip-path: path('M0 0') 1px",
                unparseable("clip-path", "path(\"M0 0\") 1px"),
            ),
            (
                "clip-path: pth('M0 0')",
                unparseable("clip-path", "pth(\"M0 0\")"),
            ),
            (
                "clip-path: path('M0 0') /* c */",
                unparseable("clip-path", "path(\"M0 0\") /* c */"),
            ),
            // The `}` is within the parentheses, so the rule never closes.
            (
                "clip-path: path('M0 0'",
                "Unexpected token CloseCurlyBracket".to_string(),
            ),
            // A string ends at a newline, as a bad string.
            (
                "clip-path: path('M0\n0')",
                "Unexpected token BadString(\"M0\")".to_string(),
            ),
        ] {
            let css = format!("a {{ {declaration} }}");
            match check_css(&css, "table.css") {
                Err(error) if error.message == expected => {}
                got => return Err(format!("{css}: expected {expected:?}, got {got:?}").into()),
            }
        }
        Ok(())
    }

    // CSS closes what is open at the end of input, so a `path()` left open
    // there, or its string, is the value it would be if closed, and is
    // checked as that value: the open string takes the rule's `}` with it.
    // Both pass, as `a { color: red` does, and a value that is no `path()`
    // when closed is still refused.
    #[test]
    fn checks_a_path_the_end_of_input_closes() -> Result<(), Box<dyn std::error::Error>> {
        check_css("a { clip-path: path('M0 0'", "table.css")?;
        check_css("a { clip-path: path('M0 0 }", "table.css")?;

        let error = check_css("a { clip-path: path('M0 0', 'M1 1", "table.css").unwrap_err();
        assert_eq!(
            "unparseable value for `clip-path`: `path(\"M0 0\", \"M1 1\")`",
            error.message
        );
        Ok(())
    }

    // A pack may give its picture its own object-fit and object-position:
    // the pack compiles and its CSS passes the declaration check, while a
    // misspelling beside them is still refused.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_pack_may_fit_its_picture() -> Result<(), Box<dyn std::error::Error>> {
        let css = ".avatar img { width: 100%; height: 100%; object-fit: cover; \
                   object-position: 50% 0 }";
        let pack = AssetPack::from_css(css, "table.css")?;
        check_css(pack.data(), "table.css")?;

        let misspelt = AssetPack::from_css(
            &css.replace("object-position", "object-postion"),
            "table.css",
        )?;
        let error = check_css(misspelt.data(), "table.css").unwrap_err();
        assert_eq!(
            UNKNOWN_COLR.replace("colr", "object-postion"),
            error.message
        );
        Ok(())
    }

    // The values the declaration check exempts by shape are ones lightningcss
    // could not parse, which it prints from the tokens it kept: the compiled
    // CSS holds each declaration whole, the only changes being a string in
    // double quotes, no whitespace within a function's parentheses at either
    // end and `!important` closed up, and passes the check again.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_pack_keeps_the_values_exempt_by_shape() -> Result<(), Box<dyn std::error::Error>> {
        for (declaration, compiled) in [
            ("image-rendering: pixelated", "image-rendering:pixelated"),
            (
                "image-rendering: crisp-edges",
                "image-rendering:crisp-edges",
            ),
            ("image-rendering: smooth", "image-rendering:smooth"),
            (
                "image-rendering: high-quality",
                "image-rendering:high-quality",
            ),
            (
                "image-rendering: Pixelated !important",
                "image-rendering:Pixelated!important",
            ),
            (
                "clip-path: path('M0 0 L10 10 Z')",
                "clip-path:path(\"M0 0 L10 10 Z\")",
            ),
            (
                "clip-path: path( evenodd , 'M0 0 L10 10 Z' ) border-box",
                "clip-path:path(evenodd , \"M0 0 L10 10 Z\") border-box",
            ),
            (
                "clip-path: view-box path(nonzero,\"M0 0\")",
                "clip-path:view-box path(nonzero,\"M0 0\")",
            ),
            (
                "clip-path: path('M0 0')fill-box !important",
                "clip-path:path(\"M0 0\")fill-box!important",
            ),
            (
                "clip-path: path('M1 1 \\'a\\' \\\\ \\\"')",
                "clip-path:path(\"M1 1 'a' \\\\ \\\"\")",
            ),
            (
                "-webkit-clip-path: path('M0 0')",
                "-webkit-clip-path:path(\"M0 0\")",
            ),
            (
                "-webkit-mask-composite: source-over, xor",
                "-webkit-mask-composite:source-over, xor",
            ),
        ] {
            let pack = AssetPack::from_css(&format!("a {{ {declaration} }}"), "table.css")?;
            assert_eq!(format!("a{{{compiled}}}"), pack.data(), "{declaration}");
            check_css(pack.data(), "table.css")?;
        }
        Ok(())
    }

    // `!important` declarations are kept in their own list, which the check
    // must visit too.
    #[test]
    fn reports_typos_in_important_declarations() -> Result<(), Box<dyn std::error::Error>> {
        let error = check_css("a { color: red; colr: red !important }", "table.css").unwrap_err();

        assert_eq!(UNKNOWN_COLR, error.message);
        Ok(())
    }

    // A declaration carries no location, so it is reported at its enclosing
    // rule's — the innermost one, not the at-rule wrapping it.
    #[test]
    fn declaration_typos_report_the_enclosing_rule() -> Result<(), Box<dyn std::error::Error>> {
        let error = check_css("a { color: red }\n\nb { width: 10pxx }\n", "table.css").unwrap_err();
        assert_eq!(3, error.line);
        assert_eq!(1, error.column);

        let nested = check_css(
            "@media (min-width: 1px) {\n  a { width: 10pxx }\n}\n",
            "table.css",
        )
        .unwrap_err();
        assert_eq!(2, nested.line);
        assert_eq!("table.css", nested.filename);
        Ok(())
    }

    // `@counter-style`, `@page` and `@viewport` hold descriptors rather than
    // properties, so a name in one of those blocks is measured against that
    // rule's own descriptors — whatever its value, since lightningcss parses
    // none of them. A `@page` block holds real properties too, `@viewport` is
    // deprecated and skipped, and `@position-try` holds nothing but ordinary
    // properties. The context is the innermost rule's, so a block following a
    // descriptor rule is checked as properties again.
    #[test]
    fn checks_descriptor_blocks_against_their_rules() -> Result<(), Box<dyn std::error::Error>> {
        for (css, expected) in [
            (
                "@counter-style c { system: cyclic; symbols: a; suffix: \". \" }",
                None,
            ),
            (
                "@counter-style c { systm: cyclic }",
                Some("unknown @counter-style descriptor `systm`".to_string()),
            ),
            ("@page { margin: 1in; size: a4 }", None),
            (
                "@page { margn: 1in }",
                Some(UNKNOWN_COLR.replace("colr", "margn")),
            ),
            ("@position-try --p { top: 0; position-area: top }", None),
            (
                "@position-try --p { widthh: 0 }",
                Some(UNKNOWN_COLR.replace("colr", "widthh")),
            ),
            ("@viewport { width: device-width }", None),
            (
                "@media print { @counter-style c { system: cyclic } a { colr: red } }",
                Some(UNKNOWN_COLR.to_string()),
            ),
        ] {
            match (check_css(css, "table.css"), expected) {
                (Ok(()), None) => {}
                (Err(error), Some(message)) if error.message == message => {}
                (got, expected) => {
                    return Err(format!("{css}: expected {expected:?}, got {got:?}").into());
                }
            }
        }
        Ok(())
    }

    // A `@page` margin box is a rule lightningcss does not expose as a
    // `CssRule`, so its typo is reported at the `@page` enclosing it, while
    // `@layer` and `@position-try` carry a location like any other rule.
    #[test]
    fn descriptor_rules_are_located() -> Result<(), Box<dyn std::error::Error>> {
        let margin_box = check_css(
            "a { color: red }\n@page {\n  margin: 1in;\n  @top-center { contnt: \"x\" }\n}\n",
            "table.css",
        )
        .unwrap_err();
        assert_eq!(2, margin_box.line);
        assert_eq!(UNKNOWN_COLR.replace("colr", "contnt"), margin_box.message);

        let position_try = check_css("@position-try --p { widthh: 0 }", "table.css").unwrap_err();
        assert_eq!(1, position_try.line);
        assert_eq!(1, position_try.column);

        let layered = check_css("@layer a, b;\nb { width: 10pxx }", "table.css").unwrap_err();
        assert_eq!(2, layered.line);
        Ok(())
    }

    const UNKNOWN_FONT_FAMLY: &str = "unknown @font-face descriptor `font-famly` \
        (a real descriptor lightningcss does not know? add it to \
        KNOWN_UNLISTED_FONT_FACE_DESCRIPTORS)";

    // `@font-face`, `@font-palette-values` and `@view-transition` each hold
    // their descriptors in a typed list of their own, whose `Custom` variant
    // keeps an unknown name and an unparseable value alike, so the name tells
    // the two apart. A CSS-wide keyword is invalid in a descriptor, and so is
    // reported rather than exempt; a `var()` reference is exempt as
    // everywhere else. What lightningcss drops outright cannot be reported:
    // a descriptor made `!important`, a typo'd name in the two rules whose
    // parser rejects the declaration instead of keeping it, and a bad value
    // for a descriptor it has no parser for (`font-display: swapp`). A
    // `@font-face` missing either descriptor the spec requires is reported,
    // which is the only sign of an `!important` `src` — and of a `var()` one,
    // which browsers do not substitute either.
    #[test]
    fn reports_descriptor_typos() -> Result<(), Box<dyn std::error::Error>> {
        for (css, expected) in [
            (
                "@font-face { font-famly: x; src: url(x.woff2) }",
                Some(UNKNOWN_FONT_FAMLY.to_string()),
            ),
            (
                "@font-face { font-family: X; src: url(a.woff2); font-weight: bolder-ish }",
                Some("unparseable value for `font-weight`: `bolder-ish`".to_string()),
            ),
            (
                "@font-face { font-family: X; src: url(a.woff2); font-weight: inherit }",
                Some("unparseable value for `font-weight`: `inherit`".to_string()),
            ),
            (
                "@font-face { font-family: X; src: url(a.woff2); font-weight: }",
                Some("unparseable value for `font-weight`: ``".to_string()),
            ),
            (
                "@font-face { font-family: X; src: url(a.woff2); font-weight: var(--w) }",
                None,
            ),
            (
                "@font-face { font-family: X; src: url(a.woff2); --custom: x }",
                None,
            ),
            (
                "@font-face { font-family: X; src: url(a.woff2); font-style: italic; \
                 font-stretch: 50% 200%; unicode-range: U+0-7F }",
                None,
            ),
            (
                "@font-face { font-family: X; src: url(a.woff2); font-display: swapp }",
                None,
            ),
            (
                "@font-face { font-family: X; src: url(a.woff2); font-display: swap !important }",
                None,
            ),
            ("@font-face { font-family: X; src: url( }", None),
            (
                "@font-face { }",
                Some("@font-face is missing `src`".to_string()),
            ),
            (
                "@font-face { font-family: X }",
                Some("@font-face is missing `src`".to_string()),
            ),
            (
                "@font-face { font-family: X; src: var(--s) }",
                Some("@font-face is missing `src`".to_string()),
            ),
            (
                "@font-face { src: url(a.woff2) }",
                Some("@font-face is missing `font-family`".to_string()),
            ),
            (
                "@font-palette-values --p { base-palette: 1; font-family: X; \
                 override-colors: 0 red }",
                None,
            ),
            (
                "@font-palette-values --p { base-palette: dork }",
                Some("unparseable value for `base-palette`: `dork`".to_string()),
            ),
            ("@font-palette-values --p { base-palett: 1 }", None),
            ("@view-transition { navigation: auto; types: slide }", None),
            (
                "@view-transition { navigation: autoo }",
                Some("unparseable value for `navigation`: `autoo`".to_string()),
            ),
            ("@view-transition { navigaton: auto }", None),
        ] {
            match (check_css(css, "table.css"), expected) {
                (Ok(()), None) => {}
                (Err(error), Some(message)) if error.message == message => {}
                (got, expected) => {
                    return Err(format!("{css}: expected {expected:?}, got {got:?}").into());
                }
            }
        }
        Ok(())
    }

    // A descriptor is reported at its own rule, which the visitor reaches
    // however deeply the rule is nested.
    #[test]
    fn descriptor_typos_report_their_rule() -> Result<(), Box<dyn std::error::Error>> {
        let nested = check_css(
            "a { color: red }\n@media print {\n  @font-face { font-famly: x }\n}\n",
            "table.css",
        )
        .unwrap_err();
        assert_eq!(3, nested.line);
        assert_eq!(3, nested.column);
        assert_eq!(UNKNOWN_FONT_FAMLY, nested.message);

        let layered = check_css(
            "@layer base { @supports (display: grid) { @font-face { font-famly: x } } }",
            "table.css",
        )
        .unwrap_err();
        assert_eq!(1, layered.line);
        assert_eq!(43, layered.column);
        Ok(())
    }

    // Every descriptor lightningcss parses must be checked, and every
    // descriptor it does not must be waved through: a lightningcss upgrade
    // that starts parsing an allowlisted descriptor would otherwise leave the
    // check reporting valid CSS, or accepting a typo, without a word.
    #[test]
    fn checks_the_descriptors_it_lists() -> Result<(), Box<dyn std::error::Error>> {
        // A rule, how a snippet of it opens, a value none of its parsers
        // accept for each descriptor it parses, and a plausible value for
        // each descriptor it does not.
        struct Case {
            rule: &'static DescriptorRule,
            opening: &'static str,
            unparseable: &'static [(&'static str, &'static str)],
            plausible: &'static [(&'static str, &'static str)],
        }

        let cases = [
            Case {
                rule: &FONT_FACE_RULE,
                opening: "@font-face { font-family: X; src: url(a.woff2); ",
                unparseable: &[
                    ("font-family", "1px"),
                    ("font-stretch", "wideish"),
                    ("font-style", "obliqueish"),
                    ("font-weight", "bolder-ish"),
                    ("src", "nowhere"),
                    ("unicode-range", "bogus"),
                ],
                plausible: &[
                    ("ascent-override", "90%"),
                    ("descent-override", "10%"),
                    ("font-display", "swap"),
                    ("font-feature-settings", "\"liga\" 1"),
                    ("font-language-override", "\"ENG\""),
                    ("font-named-instance", "\"Bold\""),
                    ("font-variant", "small-caps"),
                    ("font-variation-settings", "\"wght\" 700"),
                    ("line-gap-override", "0%"),
                    ("size-adjust", "100%"),
                ],
            },
            Case {
                rule: &FONT_PALETTE_VALUES_RULE,
                opening: "@font-palette-values --p { ",
                unparseable: &[
                    ("base-palette", "dork"),
                    ("font-family", "1px"),
                    ("override-colors", "bogus"),
                ],
                plausible: &[],
            },
            Case {
                rule: &VIEW_TRANSITION_RULE,
                opening: "@view-transition { ",
                unparseable: &[("navigation", "autoo"), ("types", "a none")],
                plausible: &[],
            },
        ];

        for Case {
            rule,
            opening,
            unparseable,
            plausible,
        } in cases
        {
            let value = |values: &[(&str, &str)], name: &str| {
                values
                    .iter()
                    .find_map(|(descriptor, value)| {
                        (*descriptor == name).then(|| value.to_string())
                    })
                    .ok_or(format!("{} `{name}` has no value to check", rule.at_rule))
            };

            for name in rule.parsed {
                let css = format!("{opening}{name}: {} }}", value(unparseable, name)?);
                let error = check_css(&css, "table.css")
                    .err()
                    .ok_or(format!("{css}: expected an unparseable value"))?;
                assert_eq!(
                    format!(
                        "unparseable value for `{name}`: `{}`",
                        value(unparseable, name)?
                    ),
                    error.message
                );
            }

            for name in rule.known_unlisted {
                let css = format!("{opening}{name}: {} }}", value(plausible, name)?);
                check_css(&css, "table.css")?;
            }
        }
        Ok(())
    }

    #[test]
    fn exemptions_recognize_their_token_shapes() -> Result<(), Box<dyn std::error::Error>> {
        use lightningcss::traits::ParseWithOptions;

        fn tokens(value: &'static str) -> Result<TokenList<'static>, String> {
            TokenList::parse_string_with_options(value, ParserOptions::default())
                .map_err(|e| format!("can't parse {value}: {e:?}"))
        }

        assert!(contains_var_or_env(&tokens("var(--x)")?));
        assert!(contains_var_or_env(&tokens("env(safe-area-inset-top)")?));
        assert!(contains_var_or_env(&tokens("foo(1px, var(--x))")?));
        assert!(contains_var_or_env(&tokens("var(--x, var(--y))")?));
        assert!(contains_var_or_env(&tokens("rgb(0 0 0 / var(--alpha))")?));
        assert!(contains_var_or_env(&tokens("light-dark(var(--l), black)")?));
        assert!(!contains_var_or_env(&tokens("1px solid red")?));

        assert!(is_css_wide_keyword(&tokens("inherit")?));
        assert!(is_css_wide_keyword(&tokens(" revert-layer ")?));
        assert!(is_css_wide_keyword(&tokens("INITIAL")?));
        assert!(!is_css_wide_keyword(&tokens("inherit red")?));
        assert!(!is_css_wide_keyword(&tokens("inherited")?));

        assert!(is_shadow_none("box-shadow", &tokens("none")?));
        assert!(is_shadow_none("text-shadow", &tokens("none")?));
        assert!(!is_shadow_none("color", &tokens("none")?));
        assert!(!is_shadow_none("box-shadow", &tokens("none none")?));

        assert!(is_inset_with_anchor("top", &tokens("anchor(--x bottom)")?));
        assert!(is_inset_with_anchor(
            "top",
            &tokens("calc(anchor(--x bottom, 0px) + 1px)")?
        ));
        assert!(!is_inset_with_anchor(
            "width",
            &tokens("anchor(--x bottom)")?
        ));
        assert!(!is_inset_with_anchor("top", &tokens("calc(1px + 2px)")?));

        for keyword in IMAGE_RENDERING_KEYWORDS {
            assert!(is_image_rendering_keyword(
                "image-rendering",
                &tokens(keyword)?
            ));
        }
        assert!(is_image_rendering_keyword(
            "image-rendering",
            &tokens(" Crisp-Edges ")?
        ));
        assert!(!is_image_rendering_keyword("width", &tokens("pixelated")?));
        for value in [
            "pixellated",
            "pixelated smooth",
            "pixelated url(x)",
            "pixelated var(--x)",
            "\"pixelated\"",
            "pixelated()",
            "/**/pixelated",
            "inherit",
            "",
        ] {
            assert!(
                !is_image_rendering_keyword("image-rendering", &tokens(value)?),
                "{value}"
            );
        }

        for value in [
            "path('M0 0')",
            "path( \"M0 0\" )",
            "path(evenodd, 'M0 0')",
            "path(NonZero,'M0 0')",
            "path('M0 0') border-box",
            "path('M0 0')stroke-box",
            "Margin-Box PATH('M0 0')",
            "path('')",
        ] {
            assert!(is_clip_path_path("clip-path", &tokens(value)?), "{value}");
        }
        for geometry_box in GEOMETRY_BOXES {
            let value = format!("path('M0 0') {geometry_box}");
            let list = TokenList::parse_string_with_options(&value, ParserOptions::default())
                .map_err(|e| format!("can't parse {value}: {e:?}"))?;
            assert!(is_clip_path_path("clip-path", &list), "{value}");
        }
        assert!(!is_clip_path_path("width", &tokens("path('M0 0')")?));
        assert!(!is_clip_path_path("mask-clip", &tokens("path('M0 0')")?));
        for value in [
            "",
            "border-box",
            "path()",
            "path(evenodd)",
            "path(evenodd,)",
            "path(, 'M0 0')",
            "path(evenodd 'M0 0')",
            "path(inherit, 'M0 0')",
            "path('M0 0',)",
            "path('M0 0' 'M1 1')",
            "path(url(x))",
            "path(url('x'))",
            "path(URL('x'))",
            "path(src('x'))",
            "path(evenodd, url(x))",
            "path(var(--d))",
            "path(evenodd, var(--d))",
            "path(var(--rule), 'M0 0')",
            "path(env(d))",
            "path(attr(d))",
            "path(image-set('x' 1x))",
            "path(--d)",
            "path(('M0 0'))",
            "path(['M0 0'])",
            "path({'M0 0'})",
            "path(/**/'M0 0')",
            "path('M0 0')/**/",
            "path('M0 0') var(--box)",
            "path('M0 0') url(#c)",
            "path('M0 0') url('x')",
            "path('M0 0') image-set('x' 1x)",
            "path('M0 0') border-box border-box",
            "border-box path('M0 0') border-box",
            "path('M0 0') 'x'",
            "path('M0 0'), path('M1 1')",
            "path('M0 0') path('M1 1')",
            "path('M0 0') none",
            "path('M0 0') inherit",
            "path('M0 0') !important",
            "path('M0 0');",
            "circle(50%) path('M0 0')",
            "paths('M0 0')",
            "-webkit-path('M0 0')",
            "'M0 0'",
            "path 'M0 0'",
        ] {
            assert!(!is_clip_path_path("clip-path", &tokens(value)?), "{value}");
        }
        Ok(())
    }

    // The gate for the declaration check: every stylesheet this tree ships
    // must pass it, or `render` and `live` reject CSS that is perfectly good.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    #[test]
    fn accepts_the_stylesheets_of_the_tree_it_is_vendored_in()
    -> Result<(), Box<dyn std::error::Error>> {
        let web = concat!(env!("CARGO_MANIFEST_DIR"), "/../front-ends/web");

        for name in ["mb2.scss", "table.scss"] {
            let path = format!("{web}/{name}");
            let source = std::fs::read_to_string(&path)?;
            let importer = sasso::FsImporter::new(Vec::new());
            let options = sasso::Options::default()
                .with_syntax(sasso::Syntax::Scss)
                .with_importer(&importer)
                .with_url(&path);
            let compiled = sasso::compile(&source, &options)
                .map_err(|e| format!("can't compile {path}: {e:?}"))?;
            check_css(&compiled, &format!("{name} (compiled)"))?;
        }

        for name in ["static/mb2-static.css", "static/spinner.css"] {
            check_css(&std::fs::read_to_string(format!("{web}/{name}"))?, name)?;
        }
        Ok(())
    }

    /// A pack this crate's callers ship or test with.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    struct VendoredPack {
        /// Where it is, for an error.
        name: String,
        zip: Vec<u8>,
        /// Its stylesheet entry.
        entry: &'static str,
    }

    /// The packs this crate's callers ship or test with: mb2's built-in
    /// WYWAE pack, ui_capture's mini pack and the six skins of the Tauri
    /// demo.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    fn packs_of_the_tree_it_is_vendored_in() -> Result<Vec<VendoredPack>, Box<dyn std::error::Error>>
    {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
        let wywae = format!("{root}/fixtures/packs/wywae");
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&wywae)? {
            let path = entry?.path();
            let name = path.file_name().and_then(|n| n.to_str()).ok_or("a name")?;
            entries.push((name.to_string(), std::fs::read(&path)?));
        }
        let entries: Vec<(&str, &[u8])> = entries
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        let mut packs = vec![VendoredPack {
            name: wywae,
            zip: zip_of(&entries)?.into_inner(),
            entry: "table.scss",
        }];

        let mini = format!("{root}/ui_capture/test-data/mini-pack.zip");
        packs.push(VendoredPack {
            zip: std::fs::read(&mini)?,
            name: mini,
            entry: "table.scss",
        });

        let skins = concat!(env!("CARGO_MANIFEST_DIR"), "/skinnable-tauri-demo/skins");
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(skins)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "zip") {
                paths.push(path);
            }
        }
        assert_eq!(paths.len(), 6);
        for path in paths {
            packs.push(VendoredPack {
                name: path.display().to_string(),
                zip: std::fs::read(&path)?,
                entry: "styles.css",
            });
        }
        Ok(packs)
    }

    // The packs this crate's callers ship or test with compile under every
    // check, the checks on the compiled CSS included, which must not refuse
    // the compiler's own output.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    #[test]
    fn compiles_the_packs_of_the_tree_it_is_vendored_in() -> Result<(), Box<dyn std::error::Error>>
    {
        for VendoredPack { name, zip, entry } in packs_of_the_tree_it_is_vendored_in()? {
            AssetPack::new(Cursor::new(zip), entry).map_err(|e| format!("{name}: {e}"))?;
        }
        Ok(())
    }

    // None of those packs has a manifest, so `open` takes each as a legacy
    // pack whose stylesheet is the host's default entry, and compiles it to
    // exactly the CSS `new` does.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    #[test]
    fn opens_the_packs_of_the_tree_it_is_vendored_in_as_legacy_packs()
    -> Result<(), Box<dyn std::error::Error>> {
        for VendoredPack { name, zip, entry } in packs_of_the_tree_it_is_vendored_in()? {
            let host = PackHost {
                default_entry: entry,
                views: &[],
            };
            let opened = AssetPack::open(Cursor::new(zip.clone()), &host)
                .map_err(|e| format!("{name}: {e}"))?;
            let built = AssetPack::new(Cursor::new(zip), entry)?;
            assert!(opened.manifest().is_none(), "{name}");
            assert_eq!(opened.data(), built.data(), "{name}");
        }
        Ok(())
    }

    /// mb2's host: its default entry and two of its views, though with a
    /// `.css` entry, so these tests need no `sasso`.
    #[cfg(not(target_arch = "wasm32"))]
    const HOST: PackHost = PackHost {
        default_entry: "table.css",
        views: &["graphical", "experimental"],
    };

    /// A manifest naming `entry`, built on `none`.
    #[cfg(not(target_arch = "wasm32"))]
    fn manifest_naming(entry: &str) -> String {
        format!(r#"{{"name": "P", "contract": 1, "entry": "{entry}", "builds_on": "none"}}"#)
    }

    // A manifest names the stylesheet compiled, and the pack keeps it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn open_compiles_the_entry_the_manifest_names() -> Result<(), Box<dyn std::error::Error>> {
        let manifest = manifest_naming("felt.css");
        let pack = AssetPack::open(
            zip_of(&[
                ("pack.json", manifest.as_bytes()),
                ("felt.css", b"a{color:red}"),
                ("table.css", b"a{color:#00f}"),
            ])?,
            &HOST,
        )?;
        assert_eq!(pack.data(), "a{color:red}");
        let manifest = pack.manifest().ok_or("a manifest")?;
        assert_eq!(manifest.name(), "P");
        assert_eq!(manifest.entry(), "felt.css");
        assert_eq!(manifest.builds_on(), &BuildsOn::NoView);
        Ok(())
    }

    // A manifest that names no entry takes the host's default entry.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn open_defaults_the_manifest_entry() -> Result<(), Box<dyn std::error::Error>> {
        let manifest = r#"{"name": "P", "contract": 1, "builds_on": "graphical"}"#;
        let pack = AssetPack::open(
            zip_of(&[
                ("pack.json", manifest.as_bytes()),
                ("table.css", b"a{color:#00f}"),
            ])?,
            &HOST,
        )?;
        assert_eq!(pack.data(), "a{color:#00f}");
        assert_eq!(
            pack.manifest().map(Manifest::builds_on),
            Some(&BuildsOn::View("graphical".to_string()))
        );
        Ok(())
    }

    // A zip with no `pack.json`, spelled exactly, is a legacy pack: its
    // stylesheet is the host's default entry and it has no manifest.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn open_takes_a_zip_without_a_manifest_as_legacy() -> Result<(), Box<dyn std::error::Error>> {
        for entries in [
            vec![("table.css", b"a{color:#00f}".as_slice())],
            vec![
                ("Pack.json", b"not json".as_slice()),
                ("table.css", b"a{color:#00f}".as_slice()),
            ],
        ] {
            let pack = AssetPack::open(zip_of(&entries)?, &HOST)?;
            assert_eq!(pack.data(), "a{color:#00f}");
            assert!(pack.manifest().is_none());
        }
        Ok(())
    }

    // `new` names its stylesheet itself, and reads no manifest.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn new_ignores_a_manifest() -> Result<(), Box<dyn std::error::Error>> {
        let manifest = manifest_naming("felt.css");
        let pack = AssetPack::new(
            zip_of(&[
                ("pack.json", manifest.as_bytes()),
                ("felt.css", b"a{color:red}"),
                ("table.css", b"a{color:#00f}"),
            ])?,
            "table.css",
        )?;
        assert_eq!(pack.data(), "a{color:#00f}");
        assert!(pack.manifest().is_none());
        Ok(())
    }

    // The entry a manifest names must be a stylesheet the zip holds, and a
    // manifest that is refused, not UTF-8 or too large refuses the pack.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn open_refuses_a_bad_manifest() -> Result<(), Box<dyn std::error::Error>> {
        let open =
            |manifest: &[u8]| -> Result<Result<AssetPack, Error>, Box<dyn std::error::Error>> {
                Ok(AssetPack::open(
                    zip_of(&[
                        ("pack.json", manifest),
                        ("felt.txt", b"a{color:red}"),
                        ("table.css", b"a{color:#00f}"),
                    ])?,
                    &HOST,
                ))
            };
        assert!(matches!(
            open(manifest_naming("felt.txt").as_bytes())?,
            Err(Error::NotAStylesheet(entry)) if entry == "felt.txt"
        ));
        assert!(matches!(
            open(manifest_naming("pack.json").as_bytes())?,
            Err(Error::NotAStylesheet(entry)) if entry == "pack.json"
        ));
        assert!(matches!(
            open(manifest_naming("absent.css").as_bytes())?,
            Err(Error::CantFind(_))
        ));
        assert!(matches!(
            open(br#"{"name": "P", "contract": 1, "builds_on": "text"}"#)?,
            Err(Error::UnknownView { view, .. }) if view == "text"
        ));
        assert!(matches!(
            open(br#"{"name": "P", "contract": [1], "builds_on": "none"}"#)?,
            Err(Error::ManifestField { field, .. }) if field == "contract"
        ));
        assert!(matches!(open(b"\xff{}")?, Err(Error::NotUtf8(_))));
        let huge = vec![b' '; usize::try_from(MAX_ENTRY_BYTES)? + 1];
        assert!(matches!(
            open(&huge)?,
            Err(Error::EntryTooLarge { name, .. }) if name == "pack.json"
        ));
        Ok(())
    }

    /// The pack of `entries` beside a `table.css` that names `named.png` and
    /// a manifest whose `thumbnail` is `thumbnail`.
    #[cfg(not(target_arch = "wasm32"))]
    fn pack_pictured(
        thumbnail: &str,
        entries: &[(&str, &[u8])],
    ) -> Result<Result<AssetPack, Error>, Box<dyn std::error::Error>> {
        let manifest = format!(
            r#"{{"name": "P", "contract": 1, "builds_on": "none", "thumbnail": "{thumbnail}"}}"#
        );
        let mut all = vec![
            ("pack.json", manifest.as_bytes()),
            ("table.css", b"a{background:url(named.png)}"),
            ("named.png", PNG),
        ];
        all.extend(entries);
        Ok(AssetPack::open(zip_of(&all)?, &HOST))
    }

    /// A PNG of 32 by 18 pixels.
    #[cfg(not(target_arch = "wasm32"))]
    const PNG: &[u8] = include_bytes!("../test-data/picture/truecolor.png");

    // The picture a manifest names is the pack's, whether or not its
    // stylesheet names it too, and by its bytes, not its name.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn open_reads_the_thumbnail_the_manifest_names() -> Result<(), Box<dyn std::error::Error>> {
        let webp: &[u8] = include_bytes!("../test-data/picture/lossy.webp");
        for (name, media_type, bytes) in [
            ("art/unnamed.webp", "image/webp", webp),
            ("webp.png", "image/webp", webp),
            ("named.png", "image/png", PNG),
        ] {
            let entries = [("art/unnamed.webp", webp), ("webp.png", webp)];
            let pack = pack_pictured(name, &entries)??;
            let picture = pack.thumbnail().ok_or("a thumbnail")?;
            assert_eq!(picture.media_type(), media_type, "{name}");
            assert_eq!(picture.bytes(), bytes, "{name}");
            assert_eq!((picture.width(), picture.height()), (32, 18), "{name}");
            let manifest = pack.manifest().ok_or("a manifest")?;
            assert_eq!(manifest.thumbnail(), Some(name));
            assert!(manifest.unknown_keys().is_empty());
            assert!(pack.data().starts_with("a{background:url(data:"));
        }
        Ok(())
    }

    // A thumbnail is named exactly, as every entry is, and must be a whole
    // picture of a listed format, within the limit of an entry. The error
    // names the key.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn open_refuses_a_bad_thumbnail() -> Result<(), Box<dyn std::error::Error>> {
        for absent in ["absent.png", "Named.png", "./named.png", "named.png#a", ""] {
            let refused = pack_pictured(absent, &[])?.err().ok_or("a refusal")?;
            assert!(
                matches!(&refused, Error::ThumbnailNotFound(name) if name == absent),
                "{refused}"
            );
            assert!(refused.to_string().contains("`thumbnail`"));
        }

        let svg: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
        for (thumbnail, entries) in [
            ("svg.png", [("svg.png", svg)].as_slice()),
            ("table.css", &[]),
        ] {
            let refused = pack_pictured(thumbnail, entries)?
                .err()
                .ok_or("a refusal")?;
            assert!(
                matches!(&refused, Error::ThumbnailNotAPicture(name) if name == thumbnail),
                "{refused}"
            );
            assert!(refused.to_string().contains("`thumbnail`"));
        }

        let cut = &PNG[..PNG.len() / 2];
        let refused = pack_pictured("cut.png", &[("cut.png", cut)])?
            .err()
            .ok_or("a refusal")?;
        assert!(
            matches!(
                &refused,
                Error::ThumbnailDamaged { name, media_type: "image/png" } if name == "cut.png"
            ),
            "{refused}"
        );
        assert!(refused.to_string().contains("`thumbnail`"));

        let mut big = PNG.to_vec();
        big.resize(usize::try_from(MAX_ENTRY_BYTES)? + 1, 0);
        assert!(matches!(
            pack_pictured("big.png", &[("big.png", &big)])?,
            Err(Error::EntryTooLarge { name, .. }) if name == "big.png"
        ));
        Ok(())
    }

    // A pack may name no picture, and only `open` reads one.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_pack_may_have_no_thumbnail() -> Result<(), Box<dyn std::error::Error>> {
        let css: (&str, &[u8]) = ("table.css", b"a{color:red}");
        let bare = manifest_naming("table.css");
        let pictured =
            r#"{"name": "P", "contract": 1, "builds_on": "none", "thumbnail": "absent.png"}"#;
        for pack in [
            AssetPack::from_css("a{color:red}", "table.css")?,
            AssetPack::open(zip_of(&[css])?, &HOST)?,
            AssetPack::open(zip_of(&[("pack.json", bare.as_bytes()), css])?, &HOST)?,
            AssetPack::new(
                zip_of(&[("pack.json", pictured.as_bytes()), css])?,
                "table.css",
            )?,
        ] {
            assert_eq!(pack.data(), "a{color:red}");
            assert!(pack.thumbnail().is_none());
        }
        Ok(())
    }

    // Native (non-browser) build: assets are embedded as base64 `data:` URIs
    // rather than blob Object URLs, so the compiled top level, its `@import`
    // inlined, rewrites the imported `url()` to a self-contained data URI.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn embeds_assets_as_data_uris() -> Result<(), Box<dyn std::error::Error>> {
        let zip = Cursor::new(include_bytes!("../test-data/alternate.zip"));
        let pack = AssetPack::new(zip, "alternate.css")?;
        let data = pack.data();
        assert!(
            data.starts_with("body{background:url(data:"),
            "expected the imported url() rewritten to a data: URI, got: {data}"
        );
        assert!(
            data.contains(";base64,"),
            "expected a base64-encoded data: URI, got: {data}"
        );
        assert!(
            !data.contains("blob:"),
            "native path must not emit blob: Object URLs, got: {data}"
        );
        Ok(())
    }

    // Every rule of a sheet goes in the layer, a `@layer` rule of its own
    // inside it: one that names `reset` names `pack.reset`. A sheet of no
    // rules stays empty.
    #[test]
    fn wraps_every_rule_in_the_layer() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            wrap_in_layer(
                "td { text-align: left }\n@layer reset { [hidden] { display: block !important } }\n\
                 @media (width > 1px) { a { color: red } }",
                "pack",
            )?,
            "@layer pack{td{text-align:left}@layer reset{[hidden]{display:block!important}}\
             @media (width>1px){a{color:red}}}"
        );
        assert_eq!(wrap_in_layer("", "pack")?, "");
        assert_eq!(wrap_in_layer("/* nothing */\n", "pack")?, "");
        Ok(())
    }

    // An `@import` stays first, in the layer, its `supports()` and media
    // queries as written; one that names a layer names it inside the layer,
    // and the `@layer` statements before it do too, so the layers' order
    // among themselves holds. Comments before it are dropped.
    #[test]
    fn puts_each_import_in_the_layer() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            wrap_in_layer(
                "/* a comment */\n@layer a, b.c;\n/* another */\n\
                 @import url(x.css) screen and (min-width: 10px);\n\
                 @import \"y.css\" layer(reset) supports(display: grid) print;\n\
                 @import url(z.css) layer(base.d);\n\
                 b { color: red }",
                "pack",
            )?,
            "@layer pack.a,pack.b.c;@import \"x.css\" layer(pack) screen and (width>=10px);\
             @import \"y.css\" layer(pack.reset) supports(display:grid) print;\
             @import \"z.css\" layer(pack.base.d);@layer pack{b{color:red}}"
        );
        assert_eq!(
            wrap_in_layer("@import url(x.css);", "pack")?,
            "@import \"x.css\" layer(pack);"
        );
        Ok(())
    }

    // An anonymous layer cannot be named inside another in an `@import`.
    #[test]
    fn refuses_an_import_in_an_anonymous_layer() {
        let error = wrap_in_layer("@import url(x.css) layer;\nb { color: red }", "pack")
            .unwrap_err()
            .to_string();
        assert!(error.contains("`@import x.css layer`"), "{error}");
    }

    // `@charset` is dropped, at the start or later; a `@namespace` stays at
    // the top, after the `@import`s, and its prefix still reads inside the
    // layer.
    #[test]
    fn drops_charset_and_keeps_namespace_on_top() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            wrap_in_layer(
                "@charset \"UTF-8\";\n@import url(x.css);\n\
                 @namespace svg url(http://www.w3.org/2000/svg);\n\
                 svg|a { color: red }\n@charset \"UTF-8\";\nb { color: blue }",
                "pack",
            )?,
            "@import \"x.css\" layer(pack);@namespace svg \"http://www.w3.org/2000/svg\";\
             @layer pack{svg|a{color:red}b{color:#00f}}"
        );
        Ok(())
    }

    // A rule the parser cannot read is dropped, as a browser drops it, and
    // the rest is kept.
    #[test]
    fn drops_what_it_cannot_parse() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            wrap_in_layer(
                "a { color: red }\n@import url(late.css);\nb { color: red }",
                "pack"
            )?,
            "@layer pack{a{color:red}b{color:red}}"
        );
        Ok(())
    }

    // An asset pack's compiled CSS, here an `@import` of a zip entry alone,
    // which the compiler inlines, goes in the layer, the entry's url() a
    // `data:` URI.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn wraps_an_asset_packs_css() -> Result<(), Box<dyn std::error::Error>> {
        let zip = Cursor::new(include_bytes!("../test-data/alternate.zip"));
        let pack = AssetPack::new(zip, "alternate.css")?;
        let wrapped = wrap_in_layer(pack.data(), "pack")?;
        assert!(
            wrapped.starts_with("@layer pack{body{background:url(data:")
                && wrapped.ends_with(")}}"),
            "expected the imported rule in the pack layer, got: {wrapped}"
        );
        assert!(!wrapped.contains("@import"), "{wrapped}");
        Ok(())
    }

    /// A zip of `entries`, each deflated, as a pack author's zip tool makes.
    #[cfg(not(target_arch = "wasm32"))]
    fn zip_of(entries: &[(&str, &[u8])]) -> Result<Cursor<Vec<u8>>, Box<dyn std::error::Error>> {
        use {
            std::io::Write,
            zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions},
        };

        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, bytes) in entries {
            writer.start_file(*name, options)?;
            writer.write_all(bytes)?;
        }
        let mut zip = writer.finish()?;
        zip.set_position(0);
        Ok(zip)
    }

    /// The pack of `table.css`, `css`, beside an entry `a.png`.
    #[cfg(not(target_arch = "wasm32"))]
    fn pack_of(css: &str) -> Result<Result<AssetPack, Error>, Box<dyn std::error::Error>> {
        Ok(AssetPack::new(
            zip_of(&[("table.css", css.as_bytes()), ("a.png", b"png")])?,
            "table.css",
        ))
    }

    // A url() that names no entry of the zip is refused, the value named:
    // an external one, a root-relative one, a `blob:` one, and one that
    // names an entry but not exactly, wherever in the CSS it is — a custom
    // property, a value lightningcss leaves unparsed, an `image-set()` or
    // `image()` string, parsed or not, a `@font-face` source, a nested rule,
    // a `@property` rule's initial value, nested or repeated, and a `url()`
    // spelled in any case, escaped or not, or a `src()`, which lightningcss
    // keeps as a function wherever it keeps tokens: a custom property, an
    // unknown property, a value beside a `var()`, an `image-set()`, a
    // `@property` rule of syntax `*`, a `@function` and an unknown at-rule.
    //
    // Falsification: `visit_url` leaving a URL it cannot resolve as it was,
    // as it did before C16, dropping `visit_image`, `visit_function` or
    // `visit_component`, or `is_url_function` matching `url` in lowercase
    // alone, fails it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_a_url_that_names_no_entry() -> Result<(), Box<dyn std::error::Error>> {
        for value in [
            "missing.png",
            "https://example.com/x.png",
            "http://example.com/x.png",
            "//example.com/x.png",
            "/static/x.png",
            "blob:https://example.com/0f0f",
            "file:///etc/passwd",
            "./a.png",
            "a.png?v=1",
            "A.PNG",
        ] {
            for css in [
                format!("a {{ background: url(\"{value}\") }}"),
                format!("a {{ --x: url({value}) }}"),
                format!("a {{ background: url({value}) var(--y) }}"),
                format!("a {{ background-image: image-set(\"{value}\" 1x) }}"),
                format!("@font-face {{ font-family: X; src: url({value}) format(\"woff2\") }}"),
                format!("@media print {{ a {{ cursor: url(\"{value}\"), auto }} }}"),
                format!("a {{ --x: image-set(\"{value}\" 1x) }}"),
                format!("a {{ background: -webkit-image-set(\"{value}\" 1x) var(--y) }}"),
                format!("a {{ content: image(\"{value}\") }}"),
                format!(
                    "@property --p {{ syntax: \"<url>\"; inherits: false; \
                     initial-value: url({value}) }}"
                ),
                format!(
                    "@layer l {{ @supports (display: grid) {{ @property --q {{ \
                     syntax: \"<image>+\"; inherits: false; \
                     initial-value: url(a.png) url({value}) }} }} }}"
                ),
                format!("a {{ --x: URL(\"{value}\"); background: var(--x) }}"),
                format!("a {{ --x: Url('{value}') }}"),
                format!("a {{ --x: u\\52L(\"{value}\") }}"),
                format!("a {{ background: URL(\"{value}\") var(--y) }}"),
                format!("a {{ foo-unknown: URL(\"{value}\") }}"),
                format!("a {{ --x: image-set(URL(\"{value}\") 1x) }}"),
                format!(
                    "@property --p {{ syntax: \"*\"; inherits: false; \
                     initial-value: URL(\"{value}\") }}"
                ),
                format!("@function --f() {{ result: URL(\"{value}\"); }}"),
                format!("@foo {{ a {{ --x: URL(\"{value}\") }} }}"),
                format!("a {{ background-image: src(\"{value}\") }}"),
                format!("a {{ --x: SRC(\"{value}\") }}"),
            ] {
                match pack_of(&css)? {
                    Err(Error::UnresolvedUrl(named)) if named == value => {}
                    Err(e) => return Err(format!("{css}: expected {value} named, got {e}").into()),
                    Ok(pack) => return Err(format!("{css}: accepted as {}", pack.data()).into()),
                }
            }
        }
        let error = pack_of("a { background: url(https://example.com/x.png) }")?
            .err()
            .ok_or("accepted")?
            .to_string();
        assert!(
            error.contains("`url(https://example.com/x.png)`"),
            "{error}"
        );
        Ok(())
    }

    // A `url()` function that holds anything but one string is refused,
    // since nothing it names could be resolved.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_a_url_function_of_another_shape() -> Result<(), Box<dyn std::error::Error>> {
        for css in [
            "a { --x: URL(\"a.png\" \"a.png\") }",
            "a { --x: SRC() }",
            "a { --x: src(var(--y)) }",
        ] {
            match pack_of(css)? {
                Err(Error::BadUrlFunction(_)) => {}
                Err(e) => return Err(format!("{css}: expected the shape refused, got {e}").into()),
                Ok(pack) => return Err(format!("{css}: accepted as {}", pack.data()).into()),
            }
        }
        Ok(())
    }

    // A `data:` URI passes only with a raster image or font media type and
    // no fragment: an SVG, which a `filter` can open as a document, a
    // stylesheet, HTML, no type at all and any `#` are refused, in a
    // `url()` and in a kept `URL()` alike, and each allowed type passes.
    //
    // Falsification: `fetches_nothing` accepting every `data:` URI, as it
    // did in fe9ea2b, fails it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn accepts_only_data_uris_of_listed_types() -> Result<(), Box<dyn std::error::Error>> {
        for value in [
            "data:image/svg+xml,%3Csvg%3E",
            "data:image/svg+xml;base64,PHN2Zz4=",
            "data:text/css,a{}",
            "data:text/html,x",
            "data:,x",
            "data:;base64,AAAA",
            "data:image/png;base64,AAAA#f",
            "data:application/font-woff;base64,AAAA",
        ] {
            for css in [
                format!("a {{ background: url(\"{value}\") }}"),
                format!("a {{ --x: URL(\"{value}\") }}"),
            ] {
                match pack_of(&css)? {
                    Err(Error::UnresolvedUrl(named)) if named == value => {}
                    Err(e) => return Err(format!("{css}: expected {value} named, got {e}").into()),
                    Ok(pack) => return Err(format!("{css}: accepted as {}", pack.data()).into()),
                }
            }
        }
        for media_type in DATA_MEDIA_TYPES {
            let css = format!(
                "a {{ background: url(\"data:{}; base64,AAAA\") }}",
                media_type.to_ascii_uppercase()
            );
            pack_of(&css)??;
            pack_of(&format!("a {{ --x: Url(\"data:{media_type},x\") }}"))??;
        }
        Ok(())
    }

    // Every payload the Judges of mb2's re2vv.371 found the compiler
    // accepting, each with an external URL, is refused through the public
    // API: a url() in another case or escaped, a src(), a comment that
    // splits a function's name, which the minified output used to join
    // into a `url(`, a backslash before a CR or an FF, and a string a
    // `var()` or `env()` brings into an `image-set()` or a `cross-fade()`
    // (`SUBSTITUTED_PAYLOADS`); and the Judge of re2vv.376's, which bring
    // one in by an `if()`, an author's `--f()` or another function
    // (`UNLISTED_PAYLOADS`).
    //
    // Falsification: none of the three checks alone keeps this green when
    // the other two are off (re2vv.371-coder.md, "Redesign").
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_every_judged_payload() -> Result<(), Box<dyn std::error::Error>> {
        for css in JUDGED_PAYLOADS
            .iter()
            .chain(SUBSTITUTED_PAYLOADS)
            .chain(UNLISTED_PAYLOADS)
        {
            if let Ok(pack) = pack_of(css)? {
                return Err(format!("{css}: accepted as {}", pack.data()).into());
            }
            if let Ok(pack) = AssetPack::from_css(css, "style.css") {
                return Err(format!("{css}: accepted bare as {}", pack.data()).into());
            }
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    const JUDGED_PAYLOADS: &[&str] = &[
        "a { --x: URL(\"https://e.com/x\"); background: var(--x) }",
        "a { --x: Url('https://e.com/x') }",
        "a { --x: u\\52L(\"https://e.com/x\") }",
        "a { background: URL(\"https://e.com/x\") var(--y) }",
        "a { foo-unknown: URL(\"https://e.com/x\") }",
        "a { --x: image-set(URL(\"https://e.com/x\") 1x) }",
        "@property --p { syntax: \"*\"; inherits: false; initial-value: URL(\"https://e.com/x\") }",
        "@function --f() { result: URL(\"https://e.com/x\"); }",
        "@foo { a { --x: URL(\"https://e.com/x\") } }",
        "a { background-image: src(\"https://e.com/x\") }",
        "a { --x: src(\"https://e.com/x\") }",
        "a { background: ur/**/l(\"https://e.com/x\") }",
        "a { background-image: ur/**/l(\"https://e.com/x\") }",
        "a { --x: url/**/(\"https://e.com/x\") }",
        "a { --x: URL/**/(\"https://e.com/x\") }",
        "a { --x: u/**/rl(\"https://e.com/x\") }",
        "a { --x: ur/**/l(https://e.com/x) }",
        "a { --x: \\75 r/**/l(\"https://e.com/x\") }",
        "a { --x: s/**/rc(\"https://e.com/x\") }",
        "a { --x: image/**/-set(\"https://e.com/x\" 1x) }",
        "a { --x: var(--y, ur/**/l(\"https://e.com/x\")) }",
        "a { foo-unknown: url/**/(\"https://e.com/x\") }",
        "a { background: var(--a) url/**/(\"https://e.com/x\") }",
        "@foo ur/**/l(\"https://e.com/x\");",
        "@foo { a { --x: ur/**/l(\"https://e.com/x\") } }",
        "@property --p { syntax: \"*\"; inherits: false; initial-value: ur/**/l(\"https://e.com/x\") }",
        "@font-face { font-family: x; src: ur/**/l(\"https://e.com/x\") }",
        "a { --x: x\\\u{c}url(https://e.com/x) }",
        "a { --x: x\\\rurl(https://e.com/x) }",
    ];

    // The third Judge's payloads of mb2's re2vv.371, each a string that a
    // `var()` or `env()`, by a custom property, a fallback or a `@property`
    // initial value, brings into an `image-set()` or a `cross-fade()`, which
    // a browser fetches.
    #[cfg(not(target_arch = "wasm32"))]
    const SUBSTITUTED_PAYLOADS: &[&str] = &[
        "a{background-image:image-set(var(--zz, \"https://e.com/x.png\") 1x)}",
        "a{background-image:image-set(env(zz, \"https://e.com/x.png\") 1x)}",
        "a{--a:\"https://e.com/x.png\";background-image:image-set(var(--a) 1x)}",
        "a{--a:'https://e.com/x.png';background-image:-webkit-image-set(var(--a) 1x)}",
        "a{--a:\"https://e.com/x.png\";--b:image-set(var(--a) 1x);background-image:var(--b)}",
        "a{--a:\"https://e.com/x.png\";background-image:-webkit-cross-fade(var(--a), url(#f), 50%)}",
        "@property --a{syntax:\"<string>\";inherits:true;initial-value:\"https://e.com/x.png\"}\
         a{background-image:image-set(var(--a) 1x)}",
    ];

    // The payloads the Judge of mb2's re2vv.376 found the compiler
    // accepting: a substitution other than a `var()`, `env()` or `attr()`
    // within an `image-set()`, an `if()`, an author's `--f()` and functions
    // specced or proposed as substitutions, each of which a browser could
    // resolve to the string it fetches; and an author's `--image-set()`,
    // which a vendor-prefix strip once took for `image-set()`.
    #[cfg(not(target_arch = "wasm32"))]
    const UNLISTED_PAYLOADS: &[&str] = &[
        "a{background-image:image-set(if(else: \"https://e.com/x.png\") 1x)}",
        "a{background-image:image-set(if(media(width > 0): \"https://e.com/x.png\"; \
         else: \"https://e.com/y.png\") 1x)}",
        "a{background-image:-webkit-image-set(IF(supports(color:red): \"https://e.com/x.png\") 1x)}",
        "@function --u() { result: \"https://e.com/x.png\"; } \
         a{background-image:image-set(--u() 1x)}",
        "@function --u(--a) { result: var(--a); } \
         a{background-image:image-set(--u(\"https://e.com/x.png\") 1x)}",
        "a{background-image:image-set(inherit(--a) 1x)}",
        "a{background-image:image-set(first-valid(\"https://e.com/x.png\") 1x)}",
        "a{background-image:image-set(random-item(--x, \"https://e.com/x.png\") 1x)}",
        "a{background-image:image-set(toggle(\"https://e.com/x.png\") 1x)}",
        "@function --image-set() { result: \"https://e.com/x.png\"; } \
         a{background-image:image-set(--image-set() 1x)}",
    ];

    // Within an `image()`, an `image-set()` or a `cross-fade()`, prefixed
    // or not, in any case and at any depth, the URL pass accepts only what
    // `unlisted_in_image` lists, since a browser could substitute anything
    // else into a string it fetches, which nothing resolved: every payload
    // of the third Judge and of re2vv.376's, a substitution nested in
    // another function, a string in a plain function, a dashed ident and a
    // colon are refused, the function named. Strings, url()s, nested image
    // functions, gradients, type(), calc(), colors and resolutions pass,
    // and so does a var() outside an image function.
    //
    // Falsification: `visit_function` not calling `unlisted_in_image`, or
    // `in_image` listing every function, fails it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn accepts_only_what_is_listed_in_an_image_function() -> Result<(), Box<dyn std::error::Error>>
    {
        let others = [
            "a { background-image: image(attr(data-x)) }",
            "a { --x: IMAGE-SET(VAR(--a) 1x) }",
            "a { background: image-set(\"a.png\" calc(var(--r) * 1x)) }",
            "a { background: cross-fade(url(a.png), image(env(x)), 50%) }",
            "a { background-image: image-set(\"a.png\" 1x, var(--a) 2x) }",
            "a { background: var(--x, image-set(var(--a) 1x)) }",
            "a { --x: image-set(linear-gradient(red, \"https://e.com/x.png\") 1x) }",
            "a { --x: image-set(\"a.png\" 1x, --x 2x) }",
            "a { --x: image-set(\"a.png\" round(1x, 1x)) }",
        ];
        for css in SUBSTITUTED_PAYLOADS
            .iter()
            .chain(UNLISTED_PAYLOADS)
            .chain(&others)
        {
            match pack_of(css)? {
                Err(Error::UnlistedInImage { .. }) => {}
                Err(e) => return Err(format!("{css}: expected it unlisted, got {e}").into()),
                Ok(pack) => return Err(format!("{css}: accepted as {}", pack.data()).into()),
            }
        }
        let error = pack_of(UNLISTED_PAYLOADS[0])?
            .err()
            .ok_or("accepted")?
            .to_string();
        assert!(error.contains("`if()` inside `image-set()`"), "{error}");
        for css in [
            "a { --r: 2x; background: image-set(\"a.png\" 1x) var(--y) }",
            "a { background-image: image-set(\"a.png\" type(\"image/png\") 1x, \
             linear-gradient(red, blue) 2x) }",
            "a { background: cross-fade(url(a.png), \
             -webkit-linear-gradient(top, rgb(0 0 0 / 50%), #fff) 50%) }",
            "a { --x: image-set(\"a.png\" calc(1x * 2), repeating-radial-gradient(circle, \
             color-mix(in srgb, red 50%, blue), oklch(0.5 0.1 200)) 1x) }",
            "a { --x: -WEBKIT-IMAGE-SET(image-set(\"a.png\" 1x) 1x, \
             conic-gradient(from 0deg, hsl(0 50% 50%), light-dark(red, blue)) 2x) }",
            "a { --x: image(\"a.png\", rgba(0, 0, 0, clamp(0, 0.5, 1))) }",
        ] {
            pack_of(css)?.map_err(|e| format!("{css}: {e}"))?;
        }
        Ok(())
    }

    // A browser reads parentheses within an image function as a simple
    // block, not a URL, so the URL pass does not resolve a string within
    // them; it refuses one, at any depth and within any function that
    // takes strings, the string named. Parentheses that hold no string,
    // and a string after them, pass.
    //
    // Falsification: `unlisted_in_image` accepting a string within
    // parentheses where its function takes strings, as before, fails it:
    // the output check `scanned` then refuses it as UnsafeOutput instead.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_a_string_in_parentheses_in_an_image_function()
    -> Result<(), Box<dyn std::error::Error>> {
        for (css, string) in [
            (
                "a { background-image: image-set(( \"a.png\" ) 1x) }",
                "a.png",
            ),
            (
                "a { background: image-set(\"a.png\" 1x, ((\"b.png\")) 2x) }",
                "b.png",
            ),
            ("a { --x: image((\"a.png\")) }", "a.png"),
            ("a { --x: cross-fade((\"a.png\"), red) }", "a.png"),
            (
                "a { --x: image-set(\"a.png\" type((\"image/png\")) 1x) }",
                "image/png",
            ),
        ] {
            match pack_of(css)? {
                Err(Error::UnlistedInImage { found, .. }) if found == format!("\"{string}\"") => {}
                Err(e) => return Err(format!("{css}: expected {string} unlisted, got {e}").into()),
                Ok(pack) => return Err(format!("{css}: accepted as {}", pack.data()).into()),
            }
        }
        for css in [
            "a { --x: image-set(\"a.png\" calc((1 + 1) * 1x)) }",
            "a { --x: image-set((1x) \"a.png\") }",
        ] {
            pack_of(css)?.map_err(|e| format!("{css}: {e}"))?;
        }
        Ok(())
    }

    // An `@import` or the stylesheet of a pack must be a stylesheet entry,
    // its suffix matched in any case, which is compiled: an entry `.CSS` or
    // `.Css` is compiled, so its URLs are refused, whether imported or the
    // pack's own stylesheet; an import of an entry of any other name, or of
    // the object URL the build made of one, is refused; and so is a pack
    // whose stylesheet is not named as one.
    //
    // Falsification: `data` compiling only `.css`, `.scss` and `.sass` in
    // lowercase, as before, or `inlined` inlining an @import of any entry,
    // fails it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn compiles_and_imports_only_stylesheets() -> Result<(), Box<dyn std::error::Error>> {
        let evil: &[u8] = b"a{background:url(https://e.com/x.png)}";
        let pack = |table: &str, entry: &str| -> Result<_, Box<dyn std::error::Error>> {
            Ok(AssetPack::new(
                zip_of(&[("table.css", table.as_bytes()), (entry, evil)])?,
                "table.css",
            ))
        };
        for (table, entry) in [
            ("@import \"evil.CSS\";", "evil.CSS"),
            ("@import url(evil.Css);", "evil.Css"),
        ] {
            match pack(table, entry)? {
                Err(Error::UnresolvedUrl(named)) if named == "https://e.com/x.png" => {}
                Err(e) => return Err(format!("{entry}: expected its URL refused, got {e}").into()),
                Ok(pack) => return Err(format!("{entry}: accepted as {}", pack.data()).into()),
            }
        }
        if let Ok(pack) = pack("@import \"evil.SCSS\";", "evil.SCSS")? {
            return Err(format!("evil.SCSS: accepted as {}", pack.data()).into());
        }
        let made = object_url_for(evil, type_for("evil.txt"))?;
        for (table, entry, named) in [
            ("@import \"evil.txt\";".to_string(), "evil.txt", "evil.txt"),
            ("@import \"evil\";".to_string(), "evil", "evil"),
            (
                format!("@import \"{made}\";\na {{ background: url(evil.txt) }}"),
                "evil.txt",
                made.as_str(),
            ),
        ] {
            match pack(&table, entry)? {
                Err(Error::UnresolvedImport(value)) if value == named => {}
                Err(e) => return Err(format!("{table}: expected {named} named, got {e}").into()),
                Ok(pack) => return Err(format!("{table}: accepted as {}", pack.data()).into()),
            }
        }
        assert!(matches!(
            AssetPack::new(zip_of(&[("table.CSS", evil)])?, "table.CSS"),
            Err(Error::UnresolvedUrl(named)) if named == "https://e.com/x.png"
        ));
        let upper = AssetPack::new(zip_of(&[("table.CSS", b"a { color: red }")])?, "table.CSS")?;
        assert_eq!(upper.data(), "a{color:red}");
        assert!(matches!(
            AssetPack::new(zip_of(&[("evil.txt", evil)])?, "evil.txt"),
            Err(Error::NotAStylesheet(named)) if named == "evil.txt"
        ));
        pack("@import \"inner.Css\";", "inner.Css").map(|_| ()).ok();
        let inner = AssetPack::new(
            zip_of(&[
                ("table.css", b"@import \"Inner.CSS\";"),
                ("Inner.CSS", b"b{color:red}"),
            ])?,
            "table.css",
        )?;
        assert_eq!(inner.data(), "b{color:red}");
        Ok(())
    }

    // Each check on the compiled CSS refuses, alone, what printing can
    // join into a fetch, so neither leans on the URL pass: the text a
    // dropped comment would leave, an escaped or upper-case url(), a
    // src(), a string in an image-set() or a cross-fade(), anything within
    // one that `unlisted_in_image` does not list (a var(), an if(), an
    // author's --f() among them), any @import, since the compiler inlines
    // each, and a url token after a backslash and a CR or an FF, which a
    // browser reads as an LF. Neither refuses a string that is
    // only text, an allowed URL, an escape that a no-break space ends,
    // which is a name character to CSS, nor the gradients, type(), calc()
    // and colors an image function may hold.
    //
    // Falsification: `scanned` not preprocessing its text, or either check
    // accepting what an image function holds unlisted, or accepting an
    // @import of an object URL made, fails it.
    #[test]
    fn each_output_check_refuses_alone() -> Result<(), Box<dyn std::error::Error>> {
        let made = output_check::Made {
            urls: ["blob:made".to_string()].into(),
        };
        for css in [
            "a{background:url(\"https://e.com/x\")}",
            "a{background:url(https://e.com/x)}",
            "a{--x:URL(\"https://e.com/x\")}",
            "a{--x:\\75 rl(\"https://e.com/x\")}",
            "a{--x:src(\"https://e.com/x\")}",
            "a{--x:image-set(\"https://e.com/x\" 1x)}",
            "a{--x:-webkit-image-set(\"https://e.com/x\" 1x)}",
            "a{--x:cross-fade(\"https://e.com/x\",red)}",
            "a{--x:URL(\"blob:made\" \"https://e.com/x\")}",
            "@import \"https://e.com/x\";",
            "@import url(https://e.com/x);",
            "a{background:url(data:image/svg+xml,x)}",
            "@import \"blob:made\";",
            "@import url(blob:made);",
            "@import \"blob:made\";a{color:red}",
            "@IMPORT url(blob:made) layer(x);a{color:red}",
            "@\\69mport \"blob:made\";a{color:red}",
            "a{--x:image-set(var(--a) 1x)}",
            "a{--x:image-set(var(--zz,\"https://e.com/x.png\") 1x)}",
            "a{--x:image-set(env(zz,\"https://e.com/x.png\") 1x)}",
            "a{background-image:-webkit-image-set(var(--a) 1x)}",
            "a{--x:-webkit-cross-fade(var(--a),url(#f),50%)}",
            "a{--x:image(attr(data-x))}",
            "a{--x:image-set(\"blob:made\" calc(VAR(--r)*1x))}",
            "a{--x:image-set(if(else:\"https://e.com/x.png\") 1x)}",
            "a{--x:-webkit-image-set(IF(supports(color:red):\"https://e.com/x.png\") 1x)}",
            "a{--x:image-set(--u() 1x)}",
            "a{--x:image-set(--image-set() 1x)}",
            "a{--x:image-set(--u(\"https://e.com/x.png\") 1x)}",
            "a{--x:image-set(inherit(--a) 1x)}",
            "a{--x:image-set(first-valid(\"https://e.com/x.png\") 1x)}",
            "a{--x:image-set(random-item(--x,\"https://e.com/x.png\") 1x)}",
            "a{--x:image-set(toggle(\"https://e.com/x.png\") 1x)}",
            "a{--x:image-set(linear-gradient(red,\"https://e.com/x.png\") 1x)}",
            "a{--x:image-set(\"blob:made\" 1x,--x 2x)}",
            "a{--x:x\\\u{c}url(https://e.com/x)}",
            "a{--x:x\\\rurl(https://e.com/x)}",
            "a{--x:x\\\r\nurl(https://e.com/x)}",
        ] {
            assert!(
                output_check::reparsed(css, "t.css", &made).is_err(),
                "re-parse accepted {css}"
            );
            assert!(
                output_check::scanned(css, &made).is_err(),
                "scan accepted {css}"
            );
        }
        assert!(output_check::scanned("a{--x:ur/**/l(\"https://e.com/x\")}", &made).is_err());
        for css in [
            "a{background:url(blob:made)}",
            "a{--x:URL(\"blob:made\");content:\"url(https://e.com/x)\"}",
            "a{background:image-set(\"blob:made\" 1x) url(#f)}",
            "a{background:url(data:image/png;base64,AAAA)}",
            "a{--r:2x;background:image-set(\"blob:made\" 1x) var(--r)}",
            "a{--x:\\75\u{a0}rl(\"https://e.com/x\")}",
            "a{--x:image-set(\"blob:made\" type(\"image/png\") 1x,linear-gradient(red,#fff) 2x)}",
            "a{--x:cross-fade(url(blob:made),-webkit-radial-gradient(rgb(0 0 0/50%),oklch(.5 .1 200)) 50%)}",
            "a{--x:image-set(image-set(\"blob:made\" 1x) calc(1x*2))}",
            "@supports (anchor-name:--x){a{anchor-name:--x;top:calc(anchor(--x bottom,0px) + 10px)}}",
        ] {
            output_check::reparsed(css, "t.css", &made)?;
            output_check::scanned(css, &made)?;
        }
        Ok(())
    }

    // A backslash that starts no escape, at the very end of the text or
    // before an LF, is a delim to the scan, which steps past it rather
    // than stall.
    //
    // Falsification: the scan not stepping past a name it read nothing of
    // hangs it, and nextest's timeout fails it.
    #[test]
    fn the_scan_steps_past_a_backslash_that_escapes_nothing()
    -> Result<(), Box<dyn std::error::Error>> {
        let made = output_check::Made::default();
        output_check::scanned("a{x:y}\\", &made)?;
        output_check::scanned("a{x:y\\\n}", &made)?;
        assert!(output_check::scanned("a{--x:x\\\nurl(https://e.com/x)}", &made).is_err());
        Ok(())
    }

    // A comment in a value lightningcss keeps as written is refused, since
    // the minified output drops it with nothing in its place.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_a_comment_in_a_kept_value() -> Result<(), Box<dyn std::error::Error>> {
        assert!(matches!(
            pack_of("a { --x: 1px /* note */ }")?,
            Err(Error::CommentInValue(comment)) if comment == " note "
        ));
        pack_of("/* a note */ a { color: red; /* another */ }")??;
        Ok(())
    }

    // An @import that names no entry of the zip is refused, the value
    // named, a `data:` one included, whose CSS would escape the compiler.
    //
    // Falsification: `visit_rule` passing a `blob:` @import through, as it
    // did before C16, or accepting a `data:` one, fails it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_an_import_that_names_no_entry() -> Result<(), Box<dyn std::error::Error>> {
        for value in [
            "missing.css",
            "https://example.com/x.css",
            "blob:https://example.com/0f0f",
            "data:text/css,a{background:url(https://example.com/x.png)}",
        ] {
            let css = format!("@import url(\"{value}\");\na {{ color: red }}");
            match pack_of(&css)? {
                Err(Error::UnresolvedImport(named)) if named == value => {}
                Err(e) => return Err(format!("{css}: expected {value} named, got {e}").into()),
                Ok(pack) => return Err(format!("{css}: accepted as {}", pack.data()).into()),
            }
        }
        let error = pack_of("@import \"missing.css\";")?
            .err()
            .ok_or("accepted")?
            .to_string();
        assert!(error.contains("`@import missing.css`"), "{error}");
        Ok(())
    }

    // A stylesheet the pack imports is held to the same rule.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_a_url_in_an_imported_entry() -> Result<(), Box<dyn std::error::Error>> {
        let zip = zip_of(&[
            ("table.css", b"@import \"inner.css\";"),
            (
                "inner.css",
                b"a { background: url(https://example.com/x.png) }",
            ),
        ])?;
        assert!(matches!(
            AssetPack::new(zip, "table.css"),
            Err(Error::UnresolvedUrl(named)) if named == "https://example.com/x.png"
        ));
        Ok(())
    }

    /// The pack of `table.css`, `table`, and the `entries` beside it,
    /// compiled.
    #[cfg(not(target_arch = "wasm32"))]
    fn importing(
        table: &str,
        entries: &[(&str, &[u8])],
    ) -> Result<Result<AssetPack, Error>, Box<dyn std::error::Error>> {
        let mut all = vec![("table.css", table.as_bytes())];
        all.extend_from_slice(entries);
        Ok(AssetPack::new(zip_of(&all)?, "table.css"))
    }

    // A stylesheet a pack imports is inlined where its `@import` was, so
    // the rule it holds applies, in cascade order: after the `@layer`
    // statements before the `@import` and before the importing sheet's
    // own rules, its own imports inlined in turn, and once for each
    // `@import` of it, as a browser applies it. No `@import` remains, nor
    // any object URL of a stylesheet. Each sheet's license comments are
    // kept once, the importing sheet's first.
    //
    // Falsification: `compile_css` keeping an @import, as before, or
    // inlining the imported sheet after the importing sheet's rules, or
    // printing its license comments with each piece, fails it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn inlines_an_imported_stylesheet() -> Result<(), Box<dyn std::error::Error>> {
        let pack = importing(
            "@layer base; @import \"inner.css\"; @import url(inner.css); a { color: blue }",
            &[
                ("inner.css", b"@import \"deeper.css\"; b { color: red }"),
                ("deeper.css", b"c { background: url(a.png) }"),
                ("a.png", b"png"),
            ],
        )??;
        let c = format!(
            "c{{background:url({})}}",
            object_url_for(b"png", type_for("a.png"))?
        );
        assert_eq!(
            pack.data(),
            format!("@layer base;{c}b{{color:red}}{c}b{{color:red}}a{{color:#00f}}")
        );
        let licensed = importing(
            "/*! mine */ @layer base; @import \"inner.css\"; a { color: blue }",
            &[("inner.css", b"/*! theirs */ b { color: red }")],
        )??;
        assert_eq!(
            licensed.data(),
            "/*! mine */\n@layer base;/*! theirs */\nb{color:red}a{color:#00f}"
        );
        Ok(())
    }

    // An `@import`'s conditions hold on what it inlines, which goes within
    // an `@media` rule of its media queries, an `@supports` rule of its
    // `supports()` and an `@layer` block of its layer, named or not, in
    // that order, as Cascade Layers 5 says an @import's layer is declared;
    // an imported sheet's own conditions nest within its importer's. A
    // `@namespace` after an `@import`, or in an imported sheet, is refused,
    // since inlined it would hold beyond its sheet.
    //
    // Falsification: `inlined` dropping a condition, or printing a
    // `supports()` that is not a declaration without parentheses, fails it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn keeps_an_imports_conditions() -> Result<(), Box<dyn std::error::Error>> {
        let inner: (&str, &[u8]) = ("inner.css", b"@layer q; b { color: red }");
        for (table, compiled) in [
            (
                "@import \"inner.css\" layer(theme) supports(display: grid) screen and (min-width: 10px);",
                "@media screen and (width>=10px){@supports (display:grid){@layer theme{@layer q;b{color:red}}}}",
            ),
            (
                "@import \"inner.css\" layer supports(not (display: grid)) print;",
                "@media print{@supports (not (display:grid)){@layer{@layer q;b{color:red}}}}",
            ),
            (
                "@import \"inner.css\" supports((display: grid) and (color: red));",
                "@supports ((display:grid) and (color:red)){@layer q;b{color:red}}",
            ),
            (
                "@import \"inner.css\" supports(selector(a > b));",
                "@supports (selector(a > b)){@layer q;b{color:red}}",
            ),
            (
                "@import \"inner.css\" not print, (orientation: landscape);",
                "@media not print,(orientation:landscape){@layer q;b{color:red}}",
            ),
            (
                "@import \"outer.css\" layer(a) print;",
                "@media print{@layer a{@supports (display:grid){@layer b{@layer q;b{color:red}}}}}",
            ),
        ] {
            let pack = importing(
                table,
                &[
                    inner,
                    (
                        "outer.css",
                        b"@import \"inner.css\" layer(b) supports(display: grid);",
                    ),
                ],
            )?
            .map_err(|e| format!("{table}: {e}"))?;
            assert_eq!(pack.data(), compiled, "{table}");
        }
        for (table, inner) in [
            (
                "@import \"inner.css\"; @namespace svg url(http://www.w3.org/2000/svg);",
                ("inner.css", &b"b { color: red }"[..]),
            ),
            (
                "@import \"inner.css\";",
                (
                    "inner.css",
                    &b"@namespace svg url(http://www.w3.org/2000/svg); b { color: red }"[..],
                ),
            ),
        ] {
            assert!(
                matches!(
                    importing(table, &[inner])?,
                    Err(Error::NamespaceWithImport(_))
                ),
                "{table}"
            );
        }
        importing(
            "@namespace svg url(http://www.w3.org/2000/svg); svg|a { color: red }",
            &[],
        )??;
        Ok(())
    }

    // An `@import` may stand only at the top of a stylesheet: one after a
    // rule fails to parse, and one within a block, which a browser
    // ignores, is refused.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_an_import_not_at_the_top() -> Result<(), Box<dyn std::error::Error>> {
        let inner: (&str, &[u8]) = ("inner.css", b"b { color: red }");
        assert!(matches!(
            importing("a { color: blue } @import \"inner.css\";", &[inner])?,
            Err(Error::CantParse(_))
        ));
        for table in [
            "@media print { @import \"inner.css\"; }",
            "a { @import \"inner.css\"; }",
            "@layer x { @IMPORT url(inner.css); }",
        ] {
            assert!(
                matches!(importing(table, &[inner])?, Err(Error::MisplacedImport)),
                "{table}"
            );
        }
        Ok(())
    }

    // Stylesheets that include each other, by `@import` or by `url()`, are
    // refused, the cycle named, and so are stylesheets nested more than
    // MAX_STYLESHEET_DEPTH deep.
    //
    // Falsification: `compiled_entry` not checking the stylesheets being
    // compiled refuses a cycle only as too deep, and not checking the depth
    // accepts the deeper chain.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_a_cycle_of_stylesheets() -> Result<(), Box<dyn std::error::Error>> {
        for (table, inner, cycle) in [
            ("@import \"table.css\";", "", "table.css → table.css"),
            (
                "@import \"inner.css\";",
                "@import \"table.css\";",
                "table.css → inner.css → table.css",
            ),
            (
                "@import \"inner.css\";",
                "a { background: url(table.css) }",
                "table.css → inner.css → table.css",
            ),
        ] {
            match importing(table, &[("inner.css", inner.as_bytes())])? {
                Err(Error::StylesheetCycle(named)) if named == cycle => {}
                Err(e) => return Err(format!("{table}: expected {cycle}, got {e}").into()),
                Ok(pack) => return Err(format!("{table}: accepted as {}", pack.data()).into()),
            }
        }
        let chain = |depth: usize| -> Vec<(String, Vec<u8>)> {
            (1..depth)
                .map(|i| {
                    let css = if i + 1 < depth {
                        format!("@import \"s{}.css\";", i + 1)
                    } else {
                        "b { color: red }".to_string()
                    };
                    (format!("s{i}.css"), css.into_bytes())
                })
                .collect()
        };
        for (depth, deep_enough) in [
            (MAX_STYLESHEET_DEPTH, true),
            (MAX_STYLESHEET_DEPTH + 1, false),
        ] {
            let entries = chain(depth);
            let entries: Vec<(&str, &[u8])> = entries
                .iter()
                .map(|(name, css)| (name.as_str(), css.as_slice()))
                .collect();
            let compiled = importing("@import \"s1.css\";", &entries)?;
            if deep_enough {
                assert_eq!(compiled?.data(), "b{color:red}");
            } else {
                assert!(matches!(
                    compiled,
                    Err(Error::StylesheetsTooDeep { limit }) if limit == MAX_STYLESHEET_DEPTH
                ));
            }
        }
        Ok(())
    }

    // A stylesheet imported more than once is read once for each import,
    // against MAX_UNPACKED_BYTES, so repeated imports cannot amplify the
    // compiled CSS past it: neither one sheet imported many times, nor a
    // chain of sheets each importing the next twice, whose copies double
    // at each step. Imports repeated within the limit compile.
    //
    // Falsification: `inlined` reusing a sheet it compiled without reading
    // it again accepts both, since the leaf compiles to 12 bytes.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn caps_what_repeated_imports_inline() -> Result<(), Box<dyn std::error::Error>> {
        let leaf = format!("/*{}*/b{{color:red}}", "x".repeat(64 * 1024));
        let many =
            "@import \"leaf.css\";".repeat(usize::try_from(MAX_UNPACKED_BYTES)? / leaf.len() + 1);
        assert!(matches!(
            importing(&many, &[("leaf.css", leaf.as_bytes())])?,
            Err(Error::UnpackedTooLarge { .. })
        ));
        let mut entries: Vec<(String, Vec<u8>)> = (1..15)
            .map(|i| {
                (
                    format!("s{i}.css"),
                    format!("@import \"s{0}.css\";@import \"s{0}.css\";", i + 1).into_bytes(),
                )
            })
            .collect();
        entries.push(("s15.css".to_string(), leaf.clone().into_bytes()));
        let entries: Vec<(&str, &[u8])> = entries
            .iter()
            .map(|(name, css)| (name.as_str(), css.as_slice()))
            .collect();
        assert!(matches!(
            importing("@import \"s1.css\";", &entries)?,
            Err(Error::UnpackedTooLarge { .. })
        ));
        let pack = importing(
            &"@import \"leaf.css\";".repeat(8),
            &[("leaf.css", leaf.as_bytes())],
        )??;
        assert_eq!(pack.data(), "b{color:red}".repeat(8));
        Ok(())
    }

    // A url() of an entry, of a `data:` URI or of a `#fragment` is
    // accepted, the entry's rewritten and the other two left as they are.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn accepts_entries_data_uris_and_fragments() -> Result<(), Box<dyn std::error::Error>> {
        let pack = pack_of(
            "a { background: url(a.png) } b { background: url(data:image/gif;base64,R0lG) } \
             c { filter: url(#blur) } d { background: url(DATA:image/gif;base64,R0lG) } \
             e { --x: image-set(\"a.png\" 1x); background: image-set(\"a.png\" 2x) } \
             @property --p { syntax: \"<url>\"; inherits: false; initial-value: url(a.png) }",
        )??;
        let data = pack.data();
        assert!(!data.contains("a.png"), "{data}");
        assert_eq!(data.matches(";base64,cG5n").count(), 4, "{data}");
        assert!(data.contains("url(data:image/gif;base64,R0lG)"), "{data}");
        assert!(data.contains("url(#blur)"), "{data}");
        assert!(data.contains("url(DATA:image/gif;base64,R0lG)"), "{data}");
        Ok(())
    }

    // A zip of more than MAX_PACK_BYTES is refused before it is read.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_a_pack_too_large() {
        let size = MAX_PACK_BYTES + 1;
        let zip = Cursor::new(vec![0; usize::try_from(size).unwrap_or(usize::MAX)]);
        assert!(matches!(
            AssetPack::new(zip, "table.css"),
            Err(Error::PackTooLarge { size: s, limit: MAX_PACK_BYTES }) if s == size
        ));
    }

    // An entry is measured unpacked, so a few kilobytes of zip that unpack
    // to more than MAX_ENTRY_BYTES are refused, as is the top-level
    // stylesheet; an entry of exactly MAX_ENTRY_BYTES is accepted.
    //
    // Falsification: measuring an entry by its compressed size fails it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_an_entry_too_large_unpacked() -> Result<(), Box<dyn std::error::Error>> {
        let limit = usize::try_from(MAX_ENTRY_BYTES)?;
        let css: &[u8] = b"a { background: url(big.png) }";
        let zip = zip_of(&[("table.css", css), ("big.png", &vec![0; limit + 1])])?;
        assert!(zip.get_ref().len() < 64 * 1024, "the zip is small");
        assert!(matches!(
            AssetPack::new(zip, "table.css"),
            Err(Error::EntryTooLarge { name, limit: MAX_ENTRY_BYTES }) if name == "big.png"
        ));

        let zip = zip_of(&[("table.css", css), ("big.png", &vec![0; limit])])?;
        AssetPack::new(zip, "table.css")?;

        let mut big_css = b"a{}".repeat(limit / 3 + 1);
        big_css.truncate(limit + 1);
        let zip = zip_of(&[("table.css", &big_css)])?;
        assert!(matches!(
            AssetPack::new(zip, "table.css"),
            Err(Error::EntryTooLarge { name, .. }) if name == "table.css"
        ));
        Ok(())
    }

    // The entries a pack uses may be no more than MAX_UNPACKED_BYTES
    // unpacked all told, though each is within MAX_ENTRY_BYTES.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn refuses_entries_too_large_unpacked_all_told() -> Result<(), Box<dyn std::error::Error>> {
        let third = vec![0; usize::try_from(MAX_UNPACKED_BYTES / 3 + 1)?];
        let zip = zip_of(&[
            (
                "table.css",
                b"a { background: url(1.png), url(2.png), url(3.png) }",
            ),
            ("1.png", &third),
            ("2.png", &third),
            ("3.png", &third),
        ])?;
        assert!(matches!(
            AssetPack::new(zip, "table.css"),
            Err(Error::UnpackedTooLarge {
                limit: MAX_UNPACKED_BYTES
            })
        ));
        Ok(())
    }

    // A bare stylesheet is a pack of no other entries: a `data:` URI and a
    // `#fragment` pass, any other url() and every @import are refused, and
    // so is one of more than MAX_ENTRY_BYTES.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn compiles_a_bare_stylesheet_as_a_pack() -> Result<(), Box<dyn std::error::Error>> {
        let pack = AssetPack::from_css(
            "a { background: url(data:image/gif;base64,R0lG); filter: url(#f) }",
            "style.css",
        )?;
        assert_eq!(
            pack.data(),
            "a{background:url(data:image/gif;base64,R0lG);filter:url(#f)}"
        );
        assert!(matches!(
            AssetPack::from_css("a { background: url(a.png) }", "style.css"),
            Err(Error::UnresolvedUrl(named)) if named == "a.png"
        ));
        assert!(matches!(
            AssetPack::from_css("@import \"https://example.com/x.css\";", "style.css"),
            Err(Error::UnresolvedImport(named)) if named == "https://example.com/x.css"
        ));
        let big = "a{}".repeat(usize::try_from(MAX_ENTRY_BYTES)? / 3 + 1);
        assert!(matches!(
            AssetPack::from_css(&big, "style.css"),
            Err(Error::EntryTooLarge { name, .. }) if name == "style.css"
        ));
        Ok(())
    }

    // A Sass entry loads the pack's other Sass entries: a partial in a
    // directory by its path from the entry, a sibling of that partial by
    // its name, a stylesheet by its path from the root of the zip, as a
    // load path is read, `..` collapsed, and a plain CSS entry, each by
    // `@use` or `meta.load-css()`, and the url() each holds still names an
    // entry. Falsification: compiling a Sass entry with no importer, as
    // before, fails it.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    #[test]
    fn a_sass_entry_loads_the_packs_sass_entries() -> Result<(), Box<dyn std::error::Error>> {
        let pack = AssetPack::new(
            zip_of(&[
                (
                    "packs/one/table.scss",
                    b"@use \"sass:meta\";\n@use \"../../styles/colours\" as c;\n\
                      @use \"styles/plain\";\n\
                      .a { color: c.$ink; background: url(\"static/a.png\"); }\n\
                      @include meta.load-css(\"part\");\n",
                ),
                ("packs/one/_part.scss", b".b { color: blue; }\n"),
                (
                    "styles/_colours.scss",
                    b"@use \"shade\";\n$ink: shade.$dark;\n",
                ),
                ("styles/_shade.scss", b"$dark: #123456;\n"),
                ("styles/plain.css", b".c { color: red; }\n"),
                ("static/a.png", b"png"),
            ])?,
            "packs/one/table.scss",
        )?;
        let data = pack.data();
        for wanted in [".a{", "#123456", ".b{", ".c{"] {
            assert!(data.contains(wanted), "expected {wanted} in {data}");
        }
        assert!(!data.contains("static/a.png"), "{data}");
        Ok(())
    }

    // A `.sass` entry, its name in any case, as the pack's stylesheet or
    // `@import`-ed by a CSS one, is read as the indented syntax and a
    // `.scss` entry as SCSS. Falsification: compiling every Sass entry as
    // SCSS, as before, refuses the `.sass` ones ("top-level declarations
    // aren't allowed"); compiling every one as the indented syntax refuses
    // the `.scss` one; `has_suffix` matching case refuses `TABLE.SASS`.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    #[test]
    fn a_sass_entry_is_read_by_its_syntax() -> Result<(), Box<dyn std::error::Error>> {
        let indented = &b"$ink: #123456\n.a\n  color: $ink\n  .b\n    color: blue\n"[..];
        let scss = &b"$ink: #654321;\n.c { color: $ink; .d { color: red; } }\n"[..];
        for name in ["table.sass", "TABLE.SASS"] {
            let pack = AssetPack::new(zip_of(&[(name, indented)])?, name)?;
            let data = pack.data();
            for wanted in [".a{color:#123456}", ".a .b{color:#00f}"] {
                assert!(data.contains(wanted), "{name}: expected {wanted} in {data}");
            }
        }
        let pack = AssetPack::new(zip_of(&[("table.scss", scss)])?, "table.scss")?;
        let data = pack.data();
        for wanted in [".c{color:#654321}", ".c .d{color:red}"] {
            assert!(data.contains(wanted), "expected {wanted} in {data}");
        }
        let pack = AssetPack::new(
            zip_of(&[
                (
                    "table.css",
                    b"@import \"part.sass\";\n.e { color: green; }\n",
                ),
                ("part.sass", indented),
            ])?,
            "table.css",
        )?;
        let data = pack.data();
        for wanted in [".a{color:#123456}", ".e{color:green}"] {
            assert!(data.contains(wanted), "expected {wanted} in {data}");
        }
        Ok(())
    }

    // A Sass load that climbs above the root of the zip, or names no entry,
    // is refused, and a url() in a loaded partial is held to the same rule
    // as one in the entry. Falsification: `joined` keeping a `..` past the
    // root, or the partial's CSS escaping the URL pass, fails it.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    #[test]
    fn a_sass_load_stays_in_the_pack() -> Result<(), Box<dyn std::error::Error>> {
        for entry in [&b"@use \"../outside\";\n"[..], b"@use \"missing\";\n"] {
            let result = AssetPack::new(
                zip_of(&[("table.scss", entry), ("outside.scss", b"")])?,
                "table.scss",
            );
            assert!(
                matches!(result, Err(Error::CantParseSass(_))),
                "{:?}",
                result.map(|pack| pack.data().to_string())
            );
        }
        let result = AssetPack::new(
            zip_of(&[
                ("table.scss", b"@use \"part\";\n"),
                (
                    "_part.scss",
                    b".a { background: url(\"https://example.com/x.png\"); }\n",
                ),
            ])?,
            "table.scss",
        );
        assert!(
            matches!(&result, Err(Error::UnresolvedUrl(url)) if url == "https://example.com/x.png"),
            "{:?}",
            result.map(|pack| pack.data().to_string())
        );
        Ok(())
    }

    // The CSS a Sass compile makes is counted against MAX_UNPACKED_BYTES
    // with the entries read, since it can be far more than they are: a
    // short loop, a partial sasso reads once however often it is
    // `@import`-ed, and a chain of partials each `@import`-ing the next
    // twice, whose copies double at each step, are each refused, each
    // reading little but making more than the limit. Falsification:
    // `stylesheet_source` not counting the CSS it compiles accepts all
    // three.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    #[test]
    fn caps_the_css_a_sass_compile_makes() -> Result<(), Box<dyn std::error::Error>> {
        let limit = usize::try_from(MAX_UNPACKED_BYTES)?;
        let line = "x".repeat(1024);
        let looped = format!(
            "@for $i from 1 through {} {{ .a#{{$i}} {{ content: \"{line}\"; }} }}\n",
            limit / line.len() + 1
        );
        let leaf = format!("/* {} */\n", "x".repeat(limit / 8));
        let repeated = "@import \"leaf\";\n".repeat(9);
        let mut chain: Vec<(String, Vec<u8>)> = (1..4)
            .map(|i| {
                (
                    format!("_s{i}.scss"),
                    format!("@import \"s{0}\";\n@import \"s{0}\";\n", i + 1).into_bytes(),
                )
            })
            .collect();
        chain.push(("_s4.scss".to_string(), leaf.clone().into_bytes()));
        chain.push(("table.scss".to_string(), b"@import \"s1\";\n".to_vec()));
        let chain: Vec<(&str, &[u8])> = chain
            .iter()
            .map(|(name, sass)| (name.as_str(), sass.as_slice()))
            .collect();
        for entries in [
            vec![("table.scss", looped.as_bytes())],
            vec![
                ("table.scss", repeated.as_bytes()),
                ("_leaf.scss", leaf.as_bytes()),
            ],
            chain,
        ] {
            let result = AssetPack::new(zip_of(&entries)?, "table.scss");
            assert!(
                matches!(result, Err(Error::UnpackedTooLarge { .. })),
                "{:?}",
                result.map(|pack| pack.data().len())
            );
        }
        Ok(())
    }

    // A Sass entry is counted as the CSS it compiles to, in place of its
    // own source: a compact entry within MAX_ENTRY_BYTES whose expanded CSS
    // is within MAX_UNPACKED_BYTES, but not with the source beside it, is
    // accepted, as the same rules in a CSS entry are. Falsification:
    // `stylesheet_source` counting the entry's source as well as its CSS
    // refuses it as UnpackedTooLarge.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    #[test]
    fn a_sass_entry_is_counted_as_its_css_alone() -> Result<(), Box<dyn std::error::Error>> {
        use std::fmt::Write;

        const RULES: usize = 220_000;
        let mut sass = String::with_capacity(RULES * 16);
        for i in 0..RULES {
            write!(sass, ".r{i:07}{{c:red}}")?;
        }
        let source = u64::try_from(sass.len())?;
        let css = u64::try_from(sasso::compile(&sass, &sasso::Options::default())?.len())?;
        assert!(source <= MAX_ENTRY_BYTES, "{source}");
        assert!(css <= MAX_UNPACKED_BYTES, "{css}");
        assert!(source + css > MAX_UNPACKED_BYTES, "{source} + {css}");
        let pack = AssetPack::new(zip_of(&[("table.scss", sass.as_bytes())])?, "table.scss")?;
        let last = format!(".r{:07}{{c:red}}", RULES - 1);
        assert!(pack.data().contains(&last), "{last}");
        Ok(())
    }

    // A partial a Sass entry loads is read under the entry limits, and the
    // limit is reported as itself. Falsification: the importer reading the
    // zip past `Builder::entry`, or reporting only Sass's error, fails it.
    #[cfg(all(feature = "sasso", not(target_arch = "wasm32")))]
    #[test]
    fn a_loaded_partial_is_read_under_the_limits() -> Result<(), Box<dyn std::error::Error>> {
        let big = vec![b' '; usize::try_from(MAX_ENTRY_BYTES)? + 1];
        let result = AssetPack::new(
            zip_of(&[("table.scss", b"@use \"big\";\n"), ("_big.scss", &big)])?,
            "table.scss",
        );
        assert!(matches!(
            result,
            Err(Error::EntryTooLarge { name, .. }) if name == "_big.scss"
        ));
        Ok(())
    }
}
