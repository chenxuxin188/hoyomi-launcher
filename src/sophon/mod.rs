//! Sophon chunked-download support: manifest decoding, download planning and
//! the download engine.

pub mod engine;
pub mod plan;
pub mod proto;

use anyhow::{Context, Result};
use prost::Message;

/// Where the chunks of one manifest are served from.
#[derive(Clone, Debug)]
pub struct ChunkSource {
    pub prefix: String,
    pub suffix: String,
    pub compressed: bool,
}

/// One decoded manifest together with its chunk source.
pub struct LoadedManifest {
    /// `matching_field` of the category: `game`, `zh-cn`, ...
    pub field: String,
    pub source: ChunkSource,
    pub proto: proto::SophonManifestProto,
    /// Decompressed protobuf bytes, kept so the manifest can be stored on disk
    /// and diffed against on the next update.
    pub raw: Vec<u8>,
}

pub fn decode_manifest(raw: &[u8]) -> Result<proto::SophonManifestProto> {
    proto::SophonManifestProto::decode(raw).context("invalid Sophon manifest")
}
