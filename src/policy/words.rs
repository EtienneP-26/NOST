//! Values of shell words: a known literal, or unknown.

use brush_parser::ParserOptions;
use brush_parser::word::{
    Parameter, ParameterExpr, TildeExpr, WordPiece, WordPieceWithSource, parse, parse_heredoc,
};

/// The value of a word after quote removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Val {
    Literal(String),
    Unknown,
}

/// Why a command is not allowed in `limited` mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub rule: String,
    pub reason: String,
}

impl Refusal {
    /// Build a refusal from the name of the rule and the explanation.
    pub fn new(rule: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            rule: rule.into(),
            reason: reason.into(),
        }
    }
}

/// What the pieces of one word add up to.
#[derive(Default)]
struct Word<'a> {
    home: &'a str,
    cwd: &'a str,
    text: String,
    /// The unquoted characters, with `q` standing for anything quoted or expanded.
    bare: String,
    unknown: bool,
    scripts: Vec<String>,
}

/// The value of `word`; `~`, `$HOME` and `$PWD` are resolved.
pub fn value(word: &str, home: &str, cwd: &str) -> Result<Val, Refusal> {
    let out = scan(word, home, cwd)?;
    let braces = has_braces(&out.bare);
    if braces && (out.text.contains('/') || out.text.contains("..")) {
        return Err(Refusal::new(
            "braces",
            "braces in a path cannot be analysed",
        ));
    }
    let flag_glob = out.text.starts_with('-') && has_glob(&out.bare);
    // zsh replaces `=cmd` with the path of the command.
    let equals = out.bare.len() > 1 && out.bare.starts_with('=');
    Ok(if out.unknown || braces || flag_glob || equals {
        Val::Unknown
    } else {
        Val::Literal(out.text)
    })
}

/// The scripts of the `$(...)` and backticks of a word, to be checked in turn.
pub fn substitutions(word: &str) -> Result<Vec<String>, Refusal> {
    Ok(scan(word, "", "")?.scripts)
}

/// The scripts run by the expansion of a here-document with an unquoted delimiter.
pub fn heredoc_substitutions(body: &str) -> Result<Vec<String>, Refusal> {
    let pieces = parse_heredoc(body, &ParserOptions::default()).map_err(|_| unparsable())?;
    let mut out = Word::default();
    quoted(&mut out, &pieces)?;
    Ok(out.scripts)
}

/// Whether the word has an unquoted glob or brace expansion.
pub fn unquoted_glob(word: &str) -> Result<bool, Refusal> {
    let bare = scan(word, "", "")?.bare;
    Ok(has_glob(&bare) || has_braces(&bare))
}

/// The refusal of a word the parser does not understand.
fn unparsable() -> Refusal {
    Refusal::new("parse", "a word cannot be parsed")
}

/// Walk every piece of `word`.
fn scan<'a>(word: &str, home: &'a str, cwd: &'a str) -> Result<Word<'a>, Refusal> {
    let pieces = parse(word, &ParserOptions::default()).map_err(|_| unparsable())?;
    let mut out = Word {
        home,
        cwd,
        ..Word::default()
    };
    for p in &pieces {
        unquoted(&mut out, p)?;
    }
    out.unknown |= live_dollar(&out.bare);
    Ok(out)
}

/// Add a piece found outside quotes.
fn unquoted(out: &mut Word, p: &WordPieceWithSource) -> Result<(), Refusal> {
    match &p.piece {
        WordPiece::Text(t) => return bare_text(out, t),
        WordPiece::SingleQuotedText(t) => out.text.push_str(t),
        WordPiece::EscapeSequence(e) => escaped(out, e),
        WordPiece::DoubleQuotedSequence(inner) => quoted(out, inner)?,
        WordPiece::GettextDoubleQuotedSequence(inner) => {
            out.unknown = true;
            quoted(out, inner)?;
        }
        WordPiece::AnsiCQuotedText(_) => out.unknown = true,
        WordPiece::TildeExpansion(t) => tilde(out, t),
        _ => expansion(out, p)?,
    }
    out.bare.push('q');
    Ok(())
}

/// Add plain unquoted text.
fn bare_text(out: &mut Word, t: &str) -> Result<(), Refusal> {
    // zsh runs code from glob qualifiers such as `*(e:...:)`.
    if t.contains('(') {
        return Err(Refusal::new("glob", "an unquoted '(' in a word"));
    }
    out.unknown |= t.contains("=~") || t.contains(":~");
    out.text.push_str(t);
    out.bare.push_str(t);
    Ok(())
}

/// Whether a `$` left as text may still expand, as in the `$=name` of zsh.
fn live_dollar(shadow: &str) -> bool {
    let mut after = shadow.split('$').skip(1);
    after.any(|s| !s.is_empty() && !s.starts_with(char::is_whitespace))
}

/// Add the character after a backslash; a continued line adds nothing.
fn escaped(out: &mut Word, sequence: &str) {
    let c = sequence.strip_prefix('\\').unwrap_or(sequence);
    if c != "\n" {
        out.text.push_str(c);
    }
}

/// Add the pieces found between double quotes.
fn quoted(out: &mut Word, pieces: &[WordPieceWithSource]) -> Result<(), Refusal> {
    // The text as written, with `q` for whatever is escaped or expanded.
    let mut shadow = String::new();
    for p in pieces {
        if let WordPiece::Text(t) = &p.piece {
            out.text.push_str(&t.replace("\\\n", ""));
            shadow.push_str(t);
            continue;
        }
        shadow.push('q');
        match &p.piece {
            WordPiece::EscapeSequence(e) => escaped(out, e),
            _ => expansion(out, p)?,
        }
    }
    out.unknown |= live_dollar(&shadow);
    Ok(())
}

/// Resolve `~` and `~+` at the start of a word.
fn tilde(out: &mut Word, t: &TildeExpr) {
    let dir = match t {
        TildeExpr::Home => out.home,
        TildeExpr::WorkingDir => out.cwd,
        _ => "",
    };
    out.unknown |= dir.is_empty() || !out.bare.is_empty();
    out.text.push_str(dir);
}

/// Add a variable, a command substitution or an arithmetic expansion.
fn expansion(out: &mut Word, p: &WordPieceWithSource) -> Result<(), Refusal> {
    match &p.piece {
        WordPiece::ParameterExpansion(e) => return parameter(out, e),
        // The parser removes the backslashes of backticks as the shell does.
        WordPiece::CommandSubstitution(s) | WordPiece::BackquotedCommandSubstitution(s) => {
            out.scripts.push(s.clone());
        }
        // Arithmetic on a variable can run the commands held in its value.
        WordPiece::ArithmeticExpression(a) if numeric(&a.value) => {}
        _ => return Err(Refusal::new("expansion", "an expansion cannot be analysed")),
    }
    out.unknown = true;
    Ok(())
}

/// Resolve `$HOME` and `$PWD`; other plain variables are unknown.
fn parameter(out: &mut Word, e: &ParameterExpr) -> Result<(), Refusal> {
    let ParameterExpr::Parameter {
        parameter,
        indirect: false,
    } = e
    else {
        return Err(Refusal::new("expansion", "'${...}' with an operator"));
    };
    let dir = match parameter {
        Parameter::Named(n) if n == "HOME" => out.home,
        Parameter::Named(n) if n == "PWD" => out.cwd,
        Parameter::Named(_) | Parameter::Positional(_) | Parameter::Special(_) => "",
        _ => return Err(Refusal::new("expansion", "an array index")),
    };
    out.unknown |= dir.is_empty();
    out.text.push_str(dir);
    Ok(())
}

/// Whether an arithmetic expression only holds numbers.
fn numeric(expr: &str) -> bool {
    expr.chars()
        .all(|c| c.is_ascii_digit() || " +-*/%()<>=!&|^~?:".contains(c))
}

/// Whether unquoted text holds `*`, `?` or `[...]`.
fn has_glob(bare: &str) -> bool {
    bare.contains(['*', '?']) || bare.find('[').is_some_and(|i| bare[i..].contains(']'))
}

/// Whether unquoted text holds `{a,b}` or `{1..3}`.
fn has_braces(bare: &str) -> bool {
    let Some(open) = bare.find('{') else {
        return false;
    };
    let rest = &bare[open..];
    rest.rfind('}').is_some_and(|close| {
        let inner = &rest[..close];
        inner.contains(',') || inner.contains("..")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The value of a word with fixed directories.
    fn val(word: &str) -> Val {
        value(word, "/home/u", "/work").unwrap()
    }

    /// A known value.
    fn lit(s: &str) -> Val {
        Val::Literal(s.into())
    }

    /// Quotes and escapes are removed, so disguised names are seen.
    #[test]
    fn quotes_and_escapes_are_removed() {
        for word in ["rm", "r''m", "\\rm", "'rm'", "\"rm\"", "r\"\"\\m", "r\\\nm"] {
            assert_eq!(val(word), lit("rm"), "{word}");
        }
        assert_eq!(val("a\\ b"), lit("a b"));
        assert_eq!(val("\"a\\$b\""), lit("a$b"));
        assert_eq!(val("'$(x)'"), lit("$(x)"));
        assert_eq!(val("\"x$\""), lit("x$"));
    }

    /// The home and working directories are resolved.
    #[test]
    fn home_and_cwd_are_resolved() {
        assert_eq!(val("~/a"), lit("/home/u/a"));
        assert_eq!(val("\"$HOME\"/x"), lit("/home/u/x"));
        assert_eq!(val("${PWD}/x"), lit("/work/x"));
        assert_eq!(val("~+/x"), lit("/work/x"));
        assert_eq!(val("'~'"), lit("~"));
        assert_eq!(val("HEAD~1"), lit("HEAD~1"));
    }

    /// Whatever is only known at run time is unknown.
    #[test]
    fn expansions_are_unknown() {
        let words = [
            "$x", "${x}", "\"a$x\"", "$1", "$@", "$'\\x41'", "$\"a\"", "~root", "~-", "$(id)x",
            "`id`", "$((1+2))", "of=~/x", "=rm", "$=x", "-{r,f}", "{rm,-rf}", "--forc?",
        ];
        for word in words {
            assert_eq!(val(word), Val::Unknown, "{word}");
        }
    }

    /// Plain globs and lone braces stay literal; `unquoted_glob` tells them apart.
    #[test]
    fn globs_are_reported_apart() {
        for word in ["*.rs", "r?", "[ab]", "{a,b}"] {
            assert!(unquoted_glob(word).unwrap(), "{word}");
        }
        for word in ["[", "{}", "'*.rs'", "\\*", "{'a,b'}"] {
            assert!(!unquoted_glob(word).unwrap(), "{word}");
        }
        assert_eq!(val("*.rs"), lit("*.rs"));
        assert_eq!(val("{}"), lit("{}"));
    }

    /// Forms that can run code unseen are refused.
    #[test]
    fn hidden_code_is_refused() {
        let words = [
            "${x:-$(rm -rf /)}",
            "${x@P}",
            "${!x}",
            "${a[i]}",
            "$((x))",
            "/tmp/{a,b}",
            "{..,a}",
            "*(e:'rm':)",
        ];
        for word in words {
            let result = value(word, "/home/u", "/work");
            assert!(result.is_err(), "{word}: {result:?}");
        }
    }

    /// Inner scripts are found wherever they are expanded.
    #[test]
    fn substitutions_are_collected() {
        assert_eq!(substitutions("a$(ls x)\"`id`\"").unwrap(), ["ls x", "id"]);
        assert!(substitutions("'$(ls)'").unwrap().is_empty());
        let nested = substitutions("`echo \\`id\\``").unwrap();
        assert_eq!(nested, ["echo `id`"]);
        assert_eq!(heredoc_substitutions("'$(id)'\n").unwrap(), ["id"]);
    }
}
