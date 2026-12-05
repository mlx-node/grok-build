//! What the store did that the user has to be told, each once per process: whichever surface asks
//! first (terminal UI, `-p` run, CLI command, ACP client) reports it.

use std::fmt;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

use crate::legacy::LEGACY_RESET_NOTICE;
use crate::linked::OtherCopy;
use crate::store::KEY_RESET_NOTICE;

/// One notice; its [`fmt::Display`] is the text for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreNotice {
    /// The old OAuth file was deleted unread ([`LEGACY_RESET_NOTICE`]).
    LegacyReset,
    /// An encrypted store whose keychain key is gone was set aside ([`KEY_RESET_NOTICE`]).
    KeyReset,
    /// A store file this process deleted or moved in shared its contents with another name, which
    /// still holds them in plaintext.
    PlaintextCopyLeft {
        held: PlaintextHeld,
        copy: PlaintextCopy,
    },
}

/// What a plaintext copy holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaintextHeld {
    /// The old OAuth file: sign-ins only.
    SignIns,
    /// `credentials.json`, the file store: sign-ins and secret values.
    SignInsAndValues,
}

/// Where a plaintext copy stays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaintextCopy {
    /// The removed name was a symbolic link to this file.
    At(PathBuf),
    /// The removed file had `names` other names (hard links).
    OtherNames { of: PathBuf, names: u64 },
}

impl PlaintextCopy {
    /// The copy that removing `path` left, as [`crate::linked::other_copy`] found it.
    pub(crate) fn of_removed(
        // Only hard links name it, and only unix counts them.
        #[cfg_attr(not(unix), allow(unused_variables))] path: &Path,
        copy: OtherCopy,
    ) -> Self {
        match copy {
            OtherCopy::LinkTarget(target) => Self::At(target),
            #[cfg(unix)]
            OtherCopy::OtherNames(names) => Self::OtherNames {
                of: path.to_path_buf(),
                names,
            },
        }
    }
}

impl fmt::Display for StoreNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LegacyReset => f.write_str(LEGACY_RESET_NOTICE),
            Self::KeyReset => f.write_str(KEY_RESET_NOTICE),
            Self::PlaintextCopyLeft { held, copy } => {
                let held = match held {
                    PlaintextHeld::SignIns => "MCP sign-ins",
                    PlaintextHeld::SignInsAndValues => "MCP sign-ins and secret values",
                };
                match copy {
                    PlaintextCopy::At(path) => write!(
                        f,
                        "A plaintext copy of your {held} remains at {}; delete it.",
                        path.display()
                    ),
                    PlaintextCopy::OtherNames { of, names: 1 } => write!(
                        f,
                        "A plaintext copy of your {held} remains under another name (a hard link) \
                         of {}; delete it.",
                        of.display()
                    ),
                    PlaintextCopy::OtherNames { of, names } => write!(
                        f,
                        "A plaintext copy of your {held} remains under {names} other names (hard \
                         links) of {}; delete them.",
                        of.display()
                    ),
                }
            }
        }
    }
}

/// Notices not handed out yet.
#[derive(Debug, Default)]
pub(crate) struct Notices(Mutex<Vec<StoreNotice>>);

impl Notices {
    pub(crate) fn push(&self, notice: StoreNotice) {
        self.0.lock().push(notice);
    }

    pub(crate) fn extend(&self, notices: impl IntoIterator<Item = StoreNotice>) {
        self.0.lock().extend(notices);
    }

    /// Every notice not handed out yet, in the order they arose; each only once.
    pub(crate) fn take(&self) -> Vec<StoreNotice> {
        std::mem::take(&mut *self.0.lock())
    }
}
