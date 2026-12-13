//! Validate CSS fetches against an already materialized, document-local
//! resource set. This never performs I/O or rewrites the authored DOM.
use cssparser::{ParseError, Parser, ParserInput, Token};
use std::collections::BTreeSet;
use url::Url;

#[derive(Default)]
pub struct AuthorFonts {
    pub declared: bool,
    pub embedded_fonts: BTreeSet<(&'static str, String)>,
}

pub fn validate(
    css: &str,
    base: &Url,
    font_urls: &BTreeSet<String>,
    inline_legacy: bool,
    author: &mut AuthorFonts,
) -> Result<(), String> {
    fn walk<'i>(
        p: &mut Parser<'i, '_>,
        base: &Url,
        urls: &BTreeSet<String>,
        inline_legacy: bool,
        author: &mut AuthorFonts,
        depth: u8,
    ) -> Result<(), ParseError<'i, ()>> {
        if depth > 64 {
            return Err(p.new_custom_error(()));
        }
        while let Ok(t) = p.next_including_whitespace_and_comments().cloned() {
            match &t {
                Token::AtKeyword(word) if word.eq_ignore_ascii_case("font-face") => {
                    author.declared = true;
                }
                Token::Ident(word)
                    if word.eq_ignore_ascii_case("font-family")
                        || word.eq_ignore_ascii_case("font") =>
                {
                    let checkpoint = p.state();
                    if p.expect_colon().is_ok() {
                        author.declared = true;
                    }
                    p.reset(&checkpoint);
                }
                _ => {}
            }
            let url = match t {
                Token::UnquotedUrl(u) => Some(u),
                Token::Function(ref name) if name.eq_ignore_ascii_case("url") => {
                    Some(p.parse_nested_block::<_, _, ()>(|arg| Ok(arg.expect_string_cloned()?))?)
                }
                Token::Function(ref name) if name.eq_ignore_ascii_case("local") => {
                    return Err(p.new_custom_error(()));
                }
                Token::AtKeyword(ref name) if name.eq_ignore_ascii_case("import") => {
                    return Err(p.new_custom_error(()));
                }
                Token::BadUrl(_) | Token::BadString(_) => return Err(p.new_custom_error(())),
                Token::Function(_)
                | Token::ParenthesisBlock
                | Token::SquareBracketBlock
                | Token::CurlyBracketBlock => {
                    p.parse_nested_block(|child| {
                        walk(child, base, urls, inline_legacy, author, depth + 1)
                    })?;
                    None
                }
                _ => None,
            };
            if let Some(raw) = url {
                if let Some((format, font)) = [
                    ("woff2", "data:font/woff2;base64,"),
                    ("ttf", "data:font/ttf;base64,"),
                ]
                .into_iter()
                .find_map(|(format, prefix)| raw.strip_prefix(prefix).map(|font| (format, font)))
                .filter(|_| inline_legacy)
                {
                    if font.is_empty()
                        || font.len() > 11_184_812
                        || author.embedded_fonts.len() >= 16
                    {
                        return Err(p.new_custom_error(()));
                    }
                    author.embedded_fonts.insert((format, font.to_owned()));
                    continue;
                }
                if raw.is_empty()
                    || raw.starts_with("//")
                    || !base.join(&raw).is_ok_and(|u| urls.contains(u.as_str()))
                {
                    return Err(p.new_custom_error(()));
                }
            }
        }
        Ok(())
    }
    let mut input = ParserInput::new(css);
    walk(
        &mut Parser::new(&mut input),
        base,
        font_urls,
        inline_legacy,
        author,
        0,
    )
    .map_err(|_| "undeclared resource or unsupported CSS resource".to_owned())
}

/// Obscura currently samples only the first CSS animation and ignores
/// transitions. Do not silently capture the first effect in an animation list,
/// or treat a transition after scripted mutation as a static value.
/// Inspect CSS tokens, not strings, comments, selectors, names, or URLs.
#[derive(Default)]
pub struct Motion {
    pub animation: bool,
    pub transition: bool,
    pub media: bool,
    pub unsupported: bool,
}

impl Motion {
    pub fn inspect(&mut self, css: &str) {
        // Escaped property names are decoded by cssparser.
        if !css.contains('\\')
            && !css.as_bytes().windows(4).any(|s| {
                s.eq_ignore_ascii_case(b"anim")
                    || s.eq_ignore_ascii_case(b"tran")
                    || s.eq_ignore_ascii_case(b"@med")
            })
        {
            return;
        }
        let mut input = ParserInput::new(css);
        if self.scan(&mut Parser::new(&mut input), 0).is_err() {
            self.unsupported = true;
        }
    }

    fn scan<'i>(&mut self, p: &mut Parser<'i, '_>, depth: u8) -> Result<(), ParseError<'i, ()>> {
        if depth > 64 {
            return Err(p.new_custom_error(()));
        }
        let mut start = true;
        loop {
            let pos = p.position();
            let Ok(token) = p.next().cloned() else {
                break;
            };
            match token {
                Token::CurlyBracketBlock => {
                    p.parse_nested_block(|child| self.scan(child, depth + 1))?;
                    start = true;
                    continue;
                }
                Token::Semicolon => {
                    start = true;
                    continue;
                }
                Token::AtKeyword(at) if at.eq_ignore_ascii_case("media") => self.media = true,
                Token::Ident(name) if start => {
                    let normalized = name.to_ascii_lowercase();
                    let plain = normalized.strip_prefix("-webkit-").unwrap_or(&normalized);
                    let anim = plain == "animation" || plain.starts_with("animation-");
                    let transition = plain == "transition" || plain.starts_with("transition-");
                    if anim || transition {
                        let state = p.state();
                        if p.try_parse(|p| p.expect_colon()).is_ok() {
                            let mut list = false;
                            let mut selector = false;
                            while let Ok(t) = p.next() {
                                match t {
                                    Token::CurlyBracketBlock => {
                                        selector = true;
                                        break;
                                    }
                                    Token::Semicolon => break,
                                    Token::Comma => list = true,
                                    _ => {}
                                }
                            }
                            if !selector {
                                self.animation |= anim;
                                self.transition |= transition;
                                self.unsupported |= anim
                                    && (list
                                        || p.slice_from(pos).contains('\\')
                                        || plain != normalized
                                        || matches!(
                                            plain,
                                            "animation-timeline" | "animation-range"
                                        ));
                            }
                        }
                        p.reset(&state);
                    }
                }
                _ => {}
            }
            start = false;
        }
        Ok(())
    }
}
