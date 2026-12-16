//! Registration types shared by feature domains and both frontends.
//!
//! A feature-domain crate exposes one [`DomainRegistration`] value. The CLI
//! frontend reads the commands from it and the GUI frontend reads the
//! screens from it. Domain crates therefore never depend on a frontend, and
//! a frontend never needs to know how a domain implements its features —
//! it only aggregates registrations (see `mpdfu-cli` and `mpdfu-gui`).

/// A single CLI verb offered by a domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    /// Verb typed after the binary name, for example `pages`.
    pub verb: &'static str,
    /// One-line description shown in `--help` output.
    pub about: &'static str,
}

/// A single GUI screen offered by a domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenSpec {
    /// Stable identifier for the screen.
    pub id: &'static str,
    /// Title shown in navigation.
    pub title: &'static str,
    /// One-line description shown next to the title.
    pub about: &'static str,
}

/// Everything a domain registers with the frontends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DomainRegistration {
    /// Domain identifier, matching the crate name suffix (`pages`, `ocr`, ...).
    pub domain: &'static str,
    /// CLI verbs this domain provides. May be empty while a domain is a stub.
    pub commands: &'static [CommandSpec],
    /// GUI screens this domain provides. May be empty while a domain is a stub.
    pub screens: &'static [ScreenSpec],
}

#[cfg(test)]
mod tests {
    use super::{CommandSpec, DomainRegistration, ScreenSpec};

    #[test]
    fn registration_holds_specs() {
        const COMMANDS: &[CommandSpec] = &[CommandSpec {
            verb: "example",
            about: "Example verb",
        }];
        const SCREENS: &[ScreenSpec] = &[ScreenSpec {
            id: "example",
            title: "Example",
            about: "Example screen",
        }];
        let reg = DomainRegistration {
            domain: "example",
            commands: COMMANDS,
            screens: SCREENS,
        };
        assert_eq!(reg.commands[0].verb, "example");
        assert_eq!(reg.screens[0].title, "Example");
    }
}
