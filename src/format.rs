//! Pretty-printing of JSON and XML cell values for the cell popup.
//! Both work on the text: only whitespace between tokens or tags changes, so numbers, key
//! order and everything inside strings, attributes, comments and CDATA stay as they were.

/// The value laid out on several lines, with "json" or "xml"; `None` when it is neither.
pub fn pretty(s: &str) -> Option<(&'static str, String)> {
    json(s)
        .map(|j| ("json", j))
        .or_else(|| xml(s).map(|x| ("xml", x)))
}

/// A JSON object or array, 2-space indent. `None` when the text is not valid JSON.
pub fn json(s: &str) -> Option<String> {
    let t = s.trim();
    if !t.starts_with(['{', '[']) {
        return None;
    }
    serde_json::from_str::<serde::de::IgnoredAny>(t).ok()?;
    let mut out = String::with_capacity(t.len() * 2);
    let mut depth = 0usize;
    let mut chars = t.chars().peekable();
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    };
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push(c);
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '{' | '[' => {
                out.push(c);
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
                if let Some(close) = chars.next_if(|&n| n == '}' || n == ']') {
                    out.push(close);
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth -= 1;
                newline(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                newline(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    Some(out)
}

#[derive(Clone, Copy, PartialEq)]
enum Tok<'a> {
    Open(&'a str),
    Close(&'a str),
    /// Self-closing tag, comment, processing instruction, declaration, doctype.
    Single,
    /// Character data or CDATA: kept inline, only inside an element with no child elements.
    Text,
}

fn tag_name(t: &str) -> &str {
    let end = t.find(|c: char| c.is_whitespace() || c == '/' || c == '>');
    &t[..end.unwrap_or(t.len())]
}

/// Splits XML into tokens with their text. `None` on an unterminated tag.
fn xml_tokens(s: &str) -> Option<Vec<(Tok<'_>, &str)>> {
    let mut toks = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if !rest.starts_with('<') {
            let end = rest.find('<').unwrap_or(rest.len());
            toks.push((Tok::Text, &rest[..end]));
            i += end;
            continue;
        }
        let (tok, len) = if let Some(r) = rest.strip_prefix("<!--") {
            (Tok::Single, 4 + r.find("-->")? + 3)
        } else if let Some(r) = rest.strip_prefix("<![CDATA[") {
            (Tok::Text, 9 + r.find("]]>")? + 3)
        } else if rest.starts_with("<?") {
            (Tok::Single, rest.find("?>")? + 2)
        } else {
            // A tag or doctype: the first '>' outside quotes and outside a doctype's [...].
            let (mut quote, mut bracket, mut end) = (None, 0, None);
            for (j, c) in rest.char_indices().skip(1) {
                match (quote, c) {
                    (Some(q), c) if c == q => quote = None,
                    (Some(_), _) => {}
                    (None, '"' | '\'') => quote = Some(c),
                    (None, '[') => bracket += 1,
                    (None, ']') => bracket -= 1,
                    (None, '>') if bracket <= 0 => {
                        end = Some(j + 1);
                        break;
                    }
                    _ => {}
                }
            }
            let end = end?;
            let tag = &rest[..end];
            let tok = if tag.starts_with("<!") || tag.ends_with("/>") {
                Tok::Single
            } else if let Some(t) = tag.strip_prefix("</") {
                Tok::Close(tag_name(t))
            } else {
                Tok::Open(tag_name(&tag[1..]))
            };
            (tok, end)
        };
        toks.push((tok, &rest[..len]));
        i += len;
    }
    Some(toks)
}

/// An XML value, 2 spaces per level, one element per line, text-only elements on one line.
/// Whitespace-only text between tags is replaced by the indentation. `None` when the text
/// is not a `<...>` value, the tags do not balance, or text sits next to child elements
/// (mixed content, which indenting would change).
pub fn xml(s: &str) -> Option<String> {
    let t = s.trim();
    if !t.starts_with('<') {
        return None;
    }
    let toks = xml_tokens(t)?;
    let blank = |s: &str| s.chars().all(char::is_whitespace);
    let mut lines: Vec<String> = Vec::new();
    let mut stack: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let (tok, text) = toks[i];
        let indent = "  ".repeat(stack.len());
        match tok {
            Tok::Open(name) => {
                // Text-only element: open, inline text and CDATA, its close, on one line.
                let mut j = i + 1;
                while j < toks.len() && toks[j].0 == Tok::Text {
                    j += 1;
                }
                if toks.get(j).is_some_and(|&(t, _)| t == Tok::Close(name)) {
                    let line: String = toks[i..=j].iter().map(|&(_, s)| s).collect();
                    lines.push(indent + &line);
                    i = j;
                } else {
                    lines.push(indent + text);
                    stack.push(name);
                }
            }
            Tok::Close(name) => {
                if stack.pop() != Some(name) {
                    return None;
                }
                lines.push("  ".repeat(stack.len()) + text);
            }
            Tok::Single => lines.push(indent + text),
            Tok::Text if blank(text) => {}
            Tok::Text => return None,
        }
        i += 1;
    }
    (stack.is_empty() && lines.len() > 1).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn squash(s: &str) -> String {
        s.chars().filter(|c| !c.is_whitespace()).collect()
    }

    #[track_caller]
    fn json_ok(input: &str, want: &str) {
        let got = json(input).expect("formatted");
        assert_eq!(got, want);
        assert_eq!(squash(&got), squash(input));
    }

    #[test]
    fn json_nested() {
        json_ok(
            r#"{"b":[1,2,{"c":null}],"a":{}}"#,
            "{\n  \"b\": [\n    1,\n    2,\n    {\n      \"c\": null\n    }\n  ],\n  \"a\": {}\n}",
        );
        json_ok(" [ ] ", "[]");
        json_ok("{ }", "{}");
        json_ok("[[],{}]", "[\n  [],\n  {}\n]");
    }

    #[test]
    fn json_strings_kept() {
        let s = r#"{"k {[,:]}": "a \"q\" \\ {x}, y: [1]  two  spaces\u00e9"}"#;
        let got = json(s).unwrap();
        assert_eq!(
            got,
            "{\n  \"k {[,:]}\": \"a \\\"q\\\" \\\\ {x}, y: [1]  two  spaces\\u00e9\"\n}"
        );
    }

    #[test]
    fn json_numbers_verbatim() {
        let s = "[1.0, 123456789012345678901234567890, -0.000, 1e999, 1.5E+3]";
        json_ok(
            s,
            "[\n  1.0,\n  123456789012345678901234567890,\n  -0.000,\n  1e999,\n  1.5E+3\n]",
        );
    }

    #[test]
    fn json_not_formatted() {
        for s in [
            r#"{"a":1"#,
            "{a:1}",
            "[1,]",
            "42",
            r#""s""#,
            "{} x",
            "",
            "NULL",
        ] {
            assert_eq!(json(s), None, "{s}");
        }
    }

    #[track_caller]
    fn xml_ok(input: &str, want: &str) {
        let got = xml(input).expect("formatted");
        assert_eq!(got, want);
        assert_eq!(squash(&got), squash(input));
    }

    #[test]
    fn xml_nesting() {
        xml_ok(
            r#"<r><a x="1">t</a><b/><c><d>u v</d></c><e></e></r>"#,
            "<r>\n  <a x=\"1\">t</a>\n  <b/>\n  <c>\n    <d>u v</d>\n  </c>\n  <e></e>\n</r>",
        );
        // Existing indentation is replaced.
        xml_ok("<r>\n\t<a/>\n</r>", "<r>\n  <a/>\n</r>");
    }

    #[test]
    fn xml_attributes_with_gt() {
        xml_ok(
            r#"<r a="x>y" b='</r>'><c d="/>"/></r>"#,
            "<r a=\"x>y\" b='</r>'>\n  <c d=\"/>\"/>\n</r>",
        );
    }

    #[test]
    fn xml_specials_untouched() {
        xml_ok(
            "<?xml version=\"1.0\"?><!DOCTYPE r [<!ENTITY e \"x\">]><r><!-- a <b> c --><d><![CDATA[ <x> & ]]></d><?pi do it?></r>",
            "<?xml version=\"1.0\"?>\n<!DOCTYPE r [<!ENTITY e \"x\">]>\n<r>\n  <!-- a <b> c -->\n  <d><![CDATA[ <x> & ]]></d>\n  <?pi do it?>\n</r>",
        );
        // Whitespace inside a text-only element is data: kept.
        xml_ok("<r><a> t </a></r>", "<r>\n  <a> t </a>\n</r>");
    }

    #[test]
    fn xml_raw_when_unsure() {
        for s in [
            "<r><a></r>",
            "<r></a>",
            "<r>",
            "<r>text<b/></r>",
            "<r><a/>tail</r>",
            "<r a=\"1></r>",
            "<!-- open",
            "<a/>",
            "x<a/>",
            "plain",
        ] {
            assert_eq!(xml(s), None, "{s}");
        }
    }

    #[test]
    fn pretty_picks_kind() {
        assert_eq!(pretty("[1]").unwrap().0, "json");
        assert_eq!(pretty("<a><b/></a>").unwrap().0, "xml");
        assert_eq!(pretty("hello"), None);
    }
}
