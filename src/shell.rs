use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{self, Child, ExitStatus};
use std::{env, fs};

use crate::builtins::{self, BUILTINS, error_text};
use crate::expand::{expand_text, expand_word};
use crate::jobs::Job;
use crate::parser::{self, Command, List, Op, Pipeline, Redirect, RedirectKind};
use crate::sys::{self, Fork};

#[derive(Default)]
pub struct Shell {
    pub aliases: BTreeMap<String, String>,
    // Shell variables that are not exported, exported ones live in the environment
    pub vars: BTreeMap<String, String>,
    // Exit status of the last command
    pub status: i32,
    // Set by `exit`
    pub exit: Option<i32>,
    pub interactive: bool,
    // Background jobs, oldest first
    pub jobs: Vec<Job>,
    // Pid of the last background job, `$!`
    pub last_bg: Option<i32>,
    // In a background subshell running one pipeline: a lone external command
    // replaces the subshell, so `$!` is the pid of the command itself
    exec_external: bool,
}

// Single command of a pipeline, `None` means inherit from the shell
struct Stage {
    args: Vec<String>,
    // `NAME=value` given before the command
    assignments: Vec<(String, String)>,
    stdin: Option<OwnedFd>,
    stdout: Option<OwnedFd>,
    stderr: Option<OwnedFd>,
}

impl Shell {
    // Value of `$name`, empty if unset
    pub fn var(&self, name: &str) -> String {
        match name {
            "?" => self.status.to_string(),
            "$" => process::id().to_string(),
            "!" => self.last_bg.map(|pid| pid.to_string()).unwrap_or_default(),
            _ => match self.vars.get(name) {
                Some(value) => value.clone(),
                None => env::var(name).unwrap_or_default(),
            },
        }
    }

    // Like bash, assigning to an exported variable updates the environment
    pub fn set_var(&mut self, name: &str, value: &str) {
        if env::var_os(name).is_some() {
            // SAFETY: the shell is single-threaded, nobody else touches env meanwhile
            unsafe { env::set_var(name, value) };
        } else {
            self.vars.insert(name.to_string(), value.to_string());
        }
    }

    pub fn run_line(&mut self, line: &str) {
        let lists = parser::expand_aliases(line, &self.aliases).and_then(|line| parser::parse(&line));
        let lists = match lists {
            Ok(lists) => lists,
            Err(e) => {
                eprintln!("rust-shell: {e}");
                self.status = 2;
                return;
            }
        };

        for list in lists {
            if list.background {
                self.run_background(&list);
            } else {
                self.run_list(&list.pipelines);
            }
            if self.exit.is_some() {
                break;
            }
        }
    }

    fn run_list(&mut self, pipelines: &[(Op, Pipeline)]) {
        for (op, pipeline) in pipelines {
            let skip = match op {
                Op::Always => false,
                Op::And => self.status != 0,
                Op::Or => self.status == 0,
            };
            if skip {
                continue;
            }
            self.status = self.run_pipeline(pipeline);
            if self.exit.is_some() {
                break;
            }
        }
    }

    // Runs the list in a forked copy of the shell, like bash does,
    // so `cd dir &` or `a && b &` work without blocking this one
    fn run_background(&mut self, list: &List) {
        // Unflushed output would be printed by both processes
        let _ = io::stdout().flush();
        match sys::fork_process() {
            Ok(Fork::Child) => {
                // Own process group, so Ctrl+C at the prompt doesn't kill the job
                sys::new_process_group(0);
                sys::default_sigint();
                // Background jobs can't read from the terminal
                if let Err(e) = sys::stdin_from_null() {
                    eprintln!("rust-shell: /dev/null: {}", error_text(&e));
                }
                self.interactive = false;
                self.jobs.clear();
                self.exec_external = list.pipelines.len() == 1;
                self.run_list(&list.pipelines);
                process::exit(self.exit.unwrap_or(self.status));
            }
            Ok(Fork::Parent(pid)) => {
                // Also done here, so the group surely exists when `fg` needs it
                sys::new_process_group(pid);
                self.add_job(pid, &list.text);
                self.status = 0;
            }
            Err(e) => {
                eprintln!("rust-shell: fork: {}", error_text(&e));
                self.status = 1;
            }
        }
    }

    fn run_pipeline(&mut self, pipeline: &[Command]) -> i32 {
        let stages = match prepare_stages(pipeline, &|name| self.var(name)) {
            Ok(stages) => stages,
            Err(e) => {
                eprintln!("rust-shell: {e}");
                return 1;
            }
        };

        let mut statuses = vec![0; stages.len()];
        let mut children = Vec::new();
        let mut builtin_stages = Vec::new();
        // Spawn external commands first, so a builtin never blocks on a full pipe
        let single = stages.len() == 1;
        for (i, mut stage) in stages.into_iter().enumerate() {
            match stage.args.first() {
                // Only assignments, they set shell variables (in a pipeline they'd be lost anyway)
                None if single => {
                    for (name, value) in &stage.assignments {
                        self.set_var(name, value);
                    }
                }
                None => {}
                Some(name) if BUILTINS.contains(&name.as_str()) => {
                    // Builtins don't read stdin
                    stage.stdin = None;
                    builtin_stages.push((i, stage));
                }
                Some(_) if single && self.exec_external => statuses[i] = exec(stage),
                Some(_) => match spawn(stage) {
                    Ok(child) => children.push((i, child)),
                    Err(status) => statuses[i] = status,
                },
            }
        }

        for (i, stage) in builtin_stages {
            statuses[i] = self.run_builtin(stage);
        }

        for (i, mut child) in children {
            statuses[i] = match child.wait() {
                Ok(status) => exit_code(status),
                Err(e) => {
                    eprintln!("rust-shell: {e}");
                    1
                }
            };
        }
        statuses.last().copied().unwrap_or(0)
    }

    fn run_builtin(&mut self, stage: Stage) -> i32 {
        let mut out: Box<dyn Write> = match stage.stdout {
            Some(fd) => Box::new(File::from(fd)),
            None => Box::new(io::stdout()),
        };
        let mut err: Box<dyn Write> = match stage.stderr {
            Some(fd) => Box::new(File::from(fd)),
            None => Box::new(io::stderr()),
        };
        // `NAME=value builtin` changes the variable only while the builtin runs
        let saved: Vec<_> = stage
            .assignments
            .iter()
            .map(|(name, _)| (name.clone(), env::var_os(name)))
            .collect();
        for (name, value) in &stage.assignments {
            // SAFETY: the shell is single-threaded, nobody else touches env meanwhile
            unsafe { env::set_var(name, value) };
        }
        let result = builtins::run(self, &stage.args, &mut *out, &mut *err).and_then(|status| {
            out.flush()?;
            Ok(status)
        });
        for (name, old) in saved {
            // SAFETY: same as above
            unsafe {
                match old {
                    Some(value) => env::set_var(&name, value),
                    None => env::remove_var(&name),
                }
            }
        }
        match result {
            Ok(status) => status,
            // Reader went away, e.g. `ls | head -1`
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => 1,
            Err(e) => {
                eprintln!("rust-shell: {}: {e}", stage.args[0]);
                1
            }
        }
    }
}

fn prepare_stages(pipeline: &[Command], var: &dyn Fn(&str) -> String) -> Result<Vec<Stage>, String> {
    let mut stages = Vec::new();
    let mut prev_reader: Option<OwnedFd> = None;
    for (i, command) in pipeline.iter().enumerate() {
        let mut stage = Stage {
            args: command.args.iter().flat_map(|word| expand_word(word, var)).collect(),
            assignments: command
                .assignments
                .iter()
                .map(|(name, value)| (name.clone(), expand_text(value, var)))
                .collect(),
            stdin: prev_reader.take(),
            stdout: None,
            stderr: None,
        };
        if i + 1 < pipeline.len() {
            let (reader, writer) = io::pipe().map_err(|e| e.to_string())?;
            stage.stdout = Some(writer.into());
            prev_reader = Some(reader.into());
        }
        apply_redirects(&mut stage, &command.redirects, var)?;
        stages.push(stage);
    }
    Ok(stages)
}

fn apply_redirects(
    stage: &mut Stage,
    redirects: &[Redirect],
    var: &dyn Fn(&str) -> String,
) -> Result<(), String> {
    for redirect in redirects {
        match redirect {
            Redirect::File(kind, target) => {
                let path = expand_text(target, var);
                let file = open(*kind, &path).map_err(|e| format!("{path}: {}", error_text(&e)))?;
                match kind {
                    RedirectKind::In => stage.stdin = Some(file.into()),
                    RedirectKind::Out | RedirectKind::Append => stage.stdout = Some(file.into()),
                    RedirectKind::Err | RedirectKind::ErrAppend => stage.stderr = Some(file.into()),
                    RedirectKind::Both => {
                        let copy = file.try_clone().map_err(|e| e.to_string())?;
                        stage.stdout = Some(file.into());
                        stage.stderr = Some(copy.into());
                    }
                }
            }
            Redirect::ErrToOut => {
                let out = match &stage.stdout {
                    Some(fd) => fd.try_clone(),
                    None => io::stdout().as_fd().try_clone_to_owned(),
                };
                stage.stderr = Some(out.map_err(|e| e.to_string())?);
            }
        }
    }
    Ok(())
}

fn open(kind: RedirectKind, path: &str) -> io::Result<File> {
    match kind {
        RedirectKind::In => File::open(path),
        RedirectKind::Append | RedirectKind::ErrAppend => {
            OpenOptions::new().append(true).create(true).open(path)
        }
        _ => File::create(path),
    }
}

pub fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

pub fn find_command(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return Some(PathBuf::from(name));
    }
    let paths = env::var_os("PATH")?;
    env::split_paths(&paths)
        .map(|dir| dir.join(name))
        .find(|path| is_executable(path))
}

// Exit code like `$?` shows it: 128 + signal for killed processes
pub fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

fn build(stage: Stage) -> Result<process::Command, i32> {
    let name = &stage.args[0];
    let Some(path) = find_command(name) else {
        eprintln!("rust-shell: {name}: command not found");
        return Err(127);
    };
    let mut command = process::Command::new(path);
    command.arg0(name);
    command.args(&stage.args[1..]);
    command.envs(stage.assignments);
    if let Some(fd) = stage.stdin {
        command.stdin(fd);
    }
    if let Some(fd) = stage.stdout {
        command.stdout(fd);
    }
    if let Some(fd) = stage.stderr {
        command.stderr(fd);
    }
    Ok(command)
}

fn launch_error(name: &str, e: &io::Error) -> i32 {
    eprintln!("rust-shell: {name}: {}", error_text(e));
    if e.kind() == io::ErrorKind::NotFound { 127 } else { 126 }
}

fn spawn(stage: Stage) -> Result<Child, i32> {
    let name = stage.args[0].clone();
    build(stage)?.spawn().map_err(|e| launch_error(&name, &e))
}

// Replaces this process with the command, returns only on failure
fn exec(stage: Stage) -> i32 {
    let name = stage.args[0].clone();
    match build(stage) {
        Ok(mut command) => launch_error(&name, &command.exec()),
        Err(code) => code,
    }
}
