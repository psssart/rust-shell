use std::collections::BTreeMap;
use std::ops::Range;

use pest::Parser;
use pest::error::InputLocation;
use pest::iterators::Pair;
use pest_derive::Parser;

#[derive(Parser)]
#[grammar = "grammar.pest"]
struct ShellParser;

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    // Unquoted text, subject to `~`, `.` and `*` expansion
    Text(String),
    // Text from quotes or a `\` escape, used as is
    Quoted(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Word {
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RedirectKind {
    In,
    Out,
    Append,
    Err,
    ErrAppend,
    Both,
}

#[derive(Debug)]
pub enum Redirect {
    File(RedirectKind, Word),
    ErrToOut,
}

#[derive(Debug, Default)]
pub struct Command {
    pub args: Vec<Word>,
    pub redirects: Vec<Redirect>,
}

// How a pipeline is connected to the previous one
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Always,
    And,
    Or,
}

pub type Pipeline = Vec<Command>;

// Token kinds for syntax highlighting
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lexeme {
    Operator { separator: bool },
    Word,
    Unclosed,
    Invalid,
}

pub fn parse(line: &str) -> Result<Vec<(Op, Pipeline)>, String> {
    let line_pair = parse_line(line)?;
    let Some(chain) = line_pair.into_inner().find(|p| p.as_rule() == Rule::chain) else {
        return Ok(Vec::new());
    };

    let mut result = Vec::new();
    let mut op = Op::Always;
    for pair in chain.into_inner() {
        match pair.as_rule() {
            Rule::pipeline => {
                let commands = pair.into_inner().filter(|p| p.as_rule() == Rule::command);
                result.push((op, commands.map(build_command).collect()));
            }
            Rule::and => op = Op::And,
            Rule::or => op = Op::Or,
            Rule::semi => op = Op::Always,
            rule => unreachable!("unexpected {rule:?} in chain"),
        }
    }
    Ok(result)
}

fn parse_line(line: &str) -> Result<Pair<'_, Rule>, String> {
    match ShellParser::parse(Rule::line, line) {
        Ok(mut pairs) => Ok(pairs.next().expect("line always produces a pair")),
        Err(e) => {
            let pos = match e.location {
                InputLocation::Pos(pos) => pos,
                InputLocation::Span((start, _)) => start,
            };
            Err(syntax_error(line, pos))
        }
    }
}

// Bash-like message for the place where parsing stopped
fn syntax_error(line: &str, pos: usize) -> String {
    let unclosed = lex(line).into_iter().find(|(lexeme, _)| *lexeme == Lexeme::Unclosed);
    if let Some((_, span)) = unclosed {
        let quote = &line[span.start..=span.start];
        return format!("unexpected EOF while looking for matching `{quote}'");
    }
    let rest = &line[pos..];
    match rest.chars().next() {
        None => "syntax error: unexpected end of line".into(),
        Some(c) => {
            let token = ShellParser::parse(Rule::operator, rest)
                .map(|pairs| pairs.as_str().to_string())
                .unwrap_or_else(|_| c.to_string());
            format!("syntax error near unexpected token `{token}'")
        }
    }
}

fn build_command(pair: Pair<Rule>) -> Command {
    let mut command = Command::default();
    for item in pair.into_inner() {
        match item.as_rule() {
            Rule::word => command.args.push(build_word(item)),
            Rule::redirect => command.redirects.push(build_redirect(item)),
            rule => unreachable!("unexpected {rule:?} in command"),
        }
    }
    command
}

fn build_redirect(pair: Pair<Rule>) -> Redirect {
    let mut inner = pair.into_inner();
    let op = inner.next().expect("redirect has an operator");
    if op.as_rule() == Rule::err_to_out {
        return Redirect::ErrToOut;
    }
    let kind = match op.as_str() {
        "<" => RedirectKind::In,
        ">" => RedirectKind::Out,
        ">>" => RedirectKind::Append,
        "2>" => RedirectKind::Err,
        "2>>" => RedirectKind::ErrAppend,
        "&>" => RedirectKind::Both,
        other => unreachable!("unknown redirect {other}"),
    };
    let target = inner.next().expect("redirect has a target");
    Redirect::File(kind, build_word(target))
}

fn build_word(pair: Pair<Rule>) -> Word {
    let mut word = Word::default();
    for part in pair.into_inner() {
        let text = part.as_str();
        match part.as_rule() {
            Rule::literal => word.parts.push(Part::Text(text.to_string())),
            Rule::single_quoted => word.parts.push(Part::Quoted(text[1..text.len() - 1].into())),
            Rule::escaped => word.parts.push(Part::Quoted(text[1..].into())),
            Rule::double_quoted => {
                let mut quoted = String::new();
                for piece in part.into_inner() {
                    let text = piece.as_str();
                    match piece.as_rule() {
                        // Like bash, only `\"`, `\\`, `\$` and `\`` are escapes, `\n` stays as is
                        Rule::dq_escaped if matches!(&text[1..], "\"" | "\\" | "$" | "`") => {
                            quoted.push_str(&text[1..]);
                        }
                        _ => quoted.push_str(text),
                    }
                }
                word.parts.push(Part::Quoted(quoted));
            }
            rule => unreachable!("unexpected {rule:?} in word"),
        }
    }
    word
}

// Replaces aliases in command position. The replacement is expanded again,
// `seen` stops loops like `alias ls='ls -a'`.
pub fn expand_aliases(line: &str, aliases: &BTreeMap<String, String>) -> Result<String, String> {
    expand_aliases_inner(line, aliases, &mut Vec::new())
}

fn expand_aliases_inner(
    line: &str,
    aliases: &BTreeMap<String, String>,
    seen: &mut Vec<String>,
) -> Result<String, String> {
    let mut result = String::new();
    let mut copied = 0;
    for span in command_names(line)? {
        let name = &line[span.clone()];
        let Some(value) = aliases.get(name) else {
            continue;
        };
        if seen.iter().any(|s| s == name) {
            continue;
        }
        seen.push(name.to_string());
        let expanded = expand_aliases_inner(value, aliases, seen)?;
        seen.pop();
        result.push_str(&line[copied..span.start]);
        result.push_str(&expanded);
        copied = span.end;
    }
    result.push_str(&line[copied..]);
    Ok(result)
}

// Positions of unquoted command names, the only words aliases apply to
fn command_names(line: &str) -> Result<Vec<Range<usize>>, String> {
    let line_pair = parse_line(line)?;
    let names = line_pair
        .into_inner()
        .flatten()
        .filter(|pair| pair.as_rule() == Rule::command)
        .filter_map(|command| command.into_inner().next())
        .filter(|first| {
            first.as_rule() == Rule::word
                && first.clone().into_inner().all(|part| part.as_rule() == Rule::literal)
        })
        .map(|word| word.as_span().start()..word.as_span().end())
        .collect();
    Ok(names)
}

// Splits any input, even unfinished, into tokens with their positions
pub fn lex(line: &str) -> Vec<(Lexeme, Range<usize>)> {
    let Ok(mut pairs) = ShellParser::parse(Rule::tokens, line) else {
        return Vec::new();
    };
    let tokens = pairs.next().expect("tokens always produces a pair");
    tokens
        .into_inner()
        .filter_map(|pair| {
            let lexeme = match pair.as_rule() {
                Rule::operator => {
                    let op = pair.clone().into_inner().next()?;
                    Lexeme::Operator {
                        separator: matches!(
                            op.as_rule(),
                            Rule::and | Rule::or | Rule::semi | Rule::pipe
                        ),
                    }
                }
                Rule::word => Lexeme::Word,
                Rule::unclosed => Lexeme::Unclosed,
                Rule::invalid => Lexeme::Invalid,
                _ => return None,
            };
            Some((lexeme, pair.as_span().start()..pair.as_span().end()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<Vec<Part>> {
        let chain = parse(line).unwrap();
        chain[0].1[0].args.iter().map(|w| w.parts.clone()).collect()
    }

    #[test]
    fn words_are_glued_from_parts() {
        let text = |s: &str| Part::Text(s.into());
        let quoted = |s: &str| Part::Quoted(s.into());
        assert_eq!(
            args(r#"echo a'b c'"d\"e\n" \* x\ y"#),
            vec![
                vec![text("echo")],
                vec![text("a"), quoted("b c"), quoted("d\"e\\n")],
                vec![quoted("*")],
                vec![text("x"), quoted(" "), text("y")],
            ]
        );
    }

    #[test]
    fn chains_and_pipelines() {
        let chain = parse("a | b && c || d; e;").unwrap();
        let shape: Vec<(Op, usize)> = chain.iter().map(|(op, p)| (*op, p.len())).collect();
        assert_eq!(shape, [(Op::Always, 2), (Op::And, 1), (Op::Or, 1), (Op::Always, 1)]);
        assert!(parse("   # only a comment").unwrap().is_empty());
    }

    #[test]
    fn syntax_errors() {
        let err = |line| parse(line).unwrap_err();
        assert_eq!(err("ls |"), "syntax error: unexpected end of line");
        assert_eq!(err("| ls"), "syntax error near unexpected token `|'");
        assert_eq!(err("a && || b"), "syntax error near unexpected token `||'");
        assert_eq!(err("ls &"), "syntax error near unexpected token `&'");
        assert_eq!(err("echo 'abc"), "unexpected EOF while looking for matching `''");
        assert_eq!(err("echo \"a'b"), "unexpected EOF while looking for matching `\"'");
        assert_eq!(err("echo >"), "syntax error: unexpected end of line");
    }

    #[test]
    fn aliases_expand_in_command_position() {
        let aliases = BTreeMap::from([
            ("ll".to_string(), "ls -l".to_string()),
            ("ls".to_string(), "ls -a".to_string()),
            ("x".to_string(), "echo x | tr x y".to_string()),
        ]);
        let expand = |line| expand_aliases(line, &aliases).unwrap();
        assert_eq!(expand("ll dir; echo ll | ll"), "ls -a -l dir; echo ll | ls -a -l");
        assert_eq!(expand("'ll' && x"), "'ll' && echo x | tr x y");
    }
}
