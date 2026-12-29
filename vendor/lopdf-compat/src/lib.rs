//! Adapt the lopdf 0.42 API used by pdf-extract 0.12.1 without copying
//! either parser. All PDF processing stays in the upstream 0.47 release.
//! Delete this crate and the root patch when pdf-extract upgrades lopdf.

pub use upstream::*;

/// Only the constructors and the changed page-content signature need adapting.
#[derive(Debug, Clone)]
pub struct Document(upstream::Document);

impl Document {
    /// Open a document from a file.
    ///
    /// # Errors
    /// Returns the parser's I/O or document error.
    pub fn load(path: impl AsRef<std::path::Path>) -> Result<Self> {
        upstream::Document::load(path).map(Self)
    }

    /// Read a document from a byte slice.
    ///
    /// # Errors
    /// Returns the parser's error if it cannot load the document.
    pub fn load_mem(bytes: &[u8]) -> Result<Self> {
        upstream::Document::load_mem(bytes).map(Self)
    }

    /// Preserve the signature expected by pdf-extract 0.12.1.
    ///
    /// # Errors
    /// The upstream parser now returns the bytes directly. This wrapper
    /// always returns them in the success variant of the old result type.
    pub fn get_page_content(&self, page_id: ObjectId) -> Result<Vec<u8>> {
        Ok(self.0.get_page_content(page_id))
    }
}

impl std::ops::Deref for Document {
    type Target = upstream::Document;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Document {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
