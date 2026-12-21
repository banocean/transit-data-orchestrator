//! Flat, zero-per-string-allocation string pool backed by a single UTF-8 buffer
//! and CSR-style byte offsets.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Typed index into a [`StringPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StrId(pub u32);

/// Immutable, flat UTF-8 string pool backed by a single `Box<str>` and a `Box<[u32]>` offset table.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StringPool {
    data: Box<str>,
    offsets: Box<[u32]>,
}

impl StringPool {
    /// Creates an empty string pool.
    pub fn empty() -> Self {
        Self {
            data: Box::from(""),
            offsets: Box::from([0u32]),
        }
    }

    /// Returns the number of interned strings in this pool.
    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    /// Returns `true` if the pool contains no strings.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Looks up an interned string by its [`StrId`], returning `""` if out of bounds.
    #[inline]
    pub fn get(&self, id: StrId) -> &str {
        let index = id.0 as usize;
        if index + 1 >= self.offsets.len() {
            return "";
        }
        let start = self.offsets[index] as usize;
        let end = self.offsets[index + 1] as usize;
        &self.data[start..end]
    }
}

/// Mutable deduplicating builder for a [`StringPool`].
#[derive(Debug, Default)]
pub struct StringPoolBuilder {
    data: String,
    offsets: Vec<u32>,
    dedup: HashMap<String, StrId>,
}

impl StringPoolBuilder {
    /// Creates a new empty builder.
    pub fn new() -> Self {
        Self {
            data: String::new(),
            offsets: vec![0],
            dedup: HashMap::new(),
        }
    }

    /// Interns `text`, returning its existing [`StrId`] if already present.
    pub fn intern(&mut self, text: &str) -> StrId {
        if let Some(&id) = self.dedup.get(text) {
            return id;
        }
        let id = StrId(
            u32::try_from(self.offsets.len() - 1).expect("StringPool entry count exceeded u32::MAX"),
        );
        self.data.push_str(text);
        let end_offset =
            u32::try_from(self.data.len()).expect("StringPool byte length exceeded u32::MAX");
        self.offsets.push(end_offset);
        self.dedup.insert(text.to_string(), id);
        id
    }

    /// Finalizes the builder into a compact, immutable [`StringPool`].
    pub fn finalize(self) -> StringPool {
        StringPool {
            data: self.data.into_boxed_str(),
            offsets: self.offsets.into_boxed_slice(),
        }
    }
}
