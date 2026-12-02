use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::disk_store::DiskStore;
use super::memory_store::MemoryStore;
use super::store::{Entry, Store};
use super::{CacheOpts, Result};

/// Memory in front of disk: reads try memory first, writes go to both.
#[derive(Debug)]
pub(super) struct CompositeStore {
    /// The front tier, consulted first and written to on every [`Store::set`].
    pub(super) memory: MemoryStore,
    /// The backing tier, consulted on a memory miss and written to on every [`Store::set`].
    pub(super) disk: Arc<DiskStore>,
    /// How long a disk hit is kept in memory. [`Duration::ZERO`] turns promotion off.
    promote_ttl: Duration,
}

impl CompositeStore {
    /// Builds a two-tier store over the disk store in `directory`.
    pub(super) fn open(directory: impl AsRef<Path>, opts: CacheOpts, promote_ttl: Duration) -> Result<Self> {
        CompositeStore::with_disk(DiskStore::open(directory, opts)?, opts, promote_ttl)
    }

    /// Builds a two-tier store over the disk store in the database `file`.
    pub(super) fn open_file(file: impl AsRef<Path>, opts: CacheOpts, promote_ttl: Duration) -> Result<Self> {
        CompositeStore::with_disk(DiskStore::open_file(file, opts)?, opts, promote_ttl)
    }

    /// Puts a memory tier sized by `opts` in front of `disk`. The cadence in `opts` has already reached `disk`, the
    /// only tier with writes to defer.
    fn with_disk(disk: Arc<DiskStore>, opts: CacheOpts, promote_ttl: Duration) -> Result<Self> {
        Ok(CompositeStore {
            memory: MemoryStore::new(opts),
            disk,
            promote_ttl,
        })
    }
}

impl Store for CompositeStore {
    fn get(&self, key: &str) -> Result<Option<Entry>> {
        if let Some(entry) = self.memory.get(key)? {
            return Ok(Some(entry));
        }

        let Some(entry) = self.disk.get(key)? else {
            return Ok(None);
        };

        if !self.promote_ttl.is_zero() {
            // Never let the promoted copy outlive the entry it came from: a disk entry with 5 seconds left must not
            // be served from memory for an hour.
            let ttl = entry
                .remaining
                .map_or(self.promote_ttl, |remaining| self.promote_ttl.min(remaining));

            // Best-effort. A promotion that is declined or fails costs a future hit, nothing more, and must not stop
            // this hit being returned.
            let _ = self.memory.set(key, Arc::clone(&entry.value), ttl);
        }

        Ok(Some(entry))
    }

    fn set(&self, key: &str, value: Arc<[u8]>, ttl: Duration) -> Result<()> {
        // Both tiers are always visited, so a failing one cannot stop the other being written. Both get the same
        // allocation; only the refcount is duplicated.
        let disk = self.disk.set(key, Arc::clone(&value), ttl);
        let memory = self.memory.set(key, value, ttl);

        match (disk, memory) {
            (Ok(()), _) | (_, Ok(())) => Ok(()),
            // The disk error is reported in preference to the memory one: a memory failure costs a future hit, while
            // a disk failure is the one that actually loses the data.
            (Err(disk), Err(_)) => Err(disk),
        }
    }

    fn remove(&self, key: &str) -> Result<bool> {
        // Disk first: it is the tier that would serve the key again after a restart. Memory is always visited, so a
        // failing disk cannot leave the key served from the front tier.
        let disk = self.disk.remove(key);
        let memory = self.memory.remove(key)?;

        Ok(disk? || memory)
    }

    fn retain(&self, keep: &mut dyn FnMut(&str) -> bool) -> Result<usize> {
        // The disk tier holds every live entry, so it alone asks `keep`, and its count is the cache's. Memory then
        // keeps exactly what disk kept, so `keep` sees each key once and a memory copy of a refused or expired disk
        // entry cannot outlive it.
        let mut kept = HashSet::new();
        let removed = self.disk.retain(&mut |key| {
            let verdict = keep(key);
            if verdict {
                kept.insert(key.to_owned());
            }
            verdict
        })?;
        self.memory.retain(&mut |key| kept.contains(key))?;

        Ok(removed)
    }

    fn clear(&self) -> Result<usize> {
        // The disk tier holds every live entry, so its count is the cache's. Memory is always visited, so a failing
        // disk cannot leave entries served from the front tier.
        let disk = self.disk.clear();
        self.memory.clear()?;

        disk
    }

    fn cleanup(&self) -> Result<()> {
        self.memory.cleanup()?;
        self.disk.cleanup()
    }

    fn flush(&self) -> Result<()> {
        self.disk.flush()
    }

    fn path(&self) -> Option<&Path> {
        self.disk.path()
    }
}
