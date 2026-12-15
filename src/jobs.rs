use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::thread;
use std::time::Duration;

use crate::shell::{Shell, exit_code};
use crate::sys;

// A list started with `&`
pub struct Job {
    pub id: usize,
    // Also the process group of the job
    pub pid: i32,
    pub text: String,
    // Set once it has finished
    pub status: Option<ExitStatus>,
}

impl Job {
    // A line of `jobs` output, like `[1]+  Running    sleep 10 &`
    fn line(&self, mark: char) -> String {
        let (state, text) = match self.status {
            None => ("Running".to_string(), format!("{} &", self.text)),
            Some(status) => (state_name(status), self.text.clone()),
        };
        format!("[{}]{mark}  {state:<24}{text}", self.id)
    }
}

fn state_name(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(0), _) => "Done".into(),
        (Some(code), _) => format!("Exit {code}"),
        (None, Some(1)) => "Hangup".into(),
        (None, Some(2)) => "Interrupt".into(),
        (None, Some(3)) => "Quit".into(),
        (None, Some(9)) => "Killed".into(),
        (None, Some(13)) => "Broken pipe".into(),
        (None, Some(15)) => "Terminated".into(),
        (None, signal) => format!("Signal {}", signal.unwrap_or(0)),
    }
}

// `+` marks the current (newest) job, `-` the one before it
fn mark(index: usize, count: usize) -> char {
    match count - index {
        1 => '+',
        2 => '-',
        _ => ' ',
    }
}

// Blocks until `pid` finishes. With `interruptible`, Ctrl+C gives up and returns None.
fn wait_pid(pid: i32, interruptible: bool) -> Option<ExitStatus> {
    sys::take_interrupt();
    loop {
        match sys::try_wait(pid) {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {}
            // Not our child (anymore), nothing to wait for
            Err(_) => return Some(ExitStatus::from_raw(127 << 8)),
        }
        if interruptible && sys::take_interrupt() {
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

impl Shell {
    pub fn add_job(&mut self, pid: i32, text: &str) {
        let id = self.jobs.last().map_or(1, |job| job.id + 1);
        if self.interactive {
            eprintln!("[{id}] {pid}");
        }
        self.jobs.push(Job {
            id,
            pid,
            text: text.to_string(),
            status: None,
        });
        self.last_bg = Some(pid);
    }

    // Collects finished jobs, so they don't stay zombies
    pub fn reap_jobs(&mut self) {
        for job in self.jobs.iter_mut().filter(|job| job.status.is_none()) {
            match sys::try_wait(job.pid) {
                Ok(status) => job.status = status,
                Err(_) => job.status = Some(ExitStatus::from_raw(127 << 8)),
            }
        }
    }

    // Prints jobs (all or only finished ones) and forgets the finished ones
    fn report_jobs(&mut self, out: &mut dyn Write, all: bool) -> io::Result<()> {
        self.reap_jobs();
        let count = self.jobs.len();
        for (i, job) in self.jobs.iter().enumerate() {
            if all || job.status.is_some() {
                writeln!(out, "{}", job.line(mark(i, count)))?;
            }
        }
        self.jobs.retain(|job| job.status.is_none());
        Ok(())
    }

    // Before the prompt, like bash: `[1]+  Done    sleep 1`
    pub fn notify_jobs(&mut self) {
        let _ = self.report_jobs(&mut io::stderr(), false);
    }

    // Index of the job named by `%N`, `%+`, `%-` or a pid
    fn find_job(&self, spec: &str) -> Result<usize, (String, i32)> {
        let last = self.jobs.len().checked_sub(1);
        let found = match spec {
            "%" | "%%" | "%+" => last,
            "%-" => last.and_then(|i| i.checked_sub(1)),
            _ => match spec.strip_prefix('%') {
                Some(id) => self.jobs.iter().position(|job| id.parse() == Ok(job.id)),
                None => {
                    let Ok(pid) = spec.parse::<i32>() else {
                        return Err((format!("`{spec}': not a pid or valid job spec"), 1));
                    };
                    let found = self.jobs.iter().position(|job| job.pid == pid);
                    return found.ok_or((format!("pid {pid} is not a child of this shell"), 127));
                }
            },
        };
        found.ok_or((format!("{spec}: no such job"), 127))
    }
}

pub fn jobs(shell: &mut Shell, out: &mut dyn Write) -> io::Result<i32> {
    shell.report_jobs(out, true)?;
    Ok(0)
}

pub fn wait(shell: &mut Shell, args: &[String], err: &mut dyn Write) -> io::Result<i32> {
    // Without arguments waits for every job and returns 0
    let specs: Vec<String> = match args {
        [] => shell.jobs.iter().map(|job| job.pid.to_string()).collect(),
        _ => args.to_vec(),
    };
    let mut status = 0;
    for spec in &specs {
        status = match shell.find_job(spec) {
            Ok(i) => {
                let job = &shell.jobs[i];
                let Some(result) = job.status.or_else(|| wait_pid(job.pid, true)) else {
                    // Ctrl+C, like bash
                    return Ok(130);
                };
                shell.jobs.remove(i);
                exit_code(result)
            }
            Err((message, code)) => {
                writeln!(err, "wait: {message}")?;
                code
            }
        };
    }
    Ok(if args.is_empty() { 0 } else { status })
}

// Brings a job to the foreground: it gets the terminal (and Ctrl+C) until it finishes
pub fn fg(
    shell: &mut Shell,
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<i32> {
    shell.reap_jobs();
    let spec = args.first().map_or("%+", String::as_str);
    let Ok(i) = shell.find_job(spec) else {
        let name = if args.is_empty() { "current" } else { spec };
        writeln!(err, "fg: {name}: no such job")?;
        return Ok(1);
    };
    let job = shell.jobs.remove(i);
    writeln!(out, "{}", job.text)?;
    out.flush()?;

    sys::give_terminal(job.pid);
    let status = job.status.or_else(|| wait_pid(job.pid, false));
    sys::take_terminal();
    Ok(status.map_or(1, exit_code))
}
