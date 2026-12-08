use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use arboard::Clipboard;

const MAX_PATH_CHARS: usize = 4096;

struct NormalizedPath {
    path: String,
    formatting_removed: bool,
}

fn is_terminal_decoration(ch: char) -> bool {
    matches!(ch as u32,
        0x2300..=0x23ff // Miscellaneous technical symbols used in terminal hints.
        | 0x2500..=0x259f // Box drawing and block elements.
    ) || matches!(ch, '•' | '…')
}

fn normalize(original: &str) -> io::Result<NormalizedPath> {
    let mut path = String::new();
    let mut path_chars = 0;
    let mut formatting_removed = original.contains(['\r', '\n']);
    let lines: Vec<_> = original.split(['\r', '\n']).collect();
    let multiline = lines.len() > 1;
    for line in lines {
        let undecorated: String = line
            .chars()
            .filter(|&ch| {
                let keep = !is_terminal_decoration(ch);
                formatting_removed |= !keep;
                keep
            })
            .collect();
        let trimmed = undecorated.trim_matches(char::is_whitespace);
        if trimmed.len() != undecorated.len() {
            // Spaces at line boundaries commonly come from wrapped terminal output.
            if multiline {
                formatting_removed = true;
            }
        }
        for ch in trimmed.chars() {
            if path_chars == MAX_PATH_CHARS {
                return Err(io::Error::other("clipboard path too long"));
            }
            path_chars += 1;
            path.push(ch);
        }
    }
    Ok(NormalizedPath {
        path,
        formatting_removed,
    })
}

fn resolve(base: &Path, input: &str) -> io::Result<(PathBuf, usize)> {
    let (parent, name) = input.rsplit_once('/').unwrap_or(("", input));
    if name.is_empty() {
        return Err(io::Error::other("expected a file path"));
    }
    let directory = if input.starts_with('/') {
        let cwd = base.canonicalize()?;
        let directory = Path::new(parent).canonicalize()?;
        if !directory.starts_with(cwd) {
            return Err(io::Error::other(
                "absolute path is outside the current directory",
            ));
        }
        directory
    } else {
        base.join(parent)
    };
    let exact = directory.join(name);
    if exact.is_file() {
        return Ok((exact, input.len()));
    }

    let mut best = None;
    let mut best_len = 0;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let filename = entry.file_name();
        if let Some(filename) = filename.to_str()
            && filename.len() > best_len
            && name.starts_with(filename)
            && entry.path().is_file()
        {
            best_len = filename.len();
            best = Some(entry.path());
        }
    }
    best.map(|path| (path, input.len() - name.len() + best_len))
        .ok_or_else(|| io::Error::other("no matching file"))
}

fn confirm(
    original: &str,
    input: &str,
    matched: usize,
    formatting_removed: bool,
    yes: bool,
) -> io::Result<bool> {
    let stdin = io::stdin();
    let mut stderr = io::stderr().lock();
    let (green, red, reset) =
        if stderr.is_terminal() && std::env::var_os("NO_COLOR").is_none() {
            ("\x1b[32m", "\x1b[31m", "\x1b[0m")
        } else {
            ("", "", "")
        };
    writeln!(stderr, "Clipboard input  {original:?}")?;
    writeln!(
        stderr,
        "Matched path     {green}{:?}{reset}",
        &input[..matched]
    )?;
    writeln!(
        stderr,
        "Discarded suffix {red}{:?}{reset}",
        &input[matched..]
    )?;
    if formatting_removed {
        writeln!(stderr, "Terminal formatting was removed before matching.")?;
    }
    if yes {
        return Ok(true);
    }
    if !stdin.is_terminal() {
        return Ok(false);
    }
    write!(
        stderr,
        "Press Enter to copy the matched file, or Ctrl+C to cancel. "
    )?;
    stderr.flush()?;
    let mut answer = String::new();
    stdin.read_line(&mut answer)?;
    Ok(matches!(answer.as_str(), "\n" | "\r\n"))
}

fn run(yes: bool) -> Result<bool, Box<dyn std::error::Error>> {
    let mut clipboard = Clipboard::new()?;
    let original = clipboard.get_text()?;
    let normalized = normalize(&original)?;
    let without_trailing_space = normalized.path.trim_end();
    let input = without_trailing_space.trim_start_matches(|ch: char| {
        ch.is_whitespace() || matches!(ch, '\'' | '"' | '`')
    });
    let (path, matched) = resolve(Path::new("."), input)?;
    let content = fs::read_to_string(&path).map_err(|err| {
        io::Error::new(err.kind(), format!("{path:?}: {err}"))
    })?;
    if content
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\n' | '\r' | '\x0c'))
    {
        return Err(
            io::Error::other(format!("{path:?}: file is not text")).into()
        );
    }
    if (matched != input.len() || normalized.formatting_removed)
        && !confirm(
            &original,
            input,
            matched,
            normalized.formatting_removed,
            yes,
        )?
    {
        return Ok(false);
    }
    if !yes && !io::stdin().is_terminal() {
        return Ok(false);
    }
    clipboard.set_text(content)?;
    let mut stdout = io::stdout().lock();
    stdout.write_all(original.as_bytes())?;
    stdout.flush()?;
    Ok(true)
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let yes = match args.as_slice() {
        [] => false,
        [arg] if arg == "-y" => true,
        [arg] if arg == "-h" || arg == "--help" => {
            println!(
                "Usage: cf [-y]\n\nCopy the text file named by a relative clipboard path.\nPrint the original clipboard text to stdout after copying.\n\n  -y  Accept prefix matches without prompting and allow non-TTY copies"
            );
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("Usage: cf [-y]");
            return ExitCode::from(2);
        }
    };
    match run(yes) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!("cf: copy declined");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("cf: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_characters_without_line_breaks() {
        let path = "한".repeat(MAX_PATH_CHARS);
        assert_eq!(normalize(&format!("\r\n{path}\n")).unwrap(), path);
        assert!(normalize(&format!("{path}글")).is_err());
    }

    #[test]
    fn matches_only_the_final_component_by_prefix() {
        let base = tempfile::tempdir().unwrap();
        fs::create_dir(base.path().join("docs")).unwrap();
        for name in ["abc", "abc.txt"] {
            fs::write(base.path().join("docs").join(name), "text").unwrap();
        }
        for input in ["docs/abc.txt", "docs/abc.txt를"] {
            let (path, matched) = resolve(base.path(), input).unwrap();
            assert_eq!(path, base.path().join("docs/abc.txt"));
            assert_eq!(&input[..matched], "docs/abc.txt");
        }
        assert!(resolve(base.path(), "docs를/abc.txt").is_err());
    }
}
