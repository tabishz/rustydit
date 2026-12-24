//! Command-line argument parsing for the editor binary.
//!
//! Hand-rolled on purpose: the surface is tiny (optional file paths plus
//! three flags), so pulling in a CLI framework for launch would be
//! disproportionate weight at startup. Arguments after `--` are always
//! treated as file paths, even when they start with `-`.

use std::ffi::OsString;
use std::path::PathBuf;

/// Parsed launch arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliArgs {
    /// File paths to open (order preserved as given on the command line).
    pub files: Vec<PathBuf>,
    /// Explicit data-directory override (`--config-dir`).
    pub data_dir: Option<PathBuf>,
    /// `--help` / `-h` was given.
    pub help: bool,
    /// `--version` / `-V` was given.
    pub version: bool,
}

/// Why argument parsing failed. Carrying the offending token keeps the
/// error actionable without formatting in the parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// An unrecognized `-flag`.
    UnknownFlag(String),
    /// `--config-dir` was last with no value following it.
    MissingConfigDirValue,
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CliError::UnknownFlag(flag) => write!(f, "unknown flag: {flag}"),
            CliError::MissingConfigDirValue => {
                write!(f, "--config-dir requires a path value")
            }
        }
    }
}

impl std::error::Error for CliError {}

/// Usage text printed for `--help` and for argument errors.
pub fn usage() -> String {
    format!(
        "Rustydit {}\n\nUSAGE:\n    Rustydit [OPTIONS] [FILE]...\n\n\
         Arguments:\n    \
         [FILE]...            Files to open (may be given more than once)\n\n\
         Options:\n    \
         --config-dir <DIR>   Data directory for settings/session (overrides\n    \
                              $RUSTEDIT_DATA_DIR and the platform default)\n    \
         -h, --help           Print this help and exit\n    \
         -V, --version        Print the version and exit\n\n\
         Everything after `--` is treated as a file path.",
        env!("CARGO_PKG_VERSION")
    )
}

impl CliArgs {
    /// Parse arguments *excluding* the program name.
    pub fn parse<I>(args: I) -> Result<Self, CliError>
    where
        I: IntoIterator<Item = OsString>,
    {
        let mut out = CliArgs::default();
        let mut rest_are_files = false;
        let mut iter = args.into_iter().peekable();
        while let Some(arg) = iter.next() {
            if rest_are_files {
                out.files.push(PathBuf::from(arg));
                continue;
            }
            let text = arg.to_string_lossy();
            match text.as_ref() {
                "--" => rest_are_files = true,
                "-h" | "--help" => out.help = true,
                "-V" | "--version" => out.version = true,
                "--config-dir" => match iter.next() {
                    Some(value) => out.data_dir = Some(PathBuf::from(value)),
                    None => return Err(CliError::MissingConfigDirValue),
                },
                _ if text.starts_with("--config-dir=") => {
                    out.data_dir = Some(PathBuf::from(text["--config-dir=".len()..].to_owned()));
                }
                // A bare "-" is a file path by convention, not a flag.
                _ if text.starts_with('-') && text.len() > 1 => {
                    return Err(CliError::UnknownFlag(text.into_owned()));
                }
                _ => out.files.push(PathBuf::from(arg)),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(strs: &[&str]) -> Result<CliArgs, CliError> {
        CliArgs::parse(strs.iter().map(OsString::from))
    }

    #[test]
    fn no_args_is_empty_launch() {
        assert_eq!(parse(&[]).unwrap(), CliArgs::default());
    }

    #[test]
    fn positional_files_keep_order() {
        let args = parse(&["a.rs", "b.txt", "c.md"]).unwrap();
        assert_eq!(
            args.files,
            vec![
                PathBuf::from("a.rs"),
                PathBuf::from("b.txt"),
                PathBuf::from("c.md")
            ]
        );
    }

    #[test]
    fn help_and_version_flags() {
        assert!(parse(&["--help"]).unwrap().help);
        assert!(parse(&["-h"]).unwrap().help);
        assert!(parse(&["--version"]).unwrap().version);
        assert!(parse(&["-V"]).unwrap().version);
    }

    #[test]
    fn config_dir_both_spellings() {
        assert_eq!(
            parse(&["--config-dir", "/tmp/x"]).unwrap().data_dir,
            Some(PathBuf::from("/tmp/x"))
        );
        assert_eq!(
            parse(&["--config-dir=/tmp/y"]).unwrap().data_dir,
            Some(PathBuf::from("/tmp/y"))
        );
        assert_eq!(
            parse(&["--config-dir"]).unwrap_err(),
            CliError::MissingConfigDirValue
        );
    }

    #[test]
    fn double_dash_makes_dash_names_files() {
        let args = parse(&["--", "--weird.rs", "-h"]).unwrap();
        assert_eq!(
            args.files,
            vec![PathBuf::from("--weird.rs"), PathBuf::from("-h")]
        );
        assert!(!args.help);
    }

    #[test]
    fn unknown_flag_is_an_error_and_bare_dash_is_a_file() {
        assert_eq!(
            parse(&["--nope"]).unwrap_err(),
            CliError::UnknownFlag("--nope".to_owned())
        );
        assert_eq!(parse(&["-"]).unwrap().files, vec![PathBuf::from("-")]);
    }
}
