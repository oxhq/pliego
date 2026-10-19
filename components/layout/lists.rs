/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use style::counter_style::{CounterStyle, Symbol, SymbolsType};
use style::properties::longhands::list_style_type::computed_value::T as ListStyleType;
use style::values::computed::Image;
use style::values::generics::counters::Content;
use stylo_atoms::atom;

use crate::context::LayoutContext;
use crate::dom_traversal::{
    NodeAndStyleInfo, PseudoElementContentItem, generate_pseudo_element_content,
};
use crate::replaced::ReplacedContents;

/// <https://drafts.csswg.org/css-lists/#content-property>
pub(crate) fn make_marker<'dom>(
    context: &LayoutContext,
    info: &NodeAndStyleInfo<'dom>,
) -> Option<(NodeAndStyleInfo<'dom>, Vec<PseudoElementContentItem>)> {
    let marker_info =
        info.with_pseudo_element(context, style::selector_parser::PseudoElement::Marker)?;
    let style = &marker_info.style;
    let list_style = style.get_list();

    // https://drafts.csswg.org/css-lists/#marker-image
    let marker_image = || match &list_style.list_style_image {
        Image::Url(url) => Some(vec![
            PseudoElementContentItem::Replaced(ReplacedContents::from_image_url(
                marker_info.node,
                context,
                url,
            )?),
            PseudoElementContentItem::Text(" ".into()),
        ]),
        // XXX: Non-None image types unimplemented.
        Image::ImageSet(..)
        | Image::Gradient(..)
        | Image::Image(..)
        | Image::CrossFade(..)
        | Image::PaintWorklet(..)
        | Image::None => None,
        Image::LightDark(..) => unreachable!("light-dark() should be disabled"),
    };

    let content = match &marker_info.style.get_counters().content {
        Content::Items(_) => generate_pseudo_element_content(&marker_info, context),
        Content::None => return None,
        Content::Normal => marker_image().or_else(|| {
            Some(vec![PseudoElementContentItem::Text(marker_string(
                &list_style.list_style_type,
                info.list_item_ordinal.unwrap_or(1),
            )?)])
        })?,
    };

    Some((marker_info, content))
}

fn symbol_to_string(symbol: &Symbol) -> &str {
    match symbol {
        Symbol::String(string) => string,
        Symbol::Ident(ident) => &ident.0,
    }
}

/// <https://drafts.csswg.org/css-counter-styles-3/#generate-a-counter>
pub(crate) fn generate_counter_representation(counter_style: &CounterStyle) -> &str {
    // TODO: Most counter styles produce different results depending on the counter value.
    // Since we don't support counter properties yet, assume a value of 0 for now.
    match counter_style {
        CounterStyle::None | CounterStyle::String(_) => unreachable!("Invalid counter style"),
        CounterStyle::Name(name) => match name.0 {
            atom!("disc") => "\u{2022}",            /* "•" */
            atom!("circle") => "\u{25E6}",          /* "◦" */
            atom!("square") => "\u{25AA}",          /* "▪" */
            atom!("disclosure-open") => "\u{25BE}", /* "▾" */
            // TODO: Use U+25C2 "◂" depending on the direction.
            atom!("disclosure-closed") => "\u{25B8}", /* "▸" */
            atom!("decimal-leading-zero") => "00",
            atom!("arabic-indic") => "\u{660}", /* "٠" */
            atom!("bengali") => "\u{9E6}",      /* "০" */
            atom!("cambodian") | atom!("khmer") => "\u{17E0}", /* "០" */
            atom!("devanagari") => "\u{966}",   /* "०" */
            atom!("gujarati") => "\u{AE6}",     /* "૦" */
            atom!("gurmukhi") => "\u{A66}",     /* "੦" */
            atom!("kannada") => "\u{CE6}",      /* "೦" */
            atom!("lao") => "\u{ED0}",          /* "໐" */
            atom!("malayalam") => "\u{D66}",    /* "൦" */
            atom!("mongolian") => "\u{1810}",   /* "᠐" */
            atom!("myanmar") => "\u{1040}",     /* "၀" */
            atom!("oriya") => "\u{B66}",        /* "୦" */
            atom!("persian") => "\u{6F0}",      /* "۰" */
            atom!("tamil") => "\u{BE6}",        /* "௦" */
            atom!("telugu") => "\u{C66}",       /* "౦" */
            atom!("thai") => "\u{E50}",         /* "๐" */
            atom!("tibetan") => "\u{F20}",      /* "༠" */
            atom!("cjk-decimal")
            | atom!("cjk-earthly-branch")
            | atom!("cjk-heavenly-stem")
            | atom!("japanese-informal") => "\u{3007}", /* "〇" */
            atom!("korean-hangul-formal") => "\u{C601}", /* "영" */
            atom!("korean-hanja-informal")
            | atom!("korean-hanja-formal")
            | atom!("japanese-formal")
            | atom!("simp-chinese-informal")
            | atom!("simp-chinese-formal")
            | atom!("trad-chinese-informal")
            | atom!("trad-chinese-formal")
            | atom!("cjk-ideographic") => "\u{96F6}", /* "零" */
            // Fall back to decimal.
            _ => "0",
        },
        CounterStyle::Symbols { ty, symbols } => match ty {
            // For numeric, use the first symbol, which represents the value 0.
            SymbolsType::Numeric => {
                symbol_to_string(symbols.0.first().expect("symbols() should have symbols"))
            },
            // For cyclic, the first symbol represents the value 1. However, it loops back,
            // so the last symbol represents the value 0.
            SymbolsType::Cyclic => {
                symbol_to_string(symbols.0.last().expect("symbols() should have symbols"))
            },
            // For the others, the first symbol represents the value 1, and 0 is out of range.
            // Therefore, fall back to `decimal`.
            SymbolsType::Alphabetic | SymbolsType::Symbolic | SymbolsType::Fixed => "0",
        },
    }
}

/// <https://drafts.csswg.org/css-lists/#marker-string>
pub(crate) fn marker_string(list_style_type: &ListStyleType, value: i64) -> Option<String> {
    let suffix = match &list_style_type.0 {
        CounterStyle::None => return None,
        CounterStyle::String(string) => return Some(string.to_string()),
        CounterStyle::Name(name) => match name.0 {
            atom!("disc")
            | atom!("circle")
            | atom!("square")
            | atom!("disclosure-open")
            | atom!("disclosure-closed") => " ",
            atom!("hiragana")
            | atom!("hiragana-iroha")
            | atom!("katakana")
            | atom!("katakana-iroha")
            | atom!("cjk-decimal")
            | atom!("cjk-earthly-branch")
            | atom!("cjk-heavenly-stem")
            | atom!("japanese-informal")
            | atom!("japanese-formal")
            | atom!("simp-chinese-informal")
            | atom!("simp-chinese-formal")
            | atom!("trad-chinese-informal")
            | atom!("trad-chinese-formal")
            | atom!("cjk-ideographic") => "\u{3001}", /* "、" */
            atom!("korean-hangul-formal")
            | atom!("korean-hanja-informal")
            | atom!("korean-hanja-formal") => ", ",
            atom!("ethiopic-numeric") => "/ ",
            _ => ". ",
        },
        CounterStyle::Symbols { .. } => " ",
    };
    Some(counter_representation_at(&list_style_type.0, value) + suffix)
}

/// HTML's signed-integer parser accepts an initial digit sequence and ignores
/// trailing non-digits. Do not treat missing/invalid attributes as an explicit 0.
pub(crate) fn parse_html_list_integer(input: &str) -> Option<i32> {
    let input = input.trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
    let (negative, digits) = match input.as_bytes().first()? {
        b'-' => (true, &input[1..]),
        b'+' => (false, &input[1..]),
        _ => (false, input),
    };
    let mut value = 0i64;
    let mut count = 0;
    for digit in digits.bytes().take_while(u8::is_ascii_digit) {
        value = value
            .checked_mul(10)?
            .checked_add(i64::from(digit - b'0'))?;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    i32::try_from(if negative { -value } else { value }).ok()
}

/// Per-list construction state. The ordinal is attached to the real layout
/// marker, so visual glyphs and accessibility labels share the same authority.
pub(crate) struct HtmlListCounter {
    next: i64,
    step: i64,
}

impl HtmlListCounter {
    pub(crate) fn new(start: Option<i32>, reversed: bool, count: usize) -> Self {
        Self {
            next: start.map(i64::from).unwrap_or_else(|| {
                if reversed {
                    i64::try_from(count).unwrap_or(i64::MAX)
                } else {
                    1
                }
            }),
            step: if reversed { -1 } else { 1 },
        }
    }

    pub(crate) fn next(&mut self, explicit: Option<i32>) -> i64 {
        let current = explicit.map(i64::from).unwrap_or(self.next);
        self.next = current.saturating_add(self.step);
        current
    }
}

fn counter_representation_at(style: &CounterStyle, value: i64) -> String {
    if let CounterStyle::Name(name) = style {
        match name.0.as_ref() {
            "decimal" => return value.to_string(),
            "decimal-leading-zero" => {
                return if value < 0 {
                    format!("-{:02}", value.unsigned_abs())
                } else {
                    format!("{value:02}")
                };
            },
            "lower-alpha" | "lower-latin" | "upper-alpha" | "upper-latin" if value > 0 => {
                let upper = name.0.as_ref().starts_with("upper");
                let mut remaining = value as u64;
                let mut result = Vec::new();
                while remaining > 0 {
                    remaining -= 1;
                    result.push((if upper { b'A' } else { b'a' }) + (remaining % 26) as u8);
                    remaining /= 26;
                }
                result.reverse();
                return String::from_utf8(result).expect("alphabetic ASCII");
            },
            "lower-roman" | "upper-roman" if (1..=3999).contains(&value) => {
                let mut remaining = value;
                let mut result = String::new();
                for (number, letters) in [
                    (1000, "M"),
                    (900, "CM"),
                    (500, "D"),
                    (400, "CD"),
                    (100, "C"),
                    (90, "XC"),
                    (50, "L"),
                    (40, "XL"),
                    (10, "X"),
                    (9, "IX"),
                    (5, "V"),
                    (4, "IV"),
                    (1, "I"),
                ] {
                    while remaining >= number {
                        result.push_str(letters);
                        remaining -= number;
                    }
                }
                return if name.0.as_ref() == "lower-roman" {
                    result.to_ascii_lowercase()
                } else {
                    result
                };
            },
            "lower-alpha" | "lower-latin" | "upper-alpha" | "upper-latin" | "lower-roman"
            | "upper-roman" => return value.to_string(),
            _ => {},
        }
    }
    // Preserve existing nonnumeric/custom counter behavior until those styles
    // have their own value-aware implementation; these are not UA2 support.
    generate_counter_representation(style).to_string()
}

#[cfg(test)]
mod ordinal_tests {
    use super::*;

    #[test]
    fn html_integer_presence_and_signed_bounds() {
        for (input, expected) in [
            (" -3tail", Some(-3)),
            ("+0", Some(0)),
            ("-2147483648", Some(i32::MIN)),
            ("2147483648", None),
            ("", None),
            ("+x", None),
            ("\u{a0}3", None),
        ] {
            assert_eq!(parse_html_list_integer(input), expected);
        }
    }

    #[test]
    fn ordinary_start_reversed_and_value_reset() {
        let mut normal = HtmlListCounter::new(None, false, 3);
        assert_eq!(
            [normal.next(None), normal.next(None), normal.next(None)],
            [1, 2, 3]
        );
        let mut reversed = HtmlListCounter::new(None, true, 3);
        assert_eq!(
            [
                reversed.next(None),
                reversed.next(Some(7)),
                reversed.next(None)
            ],
            [3, 7, 6]
        );
        let mut start = HtmlListCounter::new(Some(-2), false, 3);
        assert_eq!(
            [start.next(None), start.next(Some(0)), start.next(None)],
            [-2, 0, 1]
        );
    }
}
