//! Reading the bundled syntaxes and themes, and what's packed inside them.

use flate2::bufread::ZlibDecoder;
use serde::de::DeserializeOwned;
use std::io::Read;

/// An error that can occur while reading a dump
#[derive(Debug, thiserror::Error)]
pub enum DumpError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Serialization error: {0}")]
    Serialize(#[source] Box<dyn std::error::Error + Send + Sync>),
}

pub fn from_compressed_data<T: DeserializeOwned>(v: &[u8]) -> Result<T, DumpError> {
    let mut buf = Vec::new();
    ZlibDecoder::new(v).read_to_end(&mut buf)?;
    from_uncompressed_data(&buf)
}

/// Returns a fully loaded object from a compressed dump.
///
/// This function panics if the dump is invalid.
pub fn from_binary<T: DeserializeOwned>(v: &[u8]) -> T {
    from_compressed_data(v).unwrap()
}

/// A `SyntaxSet` itself isn't compressed, because the data for its lazy-loaded
/// syntaxes already is.
pub fn from_uncompressed_data<T: DeserializeOwned>(v: &[u8]) -> Result<T, DumpError> {
    // From the slice, which reads a byte buffer in one copy (#719).
    T::deserialize(serde_wincode::Deserializer::<_>::new(v))
        .map_err(|e| DumpError::Serialize(Box::new(e)))
}

/// The opposite of [`from_uncompressed_data`].
#[cfg(test)]
pub fn dump_uncompressed<T: serde::Serialize>(o: &T) -> Vec<u8> {
    let mut buf = Vec::new();
    o.serialize(serde_wincode::Serializer::<_>::new(&mut buf))
        .unwrap();
    buf
}

/// The opposite of [`from_binary`].
#[cfg(test)]
pub fn dump_binary<T: serde::Serialize>(o: &T) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(&dump_uncompressed(o)).unwrap();
    encoder.finish().unwrap()
}
