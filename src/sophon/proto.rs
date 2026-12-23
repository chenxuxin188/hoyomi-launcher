//! Hand-written prost bindings for the Sophon manifest protobuf
//! (so the build does not need `protoc`).

#[derive(Clone, PartialEq, prost::Message)]
pub struct SophonManifestProto {
    #[prost(message, repeated, tag = "1")]
    pub assets: Vec<AssetProperty>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AssetProperty {
    #[prost(string, tag = "1")]
    pub asset_name: String,
    #[prost(message, repeated, tag = "2")]
    pub asset_chunks: Vec<AssetChunk>,
    #[prost(int32, tag = "3")]
    pub asset_type: i32,
    #[prost(int64, tag = "4")]
    pub asset_size: i64,
    #[prost(string, tag = "5")]
    pub asset_hash_md5: String,
}

impl AssetProperty {
    /// Directories carry a non-zero type or no hash.
    pub fn is_dir(&self) -> bool {
        self.asset_type != 0 || self.asset_hash_md5.is_empty()
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AssetChunk {
    #[prost(string, tag = "1")]
    pub chunk_name: String,
    #[prost(string, tag = "2")]
    pub chunk_decompressed_hash_md5: String,
    #[prost(int64, tag = "3")]
    pub chunk_on_file_offset: i64,
    #[prost(int64, tag = "4")]
    pub chunk_size: i64,
    #[prost(int64, tag = "5")]
    pub chunk_size_decompressed: i64,
}
