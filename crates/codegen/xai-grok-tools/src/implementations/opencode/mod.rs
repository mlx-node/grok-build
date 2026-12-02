//! OpenCode-specific tool implementations.
//!
//! This module contains the `write` tool ported from the [sst/opencode] project
//! (`packages/opencode/src/tool/`), which is licensed under the MIT
//! License. Copyright (c) 2025 opencode. See `THIRD_PARTY_NOTICES.md` at
//! the crate root for the full license text.
//!
//! [sst/opencode]: https://github.com/sst/opencode

pub mod write;

pub use write::WriteTool as OpenCodeWriteTool;
