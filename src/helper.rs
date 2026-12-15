use std::borrow::Cow::{self, Owned};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::Path;

use rustyline::completion::{Completer, FilenameCompleter, Pair};
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::hint::HistoryHinter;
use rustyline::{Context, Helper, Hinter, Validator};

use crate::builtins::BUILTINS;
use crate::expand::expand_path;
use crate::parser::{Lexeme, lex};
use crate::shell::{find_command, is_executable};

const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const GRAY: &str = "\x1b[90m";
const RESET: &str = "\x1b[0m";

#[derive(Helper, Hinter, Validator)]
pub struct ShellHelper {
    // Copy of the shell aliases, refreshed before every prompt
    pub aliases: BTreeMap<String, String>,
    filenames: FilenameCompleter,
    #[rustyline(Hinter)]
    hinter: HistoryHinter,
}

impl ShellHelper {
    pub fn new() -> Self {
        Self {
            aliases: BTreeMap::new(),
            filenames: FilenameCompleter::new(),
            hinter: HistoryHinter::new(),
        }
    }

    fn is_command(&self, name: &str) -> bool {
        if BUILTINS.contains(&name) || self.aliases.contains_key(name) {
            return true;
        }
        if name.contains('/') {
            return is_executable(Path::new(&expand_path(name)));
        }
        find_command(name).is_some()
    }

    fn command_names(&self, prefix: &str) -> Vec<String> {
        let mut names: Vec<String> = BUILTINS
            .iter()
            .map(|name| name.to_string())
            .chain(self.aliases.keys().cloned())
            .filter(|name| name.starts_with(prefix))
            .collect();
        let paths = env::var_os("PATH").unwrap_or_default();
        for dir in env::split_paths(&paths) {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(prefix) && is_executable(&entry.path()) {
                    names.push(name);
                }
            }
        }
        names.sort();
        names.dedup();
        names
    }
}

impl Completer for ShellHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let start = line[..pos]
            .rfind([' ', '\t', '|', '&', ';'])
            .map_or(0, |i| i + 1);
        let word = &line[start..pos];
        let before = line[..start].trim_end();
        let is_command = before.is_empty() || before.ends_with(['|', '&', ';']);

        if is_command && !word.contains('/') {
            let pairs = self
                .command_names(word)
                .into_iter()
                .map(|name| Pair {
                    display: name.clone(),
                    replacement: name,
                })
                .collect();
            return Ok((start, pairs));
        }
        self.filenames.complete(line, pos, ctx)
    }
}

impl Highlighter for ShellHelper {
    fn highlight<'l>(&self, line: &'l str, _pos: usize) -> Cow<'l, str> {
        let mut result = String::with_capacity(line.len() * 2);
        let mut command_start = true;
        let mut copied = 0;

        for (lexeme, span) in lex(line) {
            // Spaces and comments between tokens stay as they are
            result.push_str(&line[copied..span.start]);
            copied = span.end;
            let text = &line[span];
            let color = match lexeme {
                Lexeme::Operator { separator } => {
                    command_start = separator;
                    CYAN
                }
                // `X=1 cmd`: the command name still comes next
                Lexeme::Assignment if command_start => "",
                Lexeme::Word if command_start => {
                    command_start = false;
                    if self.is_command(&text.replace(['\'', '"'], "")) {
                        GREEN
                    } else {
                        RED
                    }
                }
                Lexeme::Word | Lexeme::Assignment if text.contains(['\'', '"']) => YELLOW,
                Lexeme::Word | Lexeme::Assignment => "",
                Lexeme::Unclosed => YELLOW,
                // A stray character the grammar doesn't know
                Lexeme::Invalid => RED,
            };
            if color.is_empty() {
                result.push_str(text);
            } else {
                result.push_str(&format!("{color}{text}{RESET}"));
            }
        }
        result.push_str(&line[copied..]);
        Owned(result)
    }

    fn highlight_hint<'h>(&self, hint: &'h str) -> Cow<'h, str> {
        Owned(format!("{GRAY}{hint}{RESET}"))
    }

    fn highlight_char(&self, _line: &str, _pos: usize, kind: CmdKind) -> bool {
        kind != CmdKind::MoveCursor
    }
}
