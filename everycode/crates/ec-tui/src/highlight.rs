//! A small highlighter for code in chat and file views: comments, strings,
//! numbers and keywords for the languages people mostly read. One table row
//! per language; anything unknown is drawn plain.

use crate::theme::Theme;
use ratatui::{style::Style, text::Span};

/// What a piece of a line is, and so its colour.
#[derive(Clone, Copy)]
enum Role {
    Plain,
    Comment,
    /// A string in which a backslash escapes.
    Text,
    /// A string in which it doesn't.
    Raw,
    Keyword,
    Number,
    Removed,
}
use Role::{Comment, Keyword, Number, Plain, Raw, Removed, Text};

struct Lang {
    names: &'static [&'static str],
    line_comment: &'static [&'static str],
    /// Comments and strings that may run over lines: opening, closing, role.
    spans: &'static [(&'static str, &'static str, Role)],
    /// Quotes of strings that end with their line.
    quotes: &'static str,
    /// Lines coloured whole by how they start.
    prefixes: &'static [(&'static str, Role)],
    keywords: &'static str,
}

const PLAIN: Lang = Lang {
    names: &[],
    line_comment: &[],
    spans: &[],
    quotes: "",
    prefixes: &[],
    keywords: "",
};
const BLOCK: (&str, &str, Role) = ("/*", "*/", Comment);
const TRIPLE: &[(&str, &str, Role)] = &[("\"\"\"", "\"\"\"", Text), ("'''", "'''", Text)];
/// Longer lines (minified files) are drawn plain.
const MAX_LINE: usize = 20_000;

/// Add a language as a row; names are fence labels and file extensions.
const LANGS: &[Lang] = &[
    Lang {
        names: &["rust", "rs"],
        line_comment: &["//"],
        spans: &[BLOCK, ("r#\"", "\"#", Raw)],
        quotes: "\"",
        keywords: "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while",
        ..PLAIN
    },
    Lang {
        names: &[
            "js",
            "jsx",
            "ts",
            "tsx",
            "javascript",
            "typescript",
            "mjs",
            "cjs",
            "mts",
            "cts",
        ],
        line_comment: &["//"],
        spans: &[BLOCK, ("`", "`", Text)],
        quotes: "\"'",
        keywords: "abstract any as async await boolean break case catch class const continue declare default delete do else enum export extends false finally for from function get if implements import in instanceof interface let new null number of private protected public readonly return set static string super switch this throw true try type typeof undefined var void while yield",
        ..PLAIN
    },
    Lang {
        names: &["py", "python", "pyi"],
        line_comment: &["#"],
        spans: TRIPLE,
        quotes: "\"'",
        keywords: "and as assert async await break class continue def del elif else except False finally for from global if import in is lambda None nonlocal not or pass raise return self True try while with yield",
        ..PLAIN
    },
    Lang {
        names: &["go", "golang"],
        line_comment: &["//"],
        spans: &[BLOCK, ("`", "`", Raw)],
        quotes: "\"'",
        keywords: "any bool break byte case chan const continue default defer else error fallthrough false for func go goto if import int interface map nil package range return select string struct switch true type var",
        ..PLAIN
    },
    Lang {
        names: &[
            "c", "h", "cpp", "c++", "cc", "hpp", "cxx", "objc", "proto", "java", "cs", "csharp",
            "c#", "kt", "kts", "kotlin", "swift", "dart", "zig", "scala", "gradle", "groovy",
        ],
        line_comment: &["//"],
        spans: &[BLOCK, ("\"\"\"", "\"\"\"", Text)],
        quotes: "\"'",
        keywords: "abstract as async auto await bool break case catch char class comptime const constexpr continue defer default delete do double else enum errdefer export extends extension extern false final float fn for func fun guard if implements import in include inline int interface internal is late let long namespace new nil null nullptr operator orelse override package private protected protocol public required return sealed short signed sizeof static string String struct super switch template this throw throws true try typedef typename union unsigned using val var virtual void volatile when where while with yield",
        ..PLAIN
    },
    Lang {
        names: &["php"],
        line_comment: &["//", "#"],
        spans: &[BLOCK],
        quotes: "\"'",
        keywords: "abstract as async auto await bool break case catch char class comptime const constexpr continue defer default delete do double else enum errdefer export extends extension extern false final float fn for func fun guard if implements import in include inline int interface internal is late let long namespace new nil null nullptr operator orelse override package private protected protocol public required return sealed short signed sizeof static string String struct super switch template this throw throws true try typedef typename union unsigned using val var virtual void volatile when where while with yield echo elseif endif foreach endforeach function global isset unset array trait use fn match readonly",
        ..PLAIN
    },
    Lang {
        names: &["sh", "bash", "zsh", "shell", "console", "fish"],
        line_comment: &["#"],
        quotes: "\"'",
        keywords: "case do done elif else esac exit export fi for function if in local return set then trap unset until while while for end begin switch",
        ..PLAIN
    },
    Lang {
        names: &["ruby", "rb", "elixir", "ex", "exs", "r", "perl", "pl"],
        line_comment: &["#"],
        quotes: "\"'",
        keywords: "alias and attr_accessor attr_reader begin break case class def defmodule defp do else elsif end ensure false for fn if in module next nil not or redo require rescue retry return self super then true undef unless until when while with yield use import my sub",
        ..PLAIN
    },
    Lang {
        names: &["toml"],
        line_comment: &["#"],
        spans: TRIPLE,
        quotes: "\"'",
        keywords: "true false",
        ..PLAIN
    },
    Lang {
        names: &["yaml", "yml", "ini", "conf", "properties", "env"],
        line_comment: &["#"],
        quotes: "\"'",
        keywords: "true false null yes no on off",
        ..PLAIN
    },
    Lang {
        names: &["dockerfile", "docker"],
        line_comment: &["#"],
        quotes: "\"'",
        keywords: "FROM RUN COPY ADD CMD ENTRYPOINT ENV WORKDIR ARG EXPOSE VOLUME USER LABEL HEALTHCHECK SHELL STOPSIGNAL ONBUILD AS",
        ..PLAIN
    },
    Lang {
        names: &["make", "makefile", "mk", "cmake", "justfile"],
        line_comment: &["#"],
        quotes: "\"'",
        keywords: "define endef ifeq ifneq ifdef ifndef else endif include export override",
        ..PLAIN
    },
    Lang {
        names: &["nix", "hcl", "tf", "terraform"],
        line_comment: &["#", "//"],
        spans: &[BLOCK],
        quotes: "\"",
        keywords: "true false null let in with inherit rec if then else resource variable module output provider data locals",
        ..PLAIN
    },
    Lang {
        names: &["json", "jsonc", "json5"],
        line_comment: &["//"],
        spans: &[BLOCK],
        quotes: "\"",
        keywords: "true false null",
        ..PLAIN
    },
    Lang {
        names: &["sql"],
        line_comment: &["--"],
        spans: &[BLOCK],
        quotes: "'\"",
        keywords: "ADD ALL ALTER AND AS ASC BEGIN BY CASE CHECK COMMIT CREATE DELETE DESC DISTINCT DROP ELSE END EXISTS FOREIGN FROM GROUP HAVING IN INDEX INNER INSERT INTO IS JOIN KEY LEFT LIKE LIMIT NOT NULL ON OR ORDER OUTER PRIMARY REFERENCES RETURNING RIGHT ROLLBACK SELECT SET TABLE THEN UNION UNIQUE UPDATE VALUES VIEW WHEN WHERE WITH add all alter and as asc begin by case check commit create delete desc distinct drop else end exists foreign from group having in index inner insert into is join key left like limit not null on or order outer primary references returning right rollback select set table then union unique update values view when where with",
        ..PLAIN
    },
    Lang {
        names: &["lua"],
        line_comment: &["--"],
        spans: &[("--[[", "]]", Comment), ("[[", "]]", Raw)],
        quotes: "\"'",
        keywords: "and break case class data deriving do else elseif end false for function if import in instance let local module nil not of or repeat return then true type until where while",
        ..PLAIN
    },
    Lang {
        names: &["hs", "haskell"],
        line_comment: &["--"],
        spans: &[("{-", "-}", Comment)],
        quotes: "\"",
        keywords: "and break case class data deriving do else elseif end false for function if import in instance let local module nil not of or repeat return then true type until where while",
        ..PLAIN
    },
    Lang {
        names: &["css"],
        spans: &[BLOCK],
        quotes: "\"'",
        ..PLAIN
    },
    Lang {
        names: &["scss", "sass", "less"],
        line_comment: &["//"],
        spans: &[BLOCK],
        quotes: "\"'",
        ..PLAIN
    },
    Lang {
        names: &["html", "htm", "xml", "svg", "vue", "svelte"],
        spans: &[("<!--", "-->", Comment)],
        quotes: "\"'",
        ..PLAIN
    },
    Lang {
        names: &["md", "markdown", "mdx"],
        spans: &[("```", "```", Raw), ("<!--", "-->", Comment)],
        quotes: "`",
        prefixes: &[("#", Keyword), (">", Comment)],
        ..PLAIN
    },
    Lang {
        names: &["diff", "patch"],
        prefixes: &[
            ("+++", Keyword),
            ("---", Keyword),
            ("diff ", Keyword),
            ("index ", Comment),
            ("@@", Number),
            ("+", Text),
            ("-", Removed),
            (" ", Plain),
        ],
        ..PLAIN
    },
];

/// Highlights line by line; remembers an open comment or string between lines.
pub struct Highlighter {
    lang: Option<&'static Lang>,
    open: Option<(&'static str, Role)>,
}

/// Where `close` ends in `s`.
fn closing(s: &str, close: &str, escapes: bool) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if !escaped && s[i..].starts_with(close) {
            return Some(i + close.len());
        }
        escaped = escapes && !escaped && c == '\\';
    }
    None
}

impl Highlighter {
    /// `name` is a fence label, a file extension, or a file name.
    pub fn new(name: &str) -> Self {
        let name = name.to_ascii_lowercase();
        let find = |name: &str| LANGS.iter().find(|l| l.names.contains(&name));
        Self {
            lang: find(&name).or_else(|| name.rsplit_once('.').and_then(|(_, e)| find(e))),
            open: None,
        }
    }

    pub fn for_path(path: &std::path::Path) -> Self {
        let name = path.extension().or(path.file_name());
        Self::new(&name.unwrap_or_default().to_string_lossy())
    }

    pub fn line(&mut self, text: &str, theme: &Theme, base: Style) -> Vec<Span<'static>> {
        let Some(lang) = self.lang.filter(|_| text.len() <= MAX_LINE) else {
            self.open = None;
            return vec![Span::styled(text.to_owned(), base)];
        };
        let paint = |role| match role {
            Plain => base,
            Comment => base.fg(theme.c(theme.dim)),
            Text | Raw => base.fg(theme.c(theme.green)),
            Keyword => base.fg(theme.c(theme.purple)),
            Number => base.fg(theme.c(theme.yellow)),
            Removed => base.fg(theme.c(theme.red)),
        };
        if self.open.is_none()
            && let Some((_, role)) = lang.prefixes.iter().find(|(p, _)| text.starts_with(p))
        {
            return vec![Span::styled(text.to_owned(), paint(*role))];
        }
        let mut out: Vec<Span<'static>> = Vec::new();
        let mut at = 0;
        while let Some(c) = text[at..].chars().next() {
            let rest = &text[at..];
            let before = text[..at].chars().next_back();
            let opens = lang.spans.iter().find(|(o, ..)| rest.starts_with(o));
            // A marker inside a word (`$#`, `http://`) starts no comment.
            let comment = |m: &&str| {
                rest.starts_with(*m)
                    && match *m {
                        "#" => before.is_none_or(|p| p.is_whitespace() || p == ';'),
                        "//" => before != Some(':'),
                        _ => true,
                    }
            };
            let (len, role) = if let Some((close, role)) = self.open {
                let end = closing(rest, close, matches!(role, Text));
                if end.is_some() {
                    self.open = None;
                }
                (end.unwrap_or(rest.len()), role)
            } else if let Some(&(open, close, role)) = opens {
                let end = closing(&rest[open.len()..], close, matches!(role, Text));
                if end.is_none() {
                    self.open = Some((close, role));
                }
                (end.map_or(rest.len(), |e| open.len() + e), role)
            } else if lang.line_comment.iter().any(comment) {
                (rest.len(), Comment)
            } else if lang.quotes.contains(c)
                // Not the quote in the character `'"'`.
                && !(c == '"' && before == Some('\'') && rest[1..].starts_with('\''))
            {
                match closing(&rest[1..], &rest[..1], true) {
                    Some(end) => (end + 1, Text),
                    // The apostrophe in `it's`.
                    None if c == '\'' && before.is_some_and(char::is_alphanumeric) => (1, Plain),
                    None => (rest.len(), Text),
                }
            } else if c.is_alphanumeric() || c == '_' {
                let len = rest
                    .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                let role = if c.is_ascii_digit() {
                    Number
                } else if lang.keywords.split(' ').any(|k| k == &rest[..len]) {
                    Keyword
                } else {
                    Plain
                };
                (len, role)
            } else {
                (c.len_utf8(), Plain)
            };
            let style = paint(role);
            match out.last_mut() {
                Some(last) if last.style == style => last.content.to_mut().push_str(&rest[..len]),
                _ => out.push(Span::styled(rest[..len].to_owned(), style)),
            }
            at += len;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_by_role_and_keeps_every_character() {
        let theme = Theme::new(true);
        let base = theme.fg();
        let role = |name: &str| match name {
            "k" => base.fg(theme.c(theme.purple)),
            "s" => base.fg(theme.c(theme.green)),
            "n" => base.fg(theme.c(theme.yellow)),
            "c" => base.fg(theme.c(theme.dim)),
            _ => base,
        };
        for (lang, line, piece, want) in [
            ("rust", "let x = 42; // set", "let", "k"),
            ("rust", "let x = 42; // set", "42", "n"),
            ("rust", "let x = 42; // set", "// set", "c"),
            ("rust", "letter", "letter", "-"),
            ("py", "s = 'a \\' b' + c", "'a \\' b'", "s"),
            ("sh", "echo \"open", "\"open", "s"),
            ("ts", "const u = \"http://x\"", "\"http://x\"", "s"),
            ("nope", "let x", "let x", "-"),
            ("src/main.rs", "let x", "let", "k"),
            ("rs", "a('\"'); // c", "// c", "c"),
            ("js", "f();//c", "//c", "c"),
            ("sh", "echo $# args", "# args", "-"),
            ("sh", "ls # all", "# all", "c"),
            ("yaml", "a: it's 1", "1", "n"),
            ("py", "s = f'it'", "'it'", "s"),
            ("scss", "a: url(http://x)", "x)", "-"),
            ("php", "$a = 1; # note", "# note", "c"),
            ("lua", "x = 1 --[[ a ]] y", "--[[ a ]]", "c"),
            ("md", "## Title 2", "## Title 2", "k"),
            ("diff", "+x = 1", "+x = 1", "s"),
            ("diff", " x = 1", " x = 1", "-"),
        ] {
            let spans = Highlighter::new(lang).line(line, &theme, base);
            let all: String = spans.iter().map(|s| s.content.as_ref()).collect();
            assert_eq!(all, line);
            assert!(
                spans
                    .iter()
                    .any(|s| s.content.contains(piece) && s.style == role(want)),
                "{lang} {line:?}: {piece:?} should be {want}: {spans:?}"
            );
        }
    }

    #[test]
    fn every_named_language_is_known() {
        let names = "rs py ts tsx js jsx go java kotlin swift c cpp cs rb php sh bash zsh fish sql \
                     json yaml toml html xml css scss dart zig lua dockerfile makefile markdown diff";
        for name in names.split_whitespace() {
            assert!(Highlighter::new(name).lang.is_some(), "{name}");
        }
    }

    #[test]
    fn strings_span_lines_and_huge_lines_stay_quick() {
        let theme = Theme::new(true);
        for (lang, open, close) in [
            ("py", "x = \"\"\"start", "end\"\"\" + 1"),
            ("js", "x = `start \\`", "end` + 1"),
            ("rs", "x = r#\"a \"b\"", "end\"# + 1"),
        ] {
            let mut h = Highlighter::new(lang);
            h.line(open, &theme, theme.fg());
            let spans = h.line(close, &theme, theme.fg());
            assert_eq!(spans[0].style, theme.green(), "{lang}: {spans:?}");
            assert_eq!(spans.last().unwrap().style, theme.yellow(), "{lang}");
        }
        for piece in ["a'b ", "x=1;/* ", "a\\'"] {
            let line = piece.repeat(500_000 / piece.len());
            let at = std::time::Instant::now();
            Highlighter::new("js").line(&line, &theme, theme.fg());
            assert!(at.elapsed().as_secs() < 2, "{piece:?}");
        }
    }

    #[test]
    fn block_comments_span_lines() {
        let theme = Theme::new(true);
        let mut h = Highlighter::new("rs");
        h.line("a /* start", &theme, theme.fg());
        let mid = h.line("still in", &theme, theme.fg());
        assert_eq!(mid[0].style, theme.dim());
        let end = h.line("end */ let", &theme, theme.fg());
        assert_eq!(end[0].content, "end */");
        assert_eq!(end.last().unwrap().style, theme.purple());
    }
}
