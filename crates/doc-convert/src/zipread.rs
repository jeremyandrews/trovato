//! A ZIP reader that enforces the [`Limits`] before and while inflating.

use std::io::{Cursor, Read};

use zip::ZipArchive;

use crate::{ConvertError, Limits};

/// A checked archive with a shared budget of inflated bytes.
pub(crate) struct Archive<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    budget: u64,
}

impl<'a> Archive<'a> {
    /// Open an archive, refusing it before any inflation when its entry
    /// count, declared total size or any entry's ratio exceeds the limits.
    pub(crate) fn open(bytes: &'a [u8], limits: &Limits) -> Result<Self, ConvertError> {
        let mut zip = ZipArchive::new(Cursor::new(bytes))
            .map_err(|e| ConvertError::Malformed(format!("not a readable ZIP archive: {e}")))?;
        if zip.len() > limits.max_zip_entries {
            return Err(ConvertError::ZipBomb);
        }
        let mut total: u64 = 0;
        for i in 0..zip.len() {
            let f = zip
                .by_index_raw(i)
                .map_err(|e| ConvertError::Malformed(format!("bad ZIP entry: {e}")))?;
            let size = f.size();
            total = total.saturating_add(size);
            if total > limits.max_uncompressed_bytes {
                return Err(ConvertError::ZipBomb);
            }
            let packed = f.compressed_size();
            if size > 0
                && (packed == 0 || size > packed.saturating_mul(limits.max_compression_ratio))
            {
                return Err(ConvertError::ZipBomb);
            }
        }
        Ok(Self {
            zip,
            budget: limits.max_uncompressed_bytes,
        })
    }

    /// Read an entry, counting bytes as they inflate so a header that lies
    /// about the size is still caught. `None` when the entry is absent.
    pub(crate) fn read(&mut self, name: &str) -> Result<Option<Vec<u8>>, ConvertError> {
        let Some(idx) = self.zip.index_for_name(name) else {
            return Ok(None);
        };
        let file = self
            .zip
            .by_index(idx)
            .map_err(|e| ConvertError::Malformed(format!("{name}: {e}")))?;
        let mut out = Vec::new();
        // One byte past the budget proves the entry overran it.
        let read = file
            .take(self.budget.saturating_add(1))
            .read_to_end(&mut out)
            .map_err(|e| ConvertError::Malformed(format!("{name}: {e}")))?;
        let read = read as u64;
        if read > self.budget {
            return Err(ConvertError::ZipBomb);
        }
        self.budget -= read;
        Ok(Some(out))
    }

    /// Read an entry that must exist.
    pub(crate) fn require(&mut self, name: &str) -> Result<Vec<u8>, ConvertError> {
        self.read(name)?
            .ok_or_else(|| ConvertError::Malformed(format!("missing {name}")))
    }
}
