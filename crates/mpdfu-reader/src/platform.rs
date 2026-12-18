//! Operating-system handoff for the two things the product must not do
//! itself: opening a web address and printing.
//!
//! The product makes no network calls. An explicit user click on an external
//! link builds a command for the platform's default browser and spawns it;
//! the URL is validated first (only `http`, `https`, and `mailto`) and is
//! always passed as a single argument or environment value, never
//! interpolated into a shell string.
//!
//! Printing builds a command for the platform print path (`lp` on macOS and
//! Linux, the shell print verb on Windows) for an already prepared,
//! page-ranged PDF. Command construction is fully tested; actually spooling
//! a job is a manual, platform-specific checklist item (see
//! `docs/reader.md`).

use std::path::Path;
use std::process::Child;

use mpdfu_runtime::{MpdfuError, Result};

use crate::links::is_allowed_external_url;
use crate::print::PrintTicket;

/// Operating system family targeted by a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Microsoft Windows.
    Windows,
    /// Apple macOS.
    MacOs,
    /// Linux and other Unix-like systems.
    Linux,
}

impl Platform {
    /// The platform this binary was built for.
    #[must_use]
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }

    /// Short name for logs and tests.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::MacOs => "macos",
            Self::Linux => "linux",
        }
    }

    /// All platforms (for exhaustive tests).
    #[must_use]
    pub const fn all() -> [Self; 3] {
        [Self::Windows, Self::MacOs, Self::Linux]
    }
}

/// A program invocation with arguments and extra environment values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    /// Executable to run.
    pub program: String,
    /// Arguments, each passed as one argv entry.
    pub args: Vec<String>,
    /// Environment variables set only for this child.
    pub env: Vec<(String, String)>,
}

impl CommandSpec {
    /// A command with no extra environment.
    #[must_use]
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
            env: Vec::new(),
        }
    }

    /// Add one environment value.
    #[must_use]
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Run the command, returning the child handle.
    ///
    /// # Errors
    /// I/O error when the program cannot be started.
    pub fn spawn(&self) -> Result<Child> {
        let mut command = std::process::Command::new(&self.program);
        command.args(&self.args);
        for (key, value) in &self.env {
            command.env(key, value);
        }
        command.spawn().map_err(MpdfuError::Io)
    }
}

/// Command that opens `url` in the platform browser.
///
/// # Errors
/// Usage error when the address is not an allowed web/mail address.
pub fn open_external(platform: Platform, url: &str) -> Result<CommandSpec> {
    if !is_allowed_external_url(url) {
        return Err(MpdfuError::usage(
            "only http, https, and mailto addresses can be opened externally",
        ));
    }
    Ok(match platform {
        Platform::Windows => CommandSpec::new(
            "rundll32.exe",
            vec!["url.dll,FileProtocolHandler".to_owned(), url.to_owned()],
        ),
        Platform::MacOs => CommandSpec::new("open", vec![url.to_owned()]),
        Platform::Linux => CommandSpec::new("xdg-open", vec![url.to_owned()]),
    })
}

/// Command that hands a prepared PDF to the platform print path.
///
/// On macOS/Linux this is the CUPS `lp` client with the ticket's copies and
/// paper; on Windows it is the shell `Print` verb of the registered PDF
/// handler, which shows that handler's print dialog. The page range and
/// orientation are already applied to the PDF itself, so both paths print
/// the same selected pages.
#[must_use]
pub fn print_command(platform: Platform, pdf: &Path, ticket: &PrintTicket) -> CommandSpec {
    match platform {
        Platform::Windows => CommandSpec::new(
            "powershell.exe",
            vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                "Start-Process -FilePath $env:MPDFU_PRINT_FILE -Verb Print".to_owned(),
            ],
        )
        .with_env("MPDFU_PRINT_FILE", pdf.display().to_string()),
        Platform::MacOs | Platform::Linux => {
            let mut args = vec!["-n".to_owned(), ticket.copies().to_string()];
            if let Some(media) = ticket.paper().lp_name() {
                args.push("-o".to_owned());
                args.push(format!("media={media}"));
            }
            args.push(pdf.display().to_string());
            CommandSpec::new("lp", args)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandSpec, Platform, open_external, print_command};
    use crate::print::{PrintPaper, PrintTicket};
    use std::path::Path;

    #[test]
    fn platform_names_and_current_are_consistent() {
        assert_eq!(Platform::all().len(), 3);
        let current = Platform::current();
        assert!(Platform::all().contains(&current));
        assert!(["windows", "macos", "linux"].contains(&current.name()));
        assert_eq!(Platform::Windows.name(), "windows");
        assert_eq!(Platform::MacOs.name(), "macos");
        assert_eq!(Platform::Linux.name(), "linux");
    }

    #[test]
    fn external_links_use_the_os_browser_per_platform() -> Result<(), Box<dyn std::error::Error>> {
        let url = "https://example.com/article";
        let windows = open_external(Platform::Windows, url)?;
        assert_eq!(windows.program, "rundll32.exe");
        assert!(windows.args.iter().any(|arg| arg == url));
        let mac = open_external(Platform::MacOs, url)?;
        assert_eq!(mac.program, "open");
        assert_eq!(mac.args, vec![url.to_owned()]);
        let linux = open_external(Platform::Linux, url)?;
        assert_eq!(linux.program, "xdg-open");
        assert_eq!(linux.args, vec![url.to_owned()]);
        Ok(())
    }

    #[test]
    fn unsafe_addresses_are_refused_before_spawning() {
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "powershell:calc",
            "https://example.com/\"quoted",
            "",
        ] {
            assert!(open_external(Platform::Windows, bad).is_err(), "{bad}");
            assert!(open_external(Platform::Linux, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unix_print_command_carries_copies_and_media() {
        let ticket = PrintTicket::default()
            .with_copies(3)
            .with_paper(PrintPaper::A4);
        let pdf = Path::new("/tmp/print me.pdf");
        let command = print_command(Platform::Linux, pdf, &ticket);
        assert_eq!(command.program, "lp");
        assert_eq!(command.args[0], "-n");
        assert_eq!(command.args[1], "3");
        assert!(command.args.iter().any(|arg| arg == "media=A4"));
        assert_eq!(
            command.args.last().map(String::as_str),
            Some("/tmp/print me.pdf")
        );
        let mac = print_command(Platform::MacOs, pdf, &ticket);
        assert_eq!(mac, command);
        let auto = print_command(Platform::Linux, pdf, &PrintTicket::default());
        assert!(!auto.args.iter().any(|arg| arg.starts_with("media=")));
    }

    #[test]
    fn windows_print_command_uses_the_shell_print_verb_safely() {
        let ticket = PrintTicket::default();
        let pdf = Path::new("C:/temp/print me'; rm -rf /.pdf");
        let command = print_command(Platform::Windows, pdf, &ticket);
        assert_eq!(command.program, "powershell.exe");
        let joined = command.args.join(" ");
        assert!(joined.contains("-Verb Print"));
        assert!(
            !joined.contains("rm -rf"),
            "the path must not be interpolated into the command string"
        );
        assert_eq!(
            command.env,
            vec![("MPDFU_PRINT_FILE".to_owned(), pdf.display().to_string())]
        );
    }

    #[test]
    fn command_spec_builder_sets_environment() {
        let spec = CommandSpec::new("prog", vec!["a".to_owned()]).with_env("K", "V");
        assert_eq!(spec.env, vec![("K".to_owned(), "V".to_owned())]);
        assert_eq!(spec.args, vec!["a".to_owned()]);
    }
}
