use std::io::Write;
use std::process::{Command, Stdio};

/// Copy `text` to the OS clipboard in a way that survives immediate window exit
/// (crucial on Wayland, where an in-process selection dies when the process closes).
pub fn copy_persistent(text: &str) -> Result<&'static str, String> {
    #[cfg(target_os = "macos")]
    {
        if run_pipe("pbcopy", &[], text).is_ok() {
            return Ok("pbcopy");
        }
        return Err("pbcopy failed".to_owned());
    }

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some()
            && run_pipe("wl-copy", &["--type", "text/plain;charset=utf-8"], text).is_ok()
        {
            return Ok("wl-copy");
        }
        if run_pipe("xclip", &["-selection", "clipboard"], text).is_ok() {
            return Ok("xclip");
        }
        if run_pipe("xsel", &["--clipboard", "--input"], text).is_ok() {
            return Ok("xsel");
        }
        Err("no clipboard tool found (install wl-copy, xclip, or xsel)".to_owned())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = text;
        Err("platform clipboard helper unsupported".to_owned())
    }
}

fn run_pipe(cmd: &str, args: &[&str], input: &str) -> Result<(), String> {
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Dropping `stdin` at the end of this block closes the pipe; wl-copy, xclip and xsel
    // then fork a background owner of the selection and the process we wait on exits.
    let written = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(input.as_bytes()),
        None => Ok(()),
    };
    if let Err(err) = written {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("{cmd}: {err}"));
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{cmd} exited with {status}"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::run_pipe;

    #[test]
    fn pipes_input_and_closes_stdin() {
        // `cat` only exits once stdin is closed, so this would hang if the pipe stayed open.
        assert_eq!(run_pipe("cat", &[], "héllo\n"), Ok(()));
    }

    #[test]
    fn reports_missing_tools_and_failures() {
        assert!(run_pipe("prompt-palette-no-such-tool", &[], "x").is_err());
        assert!(
            run_pipe("false", &[], "x")
                .unwrap_err()
                .contains("false exited")
        );
    }

    #[test]
    fn a_tool_that_ignores_stdin_does_not_hang() {
        // `true` exits without reading; a large write then fails with EPIPE or succeeds into
        // the pipe buffer. Either way the child is reaped and the call returns.
        let big = "x".repeat(1 << 20);
        let _ = run_pipe("true", &[], &big);
    }
}
