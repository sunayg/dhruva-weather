// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin's data folder, as a small trait, so the dataset code runs
//! natively against an in-memory folder. The real one (the host's `storage`
//! interface) is in `plugin.rs`.

use std::fmt;

/// Around the name of a file that is missing.
pub const MISSING_START: &str = "the file ";
pub const MISSING_END: &str = " is missing";

/// The most bytes one storage call moves (1 MiB).
pub const PART: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The quota (or the disk) is full.
    NoRoom,
    /// The engine is busy with files; try again later.
    Busy,
    /// A file that must be there is not.
    Missing(String),
    Other(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::NoRoom => f.write_str("storage full"),
            StoreError::Busy => f.write_str("storage busy"),
            StoreError::Missing(n) => write!(f, "{MISSING_START}{n}{MISSING_END}"),
            StoreError::Other(t) => f.write_str(t),
        }
    }
}

/// The files of the plugin's folder, by name. Reads and writes are at most
/// [`PART`] bytes a call; a write may not start past the end of the file.
pub trait Store {
    /// Up to `len` bytes from `offset`; fewer at the end, none past it.
    fn read(&self, name: &str, offset: u64, len: u32) -> Result<Vec<u8>, StoreError>;
    /// Writes at `offset`, making the file if it is not there.
    fn write(&self, name: &str, offset: u64, data: &[u8]) -> Result<(), StoreError>;
    fn size(&self, name: &str) -> Result<Option<u64>, StoreError>;
    /// Every file with its size.
    fn list(&self) -> Result<Vec<(String, u64)>, StoreError>;
    fn remove(&self, name: &str) -> Result<(), StoreError>;
    /// Moves a file, replacing one that is there.
    fn rename(&self, from: &str, to: &str) -> Result<(), StoreError>;
    /// Cuts a file to `size` (it must be there).
    fn set_size(&self, name: &str, size: u64) -> Result<(), StoreError>;
}

/// `len` bytes from `offset`, read in parts. A file that is shorter is an
/// error.
pub fn read_range<S: Store + ?Sized>(
    store: &S,
    name: &str,
    offset: u64,
    len: u64,
) -> Result<Vec<u8>, StoreError> {
    // Never trust `len` for the allocation: grow as bytes arrive.
    let mut out = Vec::new();
    while (out.len() as u64) < len {
        let want = (len - out.len() as u64).min(PART as u64) as u32;
        let got = store.read(name, offset + out.len() as u64, want)?;
        if got.is_empty() {
            return Err(StoreError::Other(format!("the file {name} is too short")));
        }
        out.extend_from_slice(&got[..got.len().min(want as usize)]);
    }
    Ok(out)
}

/// A new file written in parts. A file that is there is made empty first.
pub struct Appender<'a, S: Store + ?Sized> {
    store: &'a S,
    name: String,
    pos: u64,
}

impl<'a, S: Store + ?Sized> Appender<'a, S> {
    pub fn create(store: &'a S, name: &str) -> Result<Self, StoreError> {
        match store.size(name)? {
            Some(0) => {}
            Some(_) => store.set_size(name, 0)?,
            None => store.write(name, 0, &[])?,
        }
        Ok(Appender {
            store,
            name: name.to_string(),
            pos: 0,
        })
    }

    pub fn append(&mut self, data: &[u8]) -> Result<(), StoreError> {
        for chunk in data.chunks(PART) {
            self.store.write(&self.name, self.pos, chunk)?;
            self.pos += chunk.len() as u64;
        }
        Ok(())
    }

    /// Bytes written so far.
    pub fn pos(&self) -> u64 {
        self.pos
    }
}

/// A whole file made new, written in parts.
pub fn write_new<S: Store + ?Sized>(store: &S, name: &str, data: &[u8]) -> Result<(), StoreError> {
    Appender::create(store, name)?.append(data)
}

/// A whole file, read in parts.
pub fn read_all<S: Store + ?Sized>(store: &S, name: &str) -> Result<Vec<u8>, StoreError> {
    let size = store
        .size(name)?
        .ok_or_else(|| StoreError::Missing(name.to_string()))?;
    read_range(store, name, 0, size)
}
