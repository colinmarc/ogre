//! Apps started from Finder or the Dock get launchd's bare environment: a
//! `PATH` of system directories only, and nothing from the user's shell
//! profile. Ogre shells out to `gh`, `rustup` and language servers, so when
//! it isn't started from a terminal it asks the login shell for its
//! environment first.

use std::ffi::OsString;
use std::io::{IsTerminal as _, Read as _};
use std::os::unix::ffi::OsStringExt as _;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};

/// Shell profiles can print anything, so the environment follows a marker.
const MARKER: &str = "__OGRE_ENV__";
const TIMEOUT: Duration = Duration::from_secs(5);

/// Adopts the login shell's environment unless a terminal started us.
///
/// `PATH` is replaced; any other variable that is already set is kept, so
/// what the caller passed explicitly still wins.
///
/// # Safety
///
/// Changes the process environment, so no other thread may be running.
pub unsafe fn inherit() {
    if std::io::stdout().is_terminal() || std::io::stderr().is_terminal() {
        return;
    }
    let variables = match capture() {
        Ok(variables) => variables,
        Err(error) => {
            log::warn!("couldn't read the login shell's environment: {error:#}");
            return;
        }
    };
    for (name, value) in variables {
        if name == "PATH" || std::env::var_os(&name).is_none() {
            // SAFETY: the caller guarantees no other thread is running.
            unsafe { std::env::set_var(name, value) };
        }
    }
}

fn capture() -> Result<Vec<(OsString, OsString)>> {
    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/zsh".into());
    let mut child = Command::new(&shell)
        .args(["-l", "-i", "-c"])
        .arg(format!("printf %s {MARKER}; /usr/bin/env -0"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {}", shell.display()))?;
    let mut stdout = child.stdout.take().context("no stdout")?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let result = stdout.read_to_end(&mut output).map(|_| output);
        let _ = sender.send(result);
    });
    let output = match receiver.recv_timeout(TIMEOUT) {
        Ok(output) => output?,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{} took too long to start", shell.display());
        }
    };
    let _ = child.wait();
    parse(&output).context("the shell printed no environment")
}

fn parse(output: &[u8]) -> Option<Vec<(OsString, OsString)>> {
    let marker = MARKER.as_bytes();
    let start = output
        .windows(marker.len())
        .rposition(|window| window == marker)?
        + marker.len();
    let variables = output[start..]
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            let equals = entry.iter().position(|byte| *byte == b'=')?;
            let (name, value) = (&entry[..equals], &entry[equals + 1..]);
            (!name.is_empty()).then(|| {
                (
                    OsString::from_vec(name.to_vec()),
                    OsString::from_vec(value.to_vec()),
                )
            })
        })
        .collect();
    Some(variables)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_environment_after_profile_noise() {
        let output = b"welcome!\nA=noise\0__OGRE_ENV__PATH=/a:/b\0EMPTY=\0EQ=a=b\0";
        let variables = parse(output).unwrap();
        assert_eq!(
            variables,
            vec![
                ("PATH".into(), "/a:/b".into()),
                ("EMPTY".into(), "".into()),
                ("EQ".into(), "a=b".into()),
            ]
        );
    }

    #[test]
    fn rejects_output_without_marker() {
        assert!(parse(b"PATH=/a\0").is_none());
    }
}
