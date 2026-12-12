//! Running a command with extra environment variables, replacing 8control
//! where the system allows it (`8control exec`, used by wrapped MCP servers).

use anyhow::{Context, Result};
use std::convert::Infallible;
use std::path::{Path, PathBuf};

/// Find the file a command name runs, the way this system's shell would:
/// through `PATH`, and on Windows through `PATHEXT` too (so `npx` finds
/// `npx.cmd`).
pub fn resolve_command(name: &str, path_var: &str, pathext: &str, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    resolve_in(name, path_var, pathext, cfg!(windows), exists)
}

fn resolve_in(name: &str, path_var: &str, pathext: &str, windows: bool, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let (list_sep, dir_sep) = if windows { (';', '\\') } else { (':', '/') };
    let has_dir = name.contains('/') || (windows && name.contains('\\'));
    let exts: Vec<&str> = if windows && Path::new(name).extension().is_none() {
        pathext.split(';').filter(|e| !e.is_empty()).collect()
    } else {
        vec![""]
    };
    let candidates = |base: String| exts.iter().map(move |e| PathBuf::from(format!("{base}{e}")));
    if has_dir {
        return candidates(name.to_string()).find(|p| exists(p));
    }
    path_var
        .split(list_sep)
        .filter(|d| !d.is_empty())
        .flat_map(|d| candidates(format!("{}{dir_sep}{name}", d.trim_end_matches(dir_sep))))
        .find(|p| exists(p))
}

/// Quote one argument for `cmd.exe`: wrap it in quotes and double inner quotes.
#[cfg_attr(not(windows), allow(dead_code))]
fn cmd_quote(arg: &str) -> String {
    format!("\"{}\"", arg.replace('"', "\"\""))
}

/// Run `command` with `env` added. On Unix 8control is replaced by the
/// command. Windows has no such call, so the command runs as a child with the
/// same stdin/stdout, and 8control exits with its exit code.
pub fn run(command: &[String], env: &[(String, String)]) -> Result<Infallible> {
    let (prog, args) = command.split_first().context("no command to run")?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(prog).args(args).envs(env.iter().cloned()).exec();
        Err(err).with_context(|| format!("could not start {prog}"))
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let path_var = std::env::var("PATH").unwrap_or_default();
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let file = resolve_command(prog, &path_var, &pathext, |p| p.is_file()).unwrap_or_else(|| PathBuf::from(prog));
        let is_script = file
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
        let mut cmd = if is_script {
            // `cmd /S /C "<line>"` strips exactly the outer quotes of <line>.
            let mut line = cmd_quote(&file.to_string_lossy());
            for a in args {
                line.push(' ');
                line.push_str(&cmd_quote(a));
            }
            let mut c = std::process::Command::new("cmd.exe");
            c.args(["/D", "/S", "/C"]).raw_arg(format!("\"{line}\""));
            c
        } else {
            let mut c = std::process::Command::new(&file);
            c.args(args);
            c
        };
        let status = cmd
            .envs(env.iter().cloned())
            .status()
            .with_context(|| format!("could not start {prog}"))?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(files: &'static [&'static str]) -> impl Fn(&Path) -> bool {
        move |p| files.iter().any(|f| Path::new(f) == p)
    }
    /// Windows file names ignore case: `npx.CMD` finds `npx.cmd`.
    fn on_ci(files: &'static [&'static str]) -> impl Fn(&Path) -> bool {
        move |p| files.iter().any(|f| f.eq_ignore_ascii_case(&p.to_string_lossy()))
    }
    fn lower(p: Option<PathBuf>) -> Option<String> {
        p.map(|p| p.to_string_lossy().to_lowercase())
    }

    #[test]
    fn windows_finds_cmd_shims_through_pathext() {
        let exts = ".COM;.EXE;.BAT;.CMD";
        let got = resolve_in("npx", r"C:\a;C:\node", exts, true, on_ci(&[r"C:\node\npx.cmd"]));
        assert_eq!(lower(got), Some(r"c:\node\npx.cmd".into()));
        // .exe wins over .cmd in the same folder, in PATHEXT order.
        let got = resolve_in("uvx", r"C:\bin", exts, true, on_ci(&[r"C:\bin\uvx.cmd", r"C:\bin\uvx.exe"]));
        assert_eq!(lower(got), Some(r"c:\bin\uvx.exe".into()));
        // A name with an extension is looked up as is.
        let got = resolve_in("node.exe", r"C:\a;C:\node", exts, true, on_ci(&[r"C:\node\node.exe"]));
        assert_eq!(got, Some(PathBuf::from(r"C:\node\node.exe")));
        // An absolute path that exists is returned unchanged.
        let got = resolve_in(r"C:\tools\srv.exe", "", exts, true, on_ci(&[r"C:\tools\srv.exe"]));
        assert_eq!(got, Some(PathBuf::from(r"C:\tools\srv.exe")));
        assert_eq!(resolve_in("nope", r"C:\a", exts, true, on_ci(&[])), None);
    }

    #[test]
    fn unix_searches_path_and_ignores_pathext() {
        let got = resolve_in("npx", "/usr/bin:/opt/node/bin", ".CMD", false, on(&["/opt/node/bin/npx"]));
        assert_eq!(got, Some(PathBuf::from("/opt/node/bin/npx")));
        assert_eq!(resolve_in("/bin/sh", "", "", false, on(&["/bin/sh"])), Some(PathBuf::from("/bin/sh")));
        assert_eq!(resolve_in("npx", "/usr/bin", ".CMD", false, on(&["/usr/bin/npx.CMD"])), None);
    }

    #[test]
    fn cmd_args_are_quoted_for_cmd_exe() {
        assert_eq!(cmd_quote("plain"), r#""plain""#);
        assert_eq!(cmd_quote(r#"say "hi""#), r#""say ""hi""""#);
        assert_eq!(cmd_quote("a b"), r#""a b""#);
    }
}
