//! Retag core library: MP3 ID3v1/v2.2/v2.3/v2.4, APEv2, and Lyrics3 parser,
//! analyzer, ID3v2.4 + UTF-8 writer, macOS T8 safe filesystem layer, and workspace engine.

pub mod analyzer;
mod cover_image;
pub mod encoding;
pub mod form;
pub mod fs_macos;
pub mod genres;
mod list_edit;
pub mod model;
pub mod mpeg;
pub mod tags;
pub mod workspace;
