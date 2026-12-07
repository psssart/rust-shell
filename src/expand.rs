use std::env;
use std::fs;
use std::path::Path;

use crate::parser::{Part, Word};

// One resulting argument while a word is being expanded
#[derive(Default)]
struct Field {
    text: String,
    // Has an unquoted `*`
    glob: bool,
    // Has anything but empty unquoted variables, `$EMPTY` alone gives no argument
    keep: bool,
}

impl Field {
    fn push(&mut self, text: &str, unquoted: bool) {
        self.text.push_str(text);
        self.glob |= unquoted && text.contains('*');
        self.keep = true;
    }
}

// Expands a word into arguments: `~` and `.`, variables, word splitting, then `*`.
// `var` gives the value of a variable, empty if unset.
pub fn expand_word(word: &Word, var: &dyn Fn(&str) -> String) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = Field::default();
    let mut finish = |field: &mut Field| {
        let done = std::mem::take(field);
        if done.keep {
            fields.push(done);
        }
    };

    for (i, part) in word.parts.iter().enumerate() {
        match part {
            Part::Text(text) if i == 0 => field.push(&expand_path(text), true),
            Part::Text(text) => field.push(text, true),
            Part::Quoted(text) => field.push(text, false),
            Part::Var { name, quoted: true } => field.push(&var(name), false),
            // Unquoted values are split on whitespace, like bash with the default IFS
            Part::Var { name, quoted: false } => {
                let value = var(name);
                if value.starts_with(char::is_whitespace) {
                    finish(&mut field);
                }
                for (j, piece) in value.split_whitespace().enumerate() {
                    if j > 0 {
                        finish(&mut field);
                    }
                    field.push(piece, true);
                }
                if value.ends_with(char::is_whitespace) {
                    finish(&mut field);
                }
            }
        }
    }
    finish(&mut field);

    fields
        .into_iter()
        .flat_map(|field| {
            let matches = if field.glob { glob(&field.text) } else { Vec::new() };
            // Like bash, keep the pattern as is if nothing matches
            if matches.is_empty() { vec![field.text] } else { matches }
        })
        .collect()
}

// The word as one string, without splitting or globbing (redirect targets, assignments)
pub fn expand_text(word: &Word, var: &dyn Fn(&str) -> String) -> String {
    let mut result = String::new();
    for (i, part) in word.parts.iter().enumerate() {
        match part {
            // Only a leading unquoted `~` or `.` counts
            Part::Text(text) if i == 0 => result.push_str(&expand_path(text)),
            Part::Text(text) | Part::Quoted(text) => result.push_str(text),
            Part::Var { name, .. } => result.push_str(&var(name)),
        }
    }
    result
}

// `~` -> $HOME, `.` -> current dir
pub fn expand_path(text: &str) -> String {
    let (base, rest) = if let Some(rest) = text.strip_prefix('~') {
        (env::var("HOME").unwrap_or_default(), rest)
    } else if let Some(rest) = text.strip_prefix('.') {
        let cwd = env::current_dir().unwrap_or_default();
        (cwd.display().to_string(), rest)
    } else {
        return text.to_string();
    };
    // Skip things like `~user`, `..` or `.git`
    if rest.is_empty() || rest.starts_with('/') {
        format!("{base}{rest}")
    } else {
        text.to_string()
    }
}

fn glob(pattern: &str) -> Vec<String> {
    let (root, rest) = match pattern.strip_prefix('/') {
        Some(rest) => ("/".to_string(), rest),
        None => (String::new(), pattern),
    };
    let mut paths = vec![root];

    for part in rest.split('/') {
        let mut next = Vec::new();
        for base in &paths {
            if !part.contains('*') {
                next.push(join(base, part));
                continue;
            }
            let dir = if base.is_empty() { "." } else { base };
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                // Hidden files only match when asked explicitly
                if name.starts_with('.') && !part.starts_with('.') {
                    continue;
                }
                if matches(part, &name) {
                    next.push(join(base, &name));
                }
            }
        }
        paths = next;
    }

    paths.retain(|path| Path::new(path).exists());
    paths.sort();
    paths
}

fn join(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_string()
    } else if base.ends_with('/') {
        format!("{base}{name}")
    } else {
        format!("{base}/{name}")
    }
}

fn matches(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if name.len() < first.len() + last.len() || !name.starts_with(first) || !name.ends_with(last) {
        return false;
    }
    let mut rest = &name[first.len()..name.len() - last.len()];
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    true
}
