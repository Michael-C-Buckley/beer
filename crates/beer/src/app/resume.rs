//! Program Resume (`OSC 7577`): each tab's record of the command that brings
//! its program back, kept so a restarted `restore-sessions` server can run it.

use std::{
  fs,
  io::Read as _,
  os::unix::fs::MetadataExt as _,
  path::{Path, PathBuf},
  time::{SystemTime, UNIX_EPOCH},
};

use beer_protocols::resume::{self, Request, Verdict};
use rustix::process::getuid;
use serde::{Deserialize, Serialize};

use super::{App, Tab};

/// Records one tab keeps, oldest dropped first.
const MAX_RECORDS: usize = 8;

/// An accepted report: `argv` resumes `pid`, which started at `started`
/// clock ticks after boot, so a reused pid is told apart.
pub(super) struct Record {
  pid:     u32,
  started: u64,
  time:    u64,
  resume:  Resume,
}

/// What a restored tab runs in place of a bare shell.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Resume {
  pub argv:  Vec<String>,
  pub cwd:   Option<PathBuf>,
  /// The owner was the pty's first process rather than a job of its shell.
  pub first: bool,
}

/// A fresh random token of 32 characters from `[A-Za-z0-9_-]`.
pub(super) fn new_token() -> Option<String> {
  const ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
  let mut bytes = [0u8; 32];
  fs::File::open("/dev/urandom")
    .and_then(|mut random| random.read_exact(&mut bytes))
    .inspect_err(|err| tracing::warn!("read /dev/urandom: {err}"))
    .ok()?;
  Some(
    bytes
      .iter()
      .map(|byte| char::from(ALPHABET[usize::from(byte % 64)]))
      .collect(),
  )
}

impl App {
  pub(super) const fn resumes_programs(&self) -> bool {
    self.parks_on_close() && !self.config.main.resume_programs.is_empty()
  }

  /// The command to launch for a restored tab whose program reported
  /// `resume`, when the user allows that program and its directory exists.
  pub(super) fn resume_command(&self, resume: &Resume) -> Option<Vec<String>> {
    let program = resume.argv.first()?;
    let name = Path::new(program).file_name()?.to_str()?;
    if !self
      .config
      .main
      .resume_programs
      .iter()
      .any(|allowed| allowed == name)
      || resume.cwd.as_deref().is_some_and(|dir| !dir.is_dir())
    {
      return None;
    }
    if resume.first {
      return Some(resume.argv.clone());
    }
    // Each element reaches the program as one argument and no element becomes
    // shell source. The login shell takes over when the program exits.
    let mut command = vec![
      "/bin/sh".to_owned(),
      "-c".to_owned(),
      r#"command -- "$0" "$@"; exec "${SHELL:-/bin/sh}" -l"#.to_owned(),
    ];
    command.extend(resume.argv.iter().cloned());
    Some(command)
  }
}

impl Tab {
  /// Verify the `OSC 7577` reports the tab's output carried and update its
  /// records.
  pub(super) fn apply_resume_reports(&mut self) {
    let Some(session) = self.session.as_mut() else {
      return;
    };
    let bodies = session.term.take_resume_reports();
    let Some(token) = session.resume_token.as_deref() else {
      return;
    };
    let shell = session.pty.pid();
    let now = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map_or(0, |since| since.as_secs());
    for body in bodies {
      let report = match resume::verify(&body, token, now) {
        Verdict::Ignored => continue,
        Verdict::Rejected { pid } => {
          self.resumes.retain(|record| Some(record.pid) != pid);
          continue;
        },
        Verdict::Accepted(report) => report,
      };
      if self
        .resumes
        .iter()
        .any(|record| record.pid == report.pid && record.time > report.time)
      {
        continue;
      }
      self.resumes.retain(|record| record.pid != report.pid);
      let Some(owner) = Process::read(report.pid)
        .filter(|owner| owner.uid == getuid().as_raw())
        .filter(|_| report.pid == shell || descends(report.pid, shell))
      else {
        continue;
      };
      let Request::Set { argv, cwd } = report.request else {
        continue;
      };
      let cwd = cwd
        .map(PathBuf::from)
        .or_else(|| fs::read_link(format!("/proc/{}/cwd", report.pid)).ok());
      self.resumes.push(Record {
        pid:     report.pid,
        started: owner.started,
        time:    report.time,
        resume:  Resume {
          argv,
          cwd,
          first: report.pid == shell,
        },
      });
      if self.resumes.len() > MAX_RECORDS {
        self.resumes.remove(0);
      }
    }
  }

  /// The record to resume: a live owner that descends from no other live
  /// owner, since the outer program usually relaunches the inner one.
  pub(super) fn resume_record(&self) -> Option<&Resume> {
    let live: Vec<&Record> = self
      .resumes
      .iter()
      .filter(|record| {
        Process::read(record.pid)
          .is_some_and(|owner| owner.started == record.started)
      })
      .collect();
    live
      .iter()
      .find(|record| {
        !live.iter().any(|other| {
          other.pid != record.pid && descends(record.pid, other.pid)
        })
      })
      .map(|record| &record.resume)
  }
}

/// The parts of `/proc/<pid>` a report's owner is checked against.
struct Process {
  ppid:    u32,
  started: u64,
  uid:     u32,
}

impl Process {
  fn read(pid: u32) -> Option<Self> {
    let dir = format!("/proc/{pid}");
    let uid = fs::metadata(&dir).ok()?.uid();
    let stat = fs::read_to_string(format!("{dir}/stat")).ok()?;
    // The command name may hold spaces and parentheses, so fields are counted
    // from its closing parenthesis: state, ppid, and starttime 19 later.
    let fields: Vec<&str> =
      stat.rsplit_once(')')?.1.split_whitespace().collect();
    Some(Self {
      ppid: fields.get(1)?.parse().ok()?,
      started: fields.get(19)?.parse().ok()?,
      uid,
    })
  }
}

/// Whether `pid` is a descendant of `ancestor`.
fn descends(pid: u32, ancestor: u32) -> bool {
  let mut current = pid;
  for _ in 0..64 {
    let Some(parent) = Process::read(current).map(|process| process.ppid)
    else {
      return false;
    };
    if parent == ancestor {
      return true;
    }
    if parent <= 1 {
      return false;
    }
    current = parent;
  }
  false
}
