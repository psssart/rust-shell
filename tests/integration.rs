//! Integration tests that run the compiled shell binary.
//!
//! The binary under test is `SHELL_BIN` if set, otherwise the one Cargo just built:
//!     SHELL_BIN=/path/to/other-shell cargo test --test integration
//!
//! Each test gets its own sandbox directory (also used as HOME) and feeds a script
//! to the shell through stdin, then checks stdout, stderr and the exit code.

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Output {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

// Temp directory, removed when the test ends
struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Sandbox {
        let root = env::temp_dir().join(format!("rust-shell-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        // Resolve symlinks so paths match what `pwd` prints
        let root = root.canonicalize().unwrap();
        Sandbox { root }
    }

    // Absolute path inside the sandbox, "" is the sandbox itself
    fn path(&self, rel: &str) -> String {
        if rel.is_empty() {
            return self.root.display().to_string();
        }
        self.root.join(rel).display().to_string()
    }

    fn mkdir(&self, rel: &str) {
        fs::create_dir_all(self.root.join(rel)).unwrap();
    }

    fn touch(&self, rel: &str) {
        fs::write(self.root.join(rel), "").unwrap();
    }

    // Runs the script with the sandbox as both cwd and HOME
    fn run(&self, script: &str) -> Output {
        self.run_in(&self.root, script)
    }

    fn run_in(&self, cwd: &Path, script: &str) -> Output {
        let mut child = Command::new(shell_bin())
            .current_dir(cwd)
            .env("HOME", &self.root)
            .env("LC_ALL", "C")
            .env_remove("OLDPWD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to start the shell binary");
        // Dropping stdin after writing sends EOF, so the shell exits
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(script.as_bytes()).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        Output {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            code: output.status.code(),
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn shell_bin() -> String {
    env::var("SHELL_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rust-shell").to_string())
}

#[test]
fn cd_changes_directory_for_later_commands() {
    let sb = Sandbox::new("cd");
    sb.mkdir("a/b");
    let script = format!("cd {}\npwd\ncd b\npwd\ncd ..\npwd\n", sb.path("a"));
    let out = sb.run(&script);
    let expected = format!("{}\n{}\n{}\n", sb.path("a"), sb.path("a/b"), sb.path("a"));
    assert_eq!(out.stdout, expected);
    assert_eq!(out.stderr, "");
    assert_eq!(out.code, Some(0));
}

#[test]
fn cd_without_args_goes_home() {
    let sb = Sandbox::new("cd-home");
    sb.mkdir("sub");
    let out = sb.run_in(&sb.root.join("sub"), "pwd\ncd\npwd\n");
    assert_eq!(out.stdout, format!("{}\n{}\n", sb.path("sub"), sb.path("")));
}

#[test]
fn cd_dash_returns_to_previous_directory() {
    let sb = Sandbox::new("cd-dash");
    sb.mkdir("x");
    sb.mkdir("y");
    let script = format!("cd {}\ncd {}\ncd -\npwd\n", sb.path("x"), sb.path("y"));
    let out = sb.run(&script);
    // `cd -` prints the directory it switched to
    assert_eq!(out.stdout, format!("{0}\n{0}\n", sb.path("x")));
}

#[test]
fn cd_to_missing_directory_fails() {
    let sb = Sandbox::new("cd-missing");
    let out = sb.run("cd nope || echo failed\npwd\ncd nope\n");
    assert_eq!(out.stdout, format!("failed\n{}\n", sb.path("")));
    assert!(out.stderr.contains("cd: nope: No such file or directory"), "{}", out.stderr);
    // The status of the last command becomes the exit code
    assert_eq!(out.code, Some(1));
}

#[test]
fn ls_lists_sorted_entries_without_hidden() {
    let sb = Sandbox::new("ls");
    sb.touch("b.txt");
    sb.touch("a.txt");
    sb.touch(".hidden");
    sb.mkdir("dir");
    sb.touch("dir/inner");
    let out = sb.run("ls\nls dir\n");
    assert_eq!(out.stdout, "a.txt\nb.txt\ndir\ninner\n");
    assert_eq!(out.code, Some(0));
}

#[test]
fn ls_a_shows_hidden_and_reports_missing_paths() {
    let sb = Sandbox::new("ls-a");
    sb.touch("visible");
    sb.touch(".hidden");
    let out = sb.run("ls -a\nls missing\n");
    assert_eq!(out.stdout, ".\n..\n.hidden\nvisible\n");
    assert!(
        out.stderr.contains("ls: cannot access 'missing': No such file or directory"),
        "{}",
        out.stderr
    );
    assert_eq!(out.code, Some(2));
}

#[test]
fn alias_defines_expands_and_lists() {
    let sb = Sandbox::new("alias");
    sb.touch("file");
    let script = "alias greet='echo hello'\nalias here=pwd\ngreet world\nhere\nalias\nalias greet\n";
    let out = sb.run(script);
    let expected = format!(
        "hello world\n{}\nalias greet='echo hello'\nalias here='pwd'\nalias greet='echo hello'\n",
        sb.path("")
    );
    assert_eq!(out.stdout, expected);
    assert_eq!(out.stderr, "");
}

#[test]
fn pipes_connect_builtins_and_external_commands() {
    let sb = Sandbox::new("pipes");
    sb.touch("one");
    sb.touch("two");
    sb.touch("three");
    let script = "printf 'b\\na\\nc\\n' | sort | head -n 2\nls | sort -r\npwd | tr / :\n";
    let out = sb.run(script);
    let expected = format!("a\nb\ntwo\nthree\none\n{}\n", sb.path("").replace('/', ":"));
    assert_eq!(out.stdout, expected);
    assert_eq!(out.code, Some(0));
}

#[test]
fn star_expands_to_matching_files() {
    let sb = Sandbox::new("glob");
    sb.touch("b.txt");
    sb.touch("a.txt");
    sb.touch("notes.md");
    sb.touch(".hidden.txt");
    sb.mkdir("sub");
    sb.touch("sub/c.txt");
    let script = "echo *.txt\necho */*.txt\necho *.rs\necho '*.txt'\n";
    let out = sb.run(script);
    // Sorted, no hidden files; no match or quotes keep the pattern as is
    assert_eq!(out.stdout, "a.txt b.txt\nsub/c.txt\n*.rs\n*.txt\n");
}

#[test]
fn tilde_and_dot_expand_to_paths() {
    let sb = Sandbox::new("tilde");
    sb.mkdir("work");
    let out = sb.run_in(&sb.root.join("work"), "echo ~ ~/docs '~'\necho . ./file\n");
    let expected = format!(
        "{} {} ~\n{} {}\n",
        sb.path(""),
        sb.path("docs"),
        sb.path("work"),
        sb.path("work/file")
    );
    assert_eq!(out.stdout, expected);
}

#[test]
fn variables_expand_and_split_like_bash() {
    let sb = Sandbox::new("vars");
    sb.touch("a.txt");
    sb.touch("b.txt");
    let script = "X=hello\nL='one  two *.txt'\nE=\n\
        echo $X ${X}! \"$X there\" '$X' \\$X\n\
        printf '<%s>' $L $E \"$L\" \"$E\"; echo\n\
        false; echo $?\n";
    let out = sb.run(script);
    let expected = "hello hello! hello there $X $X\n\
        <one><two><a.txt><b.txt><one  two *.txt><>\n\
        1\n";
    assert_eq!(out.stdout, expected);
    assert_eq!(out.stderr, "");
}

#[test]
fn export_and_prefix_assignments_reach_child_processes() {
    let sb = Sandbox::new("export");
    let script = "V=local\n\
        sh -c 'echo [$V]'\n\
        export V\n\
        sh -c 'echo [$V]'\n\
        P=once sh -c 'echo [$P]'; echo [$P]\n\
        unset V; sh -c 'echo [$V]'\n";
    let out = sb.run(script);
    assert_eq!(out.stdout, "[]\n[local]\n[once]\n[]\n[]\n");
}

#[test]
fn background_jobs_run_concurrently_and_wait_collects_status() {
    let sb = Sandbox::new("bg");
    let script = "sleep 0.3 && echo second &\n\
        echo first\n\
        wait\n\
        echo waited $?\n\
        sh -c 'exit 3' &\n\
        wait $!\n\
        echo status $?\n";
    let out = sb.run(script);
    // `first` comes before the job's output, so the shell didn't wait for it
    assert_eq!(out.stdout, "first\nsecond\nwaited 0\nstatus 3\n");
    assert_eq!(out.stderr, "");
}

#[test]
fn background_lists_run_in_a_subshell_and_show_in_jobs() {
    let sb = Sandbox::new("jobs");
    sb.mkdir("sub");
    let script = "cd sub &\n\
        wait\n\
        pwd\n\
        sleep 5 &\n\
        jobs\n\
        kill $!\n\
        wait %1\n\
        echo killed $?\n";
    let out = sb.run(script);
    // `cd` in the background doesn't move the shell itself
    let expected = format!(
        "{}\n[1]+  Running                 sleep 5 &\nkilled 143\n",
        sb.path("")
    );
    assert_eq!(out.stdout, expected);
}
