//! Lightweight markdown for the detail pane (`Item::detail`): `#` headings,
//! `-`/`*` bullets, `1.` numbered items, `` `code` ``, fenced code blocks
//! (closed by a fence at least as long as the opening one),
//! `> quotes`, `---` rules, `**bold**` and `*italic*`. Line breaks inside a
//! paragraph are kept (script output is often line-oriented).

#[derive(Clone, Debug, PartialEq)]
pub enum Span {
    Text(String),
    Code(String),
    Bold(String),
    Italic(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Heading(u8, Vec<Span>),
    Paragraph(Vec<Span>),
    /// Bullet text; `Some(n)` for a numbered item.
    Bullet(Option<u32>, Vec<Span>),
    Code(String),
    Quote(Vec<Span>),
    Rule,
}

pub fn parse(src: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let flush = |para: &mut Vec<String>, out: &mut Vec<Block>| {
        if !para.is_empty() {
            out.push(Block::Paragraph(inline(&para.join("\n"))));
            para.clear();
        }
    };
    let mut lines = src.lines().peekable();
    while let Some(raw) = lines.next() {
        let line = raw.trim_end();
        let t = line.trim_start();
        if t.starts_with("```") {
            flush(&mut para, &mut out);
            // The closing fence must be at least as long as the opening one
            // (and carry no info string), so output containing ``` can be
            // wrapped in a longer fence.
            let open = t.chars().take_while(|&c| c == '`').count();
            let mut code = Vec::new();
            for l in lines.by_ref() {
                let lt = l.trim();
                if lt.len() >= open && lt.chars().all(|c| c == '`') {
                    break;
                }
                code.push(l.trim_end());
            }
            out.push(Block::Code(code.join("\n")));
            continue;
        }
        if t.is_empty() {
            flush(&mut para, &mut out);
            continue;
        }
        if t.len() >= 3 && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '*') || t.chars().all(|c| c == '_')) {
            flush(&mut para, &mut out);
            out.push(Block::Rule);
            continue;
        }
        let hashes = t.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
            flush(&mut para, &mut out);
            out.push(Block::Heading(hashes as u8, inline(t[hashes..].trim())));
            continue;
        }
        if let Some(rest) = t
            .strip_prefix("- ")
            .or_else(|| t.strip_prefix("* "))
            .or_else(|| t.strip_prefix("+ "))
        {
            flush(&mut para, &mut out);
            out.push(Block::Bullet(None, inline(rest.trim())));
            continue;
        }
        if let Some(dot) = t.find(". ") {
            if dot > 0 && dot <= 3 && t[..dot].chars().all(|c| c.is_ascii_digit()) {
                flush(&mut para, &mut out);
                let n = t[..dot].parse().unwrap_or(1);
                out.push(Block::Bullet(Some(n), inline(t[dot + 2..].trim())));
                continue;
            }
        }
        if let Some(rest) = t.strip_prefix('>') {
            flush(&mut para, &mut out);
            out.push(Block::Quote(inline(rest.trim())));
            continue;
        }
        para.push(t.to_string());
    }
    flush(&mut para, &mut out);
    out
}

/// Inline spans: `code`, **bold**, *italic* / _italic_. Unclosed markers are literal.
pub fn inline(s: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let mut text = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    let find = |from: usize, pat: &[char]| -> Option<usize> {
        let mut k = from;
        while k + pat.len() <= chars.len() {
            if chars[k..k + pat.len()] == *pat {
                return Some(k);
            }
            k += 1;
        }
        None
    };
    while i < chars.len() {
        let c = chars[i];
        let (open, ctor): (&[char], fn(String) -> Span) = match c {
            '`' => (&['`'], Span::Code),
            '*' if chars.get(i + 1) == Some(&'*') => (&['*', '*'], Span::Bold),
            '*' | '_' if chars.get(i + 1).is_some_and(|n| !n.is_whitespace()) => {
                if c == '*' {
                    (&['*'], Span::Italic)
                } else {
                    (&['_'], Span::Italic)
                }
            }
            _ => {
                text.push(c);
                i += 1;
                continue;
            }
        };
        let start = i + open.len();
        match find(start, open) {
            Some(end) if end > start => {
                if !text.is_empty() {
                    out.push(Span::Text(std::mem::take(&mut text)));
                }
                out.push(ctor(chars[start..end].iter().collect()));
                i = end + open.len();
            }
            _ => {
                text.push(c);
                i += 1;
            }
        }
    }
    if !text.is_empty() {
        out.push(Span::Text(text));
    }
    out
}

/// Plain text of a span list (for measuring/accessibility).
pub fn plain(spans: &[Span]) -> String {
    spans
        .iter()
        .map(|s| match s {
            Span::Text(t) | Span::Code(t) | Span::Bold(t) | Span::Italic(t) => t.as_str(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Span {
        Span::Text(s.into())
    }

    #[test]
    fn blocks() {
        let md = "# Title\nSome text\nmore\n\n- one\n* two\n1. first\n> quote\n---\n```\nlet x = 1;\n```";
        let b = parse(md);
        assert_eq!(b[0], Block::Heading(1, vec![t("Title")]));
        assert_eq!(b[1], Block::Paragraph(vec![t("Some text\nmore")]));
        assert_eq!(b[2], Block::Bullet(None, vec![t("one")]));
        assert_eq!(b[3], Block::Bullet(None, vec![t("two")]));
        assert_eq!(b[4], Block::Bullet(Some(1), vec![t("first")]));
        assert_eq!(b[5], Block::Quote(vec![t("quote")]));
        assert_eq!(b[6], Block::Rule);
        assert_eq!(b[7], Block::Code("let x = 1;".into()));
        assert_eq!(b.len(), 8);
    }

    #[test]
    fn inline_spans() {
        assert_eq!(
            inline("run `ls -la` now **bold** and *it*"),
            vec![
                t("run "),
                Span::Code("ls -la".into()),
                t(" now "),
                Span::Bold("bold".into()),
                t(" and "),
                Span::Italic("it".into()),
            ]
        );
        assert_eq!(inline("a * b `unclosed"), vec![t("a * b `unclosed")]);
        assert_eq!(plain(&inline("x `y` z")), "x y z");
    }

    #[test]
    fn closing_fence_matches_opening_length() {
        let md = "````\nhas ``` inside\n```\nstill code\n````\nafter";
        let b = parse(md);
        assert_eq!(b[0], Block::Code("has ``` inside\n```\nstill code".into()));
        assert_eq!(b[1], Block::Paragraph(vec![t("after")]));
        // An info string after backticks is not a closing fence.
        let b = parse("```\n```rust\n```");
        assert_eq!(b, vec![Block::Code("```rust".into())]);
        // Longer closing fences close a shorter opening one.
        assert_eq!(parse("```\nx\n`````"), vec![Block::Code("x".into())]);
    }

    #[test]
    fn hash_without_space_is_text() {
        assert_eq!(parse("#hashtag"), vec![Block::Paragraph(vec![t("#hashtag")])]);
    }
}
